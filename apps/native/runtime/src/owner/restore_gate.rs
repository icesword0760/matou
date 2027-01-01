use super::*;

pub(super) const PERMISSION_PENDING: &str = "会话权限未确认，请重试核验";

#[derive(Debug)]
pub(super) struct PreflightBlocked(pub RestoreReason);
impl std::fmt::Display for PreflightBlocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            RestoreReason::IdentityMismatch => "原会话身份不符",
            RestoreReason::LegacyUnbound => "旧终端会话未保存可恢复的会话 ID",
            RestoreReason::SessionMissing => "本机找不到原会话对应的对话记录文件",
            _ => UNVERIFIED_RESTORE_MESSAGE,
        })
    }
}
impl std::error::Error for PreflightBlocked {}

fn is_missing_session_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("no conversation found")
        || lower.contains("session not found")
        || lower.contains("conversation not found")
        || lower.contains("thread not found")
        || lower.contains("does not exist")
        || message.contains("找不到该会话")
        || message.contains("找不到原会话")
}

pub(super) enum RestoredBaseline {
    Verified(restore::Baseline),
    LegacyAdopt { expected_id: String },
}

impl ShellOwner {
    // Legacy clients cannot compare the restored ACP mode. Neither Inspect
    // nor a switch to an ordinary terminal may bypass the saved restriction.
    pub(super) fn acp_requires_verification(&self, binding: &ProviderBinding) -> bool {
        (!self.composer_v1 || !self.restore_verification_v1)
            && !binding.metadata["restore_baseline"]["facts"]["permission"]["Antigravity"].is_null()
    }

    pub(super) fn pending_permission_binding(&self, card_id: &str) -> Result<Option<ProviderBinding>> {
        if let Some(binding) = self.claude_binding(card_id)? {
            return Ok(Some(binding).filter(|b| !b.metadata["claudePermissionPending"].is_null()));
        }
        if let Some(binding) = self.dsh_binding(card_id)? {
            return Ok(Some(binding).filter(|b| !b.metadata["dshPermissionPending"].is_null()));
        }
        Ok(self.antigravity_binding(card_id)?.filter(|b| !b.metadata["acpPermissionPending"].is_null()))
    }

    pub(super) fn restore_baseline_or_legacy(
        &self,
        stored: &StoredSession,
        provider: ProviderId,
        binding: Option<&ProviderBinding>,
        record: &ConversationModeRecord,
        handoff: bool,
    ) -> Result<Option<RestoredBaseline>> {
        if !handoff && self.unified_agent_view() {
            if binding.is_none()
                && record.identity.is_none()
                && !record.requires_verified_restore()
            {
                anyhow::bail!(PreflightBlocked(RestoreReason::LegacyUnbound));
            }
            if let Some(bound) = binding
                && bound.metadata["restore_baseline"].is_null()
            {
                if !bound.resumable
                    || bound.provider_session_id.trim().is_empty()
                    || bound.provider_session_id.starts_with("pending-")
                {
                    anyhow::bail!(PreflightBlocked(RestoreReason::LegacyUnbound));
                }
                if bound.metadata["provider"]
                    .as_str()
                    .is_some_and(|v| v != provider_kind(provider))
                    || record
                        .identity
                        .as_ref()
                        .is_some_and(|id| id != &bound.provider_session_id)
                    || bound.metadata["cwd"]
                        .as_str()
                        .is_some_and(|c| Path::new(c) != Path::new(&stored.cwd))
                {
                    anyhow::bail!(PreflightBlocked(RestoreReason::IdentityMismatch));
                }
                return Ok(Some(RestoredBaseline::LegacyAdopt {
                    expected_id: bound.provider_session_id.clone(),
                }));
            }
        }
        self.restore_baseline(stored, provider, binding, record, handoff)
            .map(|opt| opt.map(RestoredBaseline::Verified))
    }

    pub(super) fn restore_baseline(
        &self,
        stored: &StoredSession,
        provider: ProviderId,
        binding: Option<&ProviderBinding>,
        record: &ConversationModeRecord,
        handoff: bool,
    ) -> Result<Option<restore::Baseline>> {
        let missing = || anyhow::Error::msg(UNVERIFIED_RESTORE_MESSAGE);
        if !self.restore_verification_v1 {
            return Err(missing());
        }
        let bound = binding.ok_or_else(missing)?;
        // A live handoff has an exclusive, released source writer. Inspect and
        // Retry have no such authority and always require the saved snapshot.
        let old = if handoff {
            None
        } else {
            Some(
                serde_json::from_value::<restore::Baseline>(
                    bound.metadata["restore_baseline"].clone(),
                )
                .ok()
                .filter(|b| b.version == 1)
                .ok_or_else(missing)?,
            )
        };
        if !bound.resumable
            || bound.provider_session_id.trim().is_empty()
            || bound.metadata["provider"]
                .as_str()
                .is_some_and(|v| v != provider_kind(provider))
            || record
                .identity
                .as_ref()
                .is_some_and(|id| id != &bound.provider_session_id)
            || old.as_ref().is_some_and(|b| {
                b.facts.provider != provider
                    || b.facts.id != bound.provider_session_id
                    || b.cwd != Path::new(&stored.cwd)
            })
        {
            anyhow::bail!(PreflightBlocked(RestoreReason::IdentityMismatch));
        }
        Ok(old)
    }
}

pub(super) struct AcpRestore {
    reply: mpsc::Receiver<Option<restore::RestoreFacts>>,
    confirmed: Option<restore::RestoreFacts>,
    generation: u64,
    deadline: Instant,
}

#[derive(Default)]
pub(super) struct RestoreGate {
    pub(super) acp_restore: Option<AcpRestore>,
    pub managed_codex: Option<Arc<conversation::codex::ManagedCodex>>,
    // Generation and settings guaranteed by a non-executing terminal preflight.
    // No existing terminal launcher provides this evidence.
    pub prepared_terminal: Option<(u64, restore::Baseline)>,
    pub launch: restore::Launch,
    pub unused: bool,
    pub previous: Option<restore::Baseline>,
    pub legacy_adopt_id: Option<String>,
    pub current: Option<restore::Baseline>,
    pub status: Option<RestoreStatus>,
    pub buffer: VecDeque<ConversationWorkerEvent>,
    pub stopping: Option<RestoreReason>,
    pub worker_error: Option<String>,
}
impl RestoreGate {
    pub fn locked(&self) -> bool {
        self.stopping.is_some()
            || matches!(
                self.status,
                Some(
                    RestoreStatus::Checking
                        | RestoreStatus::Confirm { .. }
                        | RestoreStatus::Blocked(_)
                )
            )
    }
}
impl ConversationCard {
    pub(super) fn decide_restore(&mut self, nonce: &str, accept: bool) {
        if !matches!(&self.gate.status,Some(RestoreStatus::Confirm{nonce:n,..}) if n==nonce) {
            return;
        }
        if !accept {
            self.stop_restore(RestoreReason::UserDeclined);
            return;
        }
        // A delayed confirmation cannot approve a permission change received
        // since the dialog opened or revive a disconnected adapter.
        let live = self.worker.models.lock().unwrap().permission;
        let expected = self.gate.current.as_ref().and_then(|b| b.facts.permission);
        if live.is_none() || live.map(|(_, fact)| fact) != expected {
            self.stop_restore(if live.is_none() {
                RestoreReason::PermissionUnreadable
            } else {
                RestoreReason::PermissionWider
            });
            return;
        }
        self.gate.status = Some(RestoreStatus::Restored);
    }
    pub(super) fn stop_restore(&mut self, reason: RestoreReason) {
        self.gate.acp_restore = None;
        self.gate.buffer.clear();
        self.gate.stopping = Some(reason);
        self.gate.status = Some(RestoreStatus::Checking);
        self.state = EngineState::Stopping;
        if self
            .worker
            .send_command(ConversationWorkerCommand::Shutdown)
            .is_err()
        {
            self.state = EngineState::StopUnconfirmed;
        }
    }
    // Only a confirmed, same-session resume may reapply session-local options.
    // Recheck the entire target with the proposed restriction before any write.
    fn acp_restore_target(&self) -> Option<restore::RestoreFacts> {
        use crate::protocol::{AgMode, PermissionFact::Antigravity};
        let old = self.gate.previous.as_ref()?;
        let now = self.gate.current.as_ref()?;
        if self.spec.provider != ProviderId::Antigravity
            || now.facts.provider != ProviderId::Antigravity
            || !self.launch_metadata["acpPermissionPending"].is_null()
            || old.facts.source != restore::Source::Reply || now.facts.source != restore::Source::Reply
            || !self.gate.buffer.is_empty()
        {
            return None;
        }
        let mut proposed = now.clone();
        match (old.facts.permission?, now.facts.permission?) {
            (
                Antigravity(AgMode::Plan | AgMode::AcceptEdits | AgMode::Auto),
                Antigravity(AgMode::Default),
            ) => {
                proposed.facts.permission = old.facts.permission;
            }
            (Antigravity(a), Antigravity(b)) if a == b => {}
            _ => return None,
        }
        restore::verify(old, &proposed).ok()?;
        Some(old.facts.clone())
    }

    fn poll_acp_restore(&mut self) -> Option<RestoreStatus> {
        let pending = self.gate.acp_restore.as_mut()?;
        let generation = pending.generation;
        let facts = pending.confirmed.take()?;
        let now = self.gate.launch.snapshot(&self.spec.cwd, facts);
        let live = self.worker.models.lock().unwrap().permission;
        let result = self.gate.previous.as_ref()
            .filter(|old| live.is_some() && live == old.facts.permission.map(|p| (generation, p))
                && old.facts.permission == now.facts.permission)
            .ok_or(RestoreReason::PermissionUnreadable)
            .and_then(|old| restore::verify(old, &now));
        let status = match result {
            Ok(status) => status,
            Err(reason) => { self.stop_restore(reason); return None; }
        };
        self.gate.current = Some(now);
        self.gate.acp_restore = None;
        self.gate.status = Some(status.clone());
        matches!(status, RestoreStatus::Confirm { .. }).then_some(status)
    }

    // Never feed an unverified envelope into the timeline, draft or command catalog.
    pub(super) fn poll_restore(&mut self) -> Option<RestoreStatus> {
        use ConversationWorkerEvent as Event;
        use RestoreStatus::*;
        if matches!(self.gate.status, Some(Blocked(_))) {
            return None;
        }
        // Receive first, then drain any conflicting events the worker
        // published before its acknowledgement, even across poll batches.
        if let Some(pending) = &mut self.gate.acp_restore {
            if Instant::now() >= pending.deadline {
                self.stop_restore(RestoreReason::PermissionUnreadable);
            } else if pending.confirmed.is_none() {
                match pending.reply.try_recv() {
                    Ok(Some(facts)) => pending.confirmed = Some(facts),
                    Err(mpsc::TryRecvError::Empty) => {}
                    _ => self.stop_restore(RestoreReason::PermissionUnreadable),
                }
            }
        }
        for _ in 0..128 {
            let Ok(event) = self.events.try_recv() else {
                return self.poll_acp_restore();
            };
            if let Some(reason) = self.gate.stopping {
                match event {
                    Event::State(EngineState::Stopped) => {
                        // Join only after the provider has acknowledged shutdown. The
                        // worker releases its exclusive card claim when it exits.
                        let _ = self.worker.shutdown();
                        self.state = EngineState::Stopped;
                        self.gate.stopping = None;
                        self.gate.status = Some(Blocked(reason));
                        self.start_error = Some(
                            self.gate
                                .worker_error
                                .clone()
                                .unwrap_or_else(|| "恢复已暂停".into()),
                        );
                        return self.gate.status.clone();
                    }
                    Event::State(EngineState::StopUnconfirmed) => {
                        self.state = EngineState::StopUnconfirmed
                    }
                    _ => {}
                }
                continue;
            }
            if self.gate.acp_restore.is_some() {
                match &event {
                    Event::State(EngineState::Ready { idle: true, .. }) => self.gate.buffer.push_back(event),
                    Event::Envelope(e) if matches!(e.event, conversation::ConversationEvent::MessageDone { .. }) => {
                        self.gate.buffer.push_back(event);
                    }
                    _ => self.stop_restore(RestoreReason::PermissionUnreadable),
                }
                continue;
            }
            match event {
                Event::Facts(facts, rollout) => {
                    if let Some(hud) = &mut self.hud { hud.rollout = rollout; }
                    self.gate.current = Some(self.gate.launch.snapshot(&self.spec.cwd, facts))
                }
                Event::Envelope(ref envelope)
                    if matches!(envelope.event, conversation::ConversationEvent::Ready) =>
                {
                    let result = if self.gate.previous.is_none()
                        && let Some(expected_id) = self.gate.legacy_adopt_id.as_deref()
                    {
                        self.gate
                            .current
                            .as_ref()
                            .filter(|now| {
                                envelope.meta.provider == self.spec.provider
                                    && envelope.meta.card_id == self.spec.card_id
                                    && envelope.meta.session_id == expected_id
                                    && now.facts.id == expected_id
                            })
                            .map(|_| RestoreStatus::Restored)
                            .ok_or(RestoreReason::IdentityMismatch)
                    } else {
                        self.gate
                            .previous
                            .as_ref()
                            .zip(self.gate.current.as_ref())
                            .filter(|(_, now)| {
                                envelope.meta.provider == self.spec.provider
                                    && envelope.meta.card_id == self.spec.card_id
                                    && envelope.meta.session_id == now.facts.id
                            })
                            .ok_or(RestoreReason::IdentityMismatch)
                            .and_then(|(old, now)| {
                                let normalized_old;
                                let old = if self.gate.launch.accepts_previous_fingerprint(old, now) {
                                    let mut updated = old.clone();
                                    updated.fingerprint.clone_from(&now.fingerprint);
                                    normalized_old = updated;
                                    &normalized_old
                                } else {
                                    old
                                };
                                if self.gate.unused {
                                    return restore::verify_unused(old, now);
                                }
                                if self.spec.provider == ProviderId::Claude
                                    && !self.launch_metadata["claudePermissionPending"].is_null()
                                    && now.facts.permission.is_none()
                                {
                                    return Err(RestoreReason::PermissionUnreadable);
                                }
                                if self.spec.provider == ProviderId::Antigravity
                                    && !self.launch_metadata["acpPermissionPending"].is_null()
                                    && now.facts.permission != Some(crate::protocol::PermissionFact::Antigravity(crate::protocol::AgMode::Plan))
                                {
                                    return Err(RestoreReason::PermissionUnreadable);
                                }
                                if self.spec.provider == ProviderId::Codex
                                    && !self.launch_metadata["codexPermissionPending"].is_null()
                                {
                                    // A timeout is not proof of a write. Only accept the exact
                                    // original or the reviewed alternative on this same thread.
                                    let target =
                                        self.launch_metadata["codexPermissionPending"]["target"]
                                            .as_str();
                                    let preset =
                                        target.and_then(crate::protocol::CodexProfile::from_id);
                                    if preset.is_some()
                                        || matches!(target, Some("PlanOn" | "PlanOff"))
                                            && old
                                                .facts
                                                .permission
                                                .and_then(|p| p.codex_profile())
                                                .is_some()
                                    {
                                        let before = old
                                            .facts
                                            .permission
                                            .ok_or(RestoreReason::PermissionUnreadable)?;
                                        let after = now
                                            .facts
                                            .permission
                                            .ok_or(RestoreReason::PermissionUnreadable)?;
                                        let observed = after
                                            .codex_profile()
                                            .ok_or(RestoreReason::PermissionUnreadable)?;
                                        if now.facts.network != observed.network()
                                            || now.facts.read_scope != observed.read_scope()
                                            || preset.is_some() && before.planning() != after.planning()
                                            || (Some(observed) != before.codex_profile()
                                                && preset != Some(observed))
                                        {
                                            return Err(RestoreReason::PermissionUnreadable);
                                        }
                                        let mut expected = old.clone();
                                        expected.facts.permission = Some(after);
                                        expected.facts.read_scope = observed.read_scope();
                                        expected.facts.network = observed.network();
                                        return restore::verify(&expected, now);
                                    }
                                    // Existing approval-only transitions stay in the read-only sandbox.
                                    if now.facts.network != Some(false) || now.facts.permission
                                        .and_then(|p| p.plan_change(ProviderId::Codex)).is_none()
                                    {
                                        return Err(RestoreReason::PermissionUnreadable);
                                    }
                                    let plan_ticket = matches!(
                                        self.launch_metadata["codexPermissionPending"]["target"].as_str(),
                                        Some("PlanOn" | "PlanOff")
                                    );
                                    let unchanged = |permission: Option<crate::protocol::PermissionFact>| {
                                        permission.and_then(|p| if plan_ticket {
                                            p.plan_change(ProviderId::Codex).map(|pair| pair.0)
                                        } else {
                                            p.planning().map(|active| if active { "plan" } else { "default" })
                                        })
                                    };
                                    if unchanged(old.facts.permission) != unchanged(now.facts.permission) {
                                        return Err(RestoreReason::PermissionUnreadable);
                                    }
                                    let mut expected = old.clone();
                                    expected.facts.permission = now.facts.permission;
                                    return restore::verify(&expected, now);
                                }
                                restore::verify(old, now)
                            })
                    };
                    if matches!(result, Err(RestoreReason::PermissionWider) | Ok(Confirm { .. }))
                        && let Some(target) = self.acp_restore_target()
                    {
                        self.gate.acp_restore = Some(AcpRestore {
                            confirmed: None,
                            generation: envelope.meta.generation,
                            deadline: Instant::now() + Duration::from_secs(7),
                            reply: self.worker.restore_acp(envelope.meta.clone(), target),
                        });
                        self.gate.buffer.push_back(event);
                        continue;
                    }
                    match result {
                        Ok(status) => {
                            self.gate.buffer.push_back(event);
                            self.gate.status = Some(status.clone());
                            return matches!(status, Confirm { .. }).then_some(status);
                        }
                        Err(reason) => self.stop_restore(reason),
                    }
                }
                Event::Error(error) => {
                    let message = error.to_string();
                    let reason = if is_missing_session_error(&message) {
                        RestoreReason::SessionMissing
                    } else {
                        RestoreReason::IdentityMismatch
                    };
                    self.gate.worker_error = Some(message);
                    self.stop_restore(reason);
                }
                Event::State(EngineState::Starting | EngineState::Recovering) => {}
                other => self.gate.buffer.push_back(other),
            }
        }
        None
    }
}

#[cfg(all(test, feature = "conversation-fake"))]
mod tests {
    use super::*;
    use crate::protocol::RestoreStatus::*;
    use conversation::launch::ConversationLaunchPlan;
    const ID: &str = "restore-card";
    static TEST_CARD: Mutex<()> = Mutex::new(());

    fn spawn(owner: &mut ShellOwner, root: &Path, scenario: &str) -> Result<()> {
        let stored = owner.session(ID)?.unwrap();
        let binding = owner.environment_provider_binding(ID, &stored.kind)?;
        let resume_id = binding.as_ref().map(|b| b.provider_session_id.clone());
        owner.restore_test_plan = Some(peer(root, scenario, resume_id));
        let action = if owner.conversation_cards.contains_key(ID) {
            ConversationAction::Retry
        } else {
            ConversationAction::Inspect
        };
        let updates = owner.apply_conversation_action(root, ID, action)?;
        if binding.is_some() {
            assert!(
                updates
                    .iter()
                    .any(|u| matches!(u, ConversationUpdate::Restore(Checking))),
                "{updates:?}"
            );
            let card = owner.conversation_cards.get_mut(ID).unwrap();
            assert!(
                card.submit("never".into(), None, SendIntent::NewTurn, false)
                    .is_err()
            );
        }
        Ok(())
    }

    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/codex/peer.rs"));

    fn peer(root: &Path, scenario: &str, resume_id: Option<String>) -> ConversationLaunchPlan {
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|p| p.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|p| p.is_file())
            .unwrap();
        if scenario == "dsh" {
            ConversationLaunchPlan::Dsh {
                launch: conversation::dsh::DshLaunch::new(
                    node,
                    vec![
                        concat!(
                            env!("CARGO_MANIFEST_DIR"),
                            "/tests/fixtures/dsh/fake-dsh.cjs"
                        )
                        .into(),
                    ],
                )
                .with_provider_model("deepseek-official", "fixture-model"),
                resume_id,
            }
        } else {
            ConversationLaunchPlan::Codex {
                launch: conversation::codex::CodexLaunch {
                    executable: node,
                    args: vec![write_codex_peer(root).unwrap()],
                    env: std::collections::BTreeMap::from([
                        #[cfg(windows)]
                        ("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap()),
                        ("MATOU_CODEX_SCENARIO".into(), scenario.into()),
                        ("OPENAI_API_KEY".into(), "offline-fixture-account".into()),
                        (
                            "MATOU_CODEX_LOG".into(),
                            root.join("frames").into_os_string(),
                        ),
                    ]),
                    inherit_env: false,
                    ..Default::default()
                },
                resume_id,
                reservation: None,
            }
        }
    }

    #[test]
    fn codex_permission_retry_only_reads_back_and_reports_unchanged() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        for (scenario, actual) in [
            ("restore-strict", Some("OnRequest")), ("restore-applied", Some("Untrusted")),
            ("restore-same", None), ("restore-policy-network", None), ("restore-policy-reviewer", None),
            ("restore-policy-scope", None), ("restore-policy-missing", None), ("restore-policy-never", None),
        ] {
            let dir = tempfile::tempdir()?;
            let path = dir.path().canonicalize()?;
            let root = path.as_path();
            let mut owner = initial_with_scenario(root, "codex", "restore-strict")?;
            let binding = owner.codex_binding(ID)?.unwrap();
            let mut meta = binding.metadata;
            meta["codexPermissionPending"] = json!({"id":"ticket","target":"Untrusted"});
            owner.connection.execute("UPDATE provider_bindings SET metadata_json=? WHERE id=?",
                [meta.to_string(), binding.id])?;
            let mut plan = peer(root, scenario, Some("thread-1".into()));
            let ConversationLaunchPlan::Codex { launch, .. } = &mut plan else { unreachable!() };
            launch.args.extend(["--ask-for-approval", "on-request", "--sandbox", "read-only"].map(Into::into));
            owner.restore_test_plan = Some(plan);
            owner.apply_conversation_action(root, ID, ConversationAction::Retry)?;
            let Some(actual) = actual else {
                poll(&mut owner, |card| matches!(card.gate.status, Some(Blocked(_))))?;
                assert!(!owner.conversation_cards[ID].binding_recorded, "{scenario}");
                assert_eq!(owner.codex_binding(ID)?.unwrap().metadata, meta, "{scenario}");
                close(&mut owner)?;
                continue;
            };
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut rejected = false;
            while !bound(&owner.conversation_cards[ID]) {
                rejected |= owner.poll_conversations().iter().any(|e| matches!(e,
                    OwnerEvent::Conversation { update: ConversationUpdate::Error { code, .. }, .. }
                        if code == "CODEX_APPROVAL_UNCHANGED"));
                let status = &owner.conversation_cards[ID].gate.status;
                ensure!(!matches!(status, Some(Blocked(_))) && Instant::now() < deadline, "{status:?}");
                std::thread::sleep(Duration::from_millis(3));
            }
            assert_eq!(rejected, actual == "OnRequest");
            let saved = owner.codex_binding(ID)?.unwrap().metadata;
            assert!(saved["codexPermissionPending"].is_null());
            assert_eq!(saved["restore_baseline"]["facts"]["permission"]["Codex"]["approval"], actual);
            let frames = std::fs::read_to_string(root.join("frames"))?;
            assert!(frames.contains("thread/resume"));
            assert!(!frames.contains("thread/settings/update") && !frames.contains("approvalPolicy"));
            close(&mut owner)?;
        }
        Ok(())
    }

    #[test]
    fn permission_only_needs_consent_before_becoming_the_new_baseline() -> Result<()> {
        use crate::protocol::{PermissionFact::Codex, SandboxScope::*};
        let _guard = TEST_CARD.lock().unwrap();
        let dir = tempfile::tempdir()?;
        let path = dir.path().canonicalize()?;
        let root = path.as_path();
        let mut owner = initial(root, "codex")?;
        let old = owner.codex_binding(ID)?.unwrap().metadata;
        for accept in [false, true] {
            spawn(&mut owner, root, "restore-strict")?;
            poll(&mut owner, |c| {
                matches!(c.gate.status, Some(Confirm { .. }))
            })?;
            let card = owner.conversation_cards.get_mut(ID).unwrap();
            let Some(Confirm {
                nonce,
                model: None,
                effort: None,
                permission:
                    Some(
                        [
                            Codex {
                                sandbox: Workspace { .. },
                                ..
                            },
                            Codex {
                                sandbox: ReadOnly, ..
                            },
                        ],
                    ),
                network_restricted: false,
            }) = card.gate.status.clone()
            else {
                anyhow::bail!("missing permission diff")
            };
            assert!(
                card.submit("never".into(), None, SendIntent::NewTurn, false)
                    .is_err()
            );
            assert_eq!(owner.codex_binding(ID)?.unwrap().metadata, old);
            owner.apply_conversation_action(
                root,
                ID,
                ConversationAction::DecideRestore { nonce, accept },
            )?;
            if accept {
                poll(&mut owner, bound)?;
                assert_ne!(
                    owner.codex_binding(ID)?.unwrap().metadata["restore_baseline"],
                    old["restore_baseline"]
                );
                close(&mut owner)?;
            } else {
                poll(&mut owner, |c| {
                    c.gate.status == Some(Blocked(RestoreReason::UserDeclined))
                })?;
                assert_eq!(owner.conversation_cards[ID].state, EngineState::Stopped);
                assert_eq!(owner.conversation_cards[ID].draft.text, "saved");
                assert_eq!(owner.codex_binding(ID)?.unwrap().metadata, old);
            }
        }
        spawn(&mut owner, root, "restore-strict")?;
        poll(&mut owner, bound)?;
        close(&mut owner)
    }

    #[cfg(unix)]
    fn terminal_sample(root: &Path, changed: bool) -> restore::Baseline {
        use crate::protocol::{ApprovalPolicy, PermissionFact, Reviewer, SandboxScope};
        let cwd = root.join("workspace");
        let mut reply = json!({
            // The peer reports process.cwd(), which resolves /var on macOS.
            "cwd": cwd.canonicalize().unwrap(), "modelProvider": "fixture", "model": "fake-model",
            "reasoningEffort": "low", "sandbox": {"networkAccess":false}
        });
        if changed {
            reply["model"] = "new-model".into();
            reply["reasoningEffort"] = "high".into();
        }
        let facts = restore::RestoreFacts::codex(
            "thread-1".into(),
            &reply,
            Some(PermissionFact::Codex {
                plan: false,
                sandbox: SandboxScope::Workspace {
                    extra_roots: false,
                    temp: true,
                },
                approval: ApprovalPolicy::OnRequest,
                reviewer: Reviewer::User,
            }),
        );
        restore::Launch::capture(&peer(root, "restore-same", None), &cwd).snapshot(&cwd, facts)
    }

    #[cfg(unix)]
    #[test]
    fn handoff_requires_live_terminal_settings_before_stopping() -> Result<()> {
        use super::super::switch_fixture::SwitchFixture;
        let mut f = SwitchFixture::new()?;
        f.start_plain_terminal()?;
        f.change_kind("codex")?;
        f.insert_resumable_binding("codex", "thread-1")?;
        f.accept_terminal_identity("thread-1");
        f.disable_conversation_fixtures();
        f.owner.composer_v1 = true;
        f.owner.restore_verification_v1 = true;
        let pid = f.terminal_pid().unwrap();
        let record = ConversationModeRecord {
            identity: Some("thread-1".into()),
            draft: Some(ConversationDraft {
                text: "original".into(),
                version: 7,
                ..Default::default()
            }),
            ..Default::default()
        };
        record.save(f.path(), f.card())?;
        f.owner.restore_test_plan = Some(peer(f.path(), "restore-same", Some("thread-1".into())));
        let id = f.card().to_owned();
        let current = terminal_sample(f.path(), false);
        // Even a matching saved restart snapshot cannot supply terminal facts.
        f.owner.connection.execute(
            "UPDATE provider_bindings SET metadata_json=? WHERE session_id=?",
            (json!({"restore_baseline":current}).to_string(), &id),
        )?;
        let mut wider = current.clone();
        wider.facts.network = Some(true);
        let mut account = current.clone();
        account.fingerprint = "another-account".into();
        let mut unknown = current.clone();
        unknown.facts.permission = None;
        for (source, prepared) in [
            (None, Some(current.clone())),
            (Some(unknown), Some(current.clone())),
            (Some(current.clone()), None),
            (Some(current.clone()), Some(wider)),
            (Some(current.clone()), Some(account)),
            (Some(current.clone()), Some(terminal_sample(f.path(), true))),
        ] {
            let shell = f.owner.shells.get_mut(&id).unwrap();
            shell.handoff_settings = source;
            shell.prepared_conversation = prepared;
            f.action(ConversationAction::SetMode {
                mode: ConversationMode::Conversation,
            });
            assert!(f.owner.mode_switches.is_empty());
            assert!(f.take_updates()?.iter().any(|u| matches!(
                u,
                ConversationUpdate::SwitchFailed(SwitchError::Unavailable(_))
            )));
            assert_eq!(f.terminal_pid(), Some(pid));
            assert_eq!(f.active_writers(), (true, false));
            assert!(!f.path().join("frames").exists());
            let draft = ConversationModeRecord::load(f.path(), f.card())?
                .draft
                .unwrap();
            assert_eq!((draft.text.as_str(), draft.version), ("original", 7));
        }
        f.owner.shutdown()?;
        Ok(())
    }

    #[test]
    fn handoff_requires_safe_terminal_before_stopping_conversation() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let root = tempfile::tempdir()?;
        let mut owner = initial(root.path(), "codex")?;
        spawn(&mut owner, root.path(), "restore-same")?;
        poll(&mut owner, bound)?;
        let generation = owner.conversation_cards[ID].worker_generation;
        let current = owner.conversation_cards[ID].gate.current.clone().unwrap();
        let mut unknown = current.clone();
        unknown.facts.permission = None;
        for prepared in [
            None,
            Some((generation + 1, current)),
            Some((generation, unknown)),
        ] {
            owner
                .conversation_cards
                .get_mut(ID)
                .unwrap()
                .gate
                .prepared_terminal = prepared;
            owner.switch_action(
                root.path(),
                ID,
                ConversationAction::SetMode {
                    mode: ConversationMode::Terminal,
                },
            )?;
            assert!(owner.mode_switches.is_empty());
            assert!(owner.pending.drain(..).any(|e| matches!(
                e,
                OwnerEvent::Conversation {
                    update: ConversationUpdate::SwitchFailed(SwitchError::Unavailable(_)),
                    ..
                }
            )));
            assert!(owner.suppress_terminal_write(ID));
            assert!(!owner.has_shell_worker(ID));
            assert_eq!(owner.conversation_cards[ID].worker_generation, generation);
            assert_eq!(owner.conversation_cards[ID].draft.text, "saved");
        }
        close(&mut owner)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn handoff_rechecks_actual_settings_before_admitting_either_writer() -> Result<()> {
        use super::super::switch_fixture::SwitchFixture;
        use ConversationMode::{Conversation, Terminal};
        let mut f = SwitchFixture::new()?;
        let id = f.card().to_owned();
        let root = f.path().to_owned();
        f.start_plain_terminal()?;
        f.change_kind("codex")?;
        f.insert_resumable_binding("codex", "thread-1")?;
        f.accept_terminal_identity("thread-1");
        f.disable_conversation_fixtures();
        f.owner.composer_v1 = true;
        f.owner.restore_verification_v1 = true;
        let target = |scenario| peer(&root, scenario, Some("thread-1".into()));
        let settings = terminal_sample(&root, false);
        let shell = f.owner.shells.get_mut(&id).unwrap();
        shell.handoff_settings = Some(settings.clone());
        shell.prepared_conversation = Some(settings.clone());
        f.terminal_readback = Some(settings.clone());
        f.owner.restore_test_plan = Some(target("restore-wide"));
        f.action(ConversationAction::SetMode { mode: Conversation });
        let rolled_back = |update| {
            matches!(
                update,
                ConversationUpdate::SwitchFailed(SwitchError::RolledBack { .. })
            )
            .then_some(())
        };
        f.next(rolled_back)?;
        assert_eq!(f.active_writers(), (true, false));
        assert!(f.owner.codex_binding(&id)?.unwrap().metadata["restore_baseline"].is_null());
        f.owner.shells.get_mut(&id).unwrap().prepared_conversation = Some(settings.clone());
        f.owner.restore_test_plan = Some(target("restore-same"));
        f.switch(Conversation)?;
        let card = f.owner.conversation_cards.get_mut(&id).unwrap();
        card.gate.prepared_terminal = Some((card.worker_generation, settings));
        f.terminal_readback = None;
        f.owner.restore_test_plan = Some(target("restore-same"));
        f.action(ConversationAction::SetMode { mode: Terminal });
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let updates = f.take_updates()?;
            assert!(f.terminal_write(b"x".to_vec()).is_err());
            if updates.into_iter().any(|u| rolled_back(u).is_some()) {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "failed terminal did not roll back"
            );
        }
        assert_eq!(f.active_writers(), (false, true));
        assert_eq!(f.terminal_starts(), 2);
        f.owner.shutdown()?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn handoff_establishes_and_refreshes_only_after_success_then_restart_verifies() -> Result<()> {
        use super::super::switch_fixture::SwitchFixture;
        use ConversationMode::{Conversation, Terminal};
        let mut f = SwitchFixture::new()?;
        let id = f.card().to_owned();
        let root = f.path().to_owned();
        f.start_plain_terminal()?;
        f.change_kind("codex")?;
        f.insert_resumable_binding("codex", "thread-1")?;
        f.accept_terminal_identity("thread-1");
        f.disable_conversation_fixtures();
        f.owner.composer_v1 = true;
        f.owner.restore_verification_v1 = true;
        let target = |scenario| peer(&root, scenario, Some("thread-1".into()));
        let baseline = |owner: &ShellOwner| -> Result<Value> {
            Ok(owner.codex_binding(&id)?.unwrap().metadata["restore_baseline"].clone())
        };
        assert!(baseline(&f.owner)?.is_null());
        f.owner.restore_test_plan = Some(target("restore-same"));
        let shell = f.owner.shells.get_mut(&id).unwrap();
        shell.handoff_settings = Some(terminal_sample(&root, false));
        shell.prepared_conversation = Some(terminal_sample(&root, false));
        f.switch(Conversation)?;
        assert_eq!(f.active_writers(), (false, true));
        assert_eq!(baseline(&f.owner)?["facts"]["model"], "fake-model");
        let card = f.owner.conversation_cards.get_mut(&id).unwrap();
        card.gate.prepared_terminal = Some((card.worker_generation, terminal_sample(&root, false)));
        f.terminal_readback = Some(terminal_sample(&root, false));
        f.switch(Terminal)?;
        assert_eq!(f.active_writers(), (true, false));
        let old = baseline(&f.owner)?;
        // The terminal changed model and effort since the last saved baseline.
        let shell = f.owner.shells.get_mut(&id).unwrap();
        shell.handoff_settings = Some(terminal_sample(&root, true));
        shell.prepared_conversation = Some(terminal_sample(&root, true));
        f.terminal_readback = Some(terminal_sample(&root, true));
        f.owner.restore_test_plan = Some(target("restore-change"));
        f.action(ConversationAction::SetMode { mode: Conversation });
        // Stop after Ready but before the final scope check.
        let deadline = Instant::now() + Duration::from_secs(6);
        while !f
            .owner
            .conversation_cards
            .get(&id)
            .is_some_and(|c| matches!(c.state, EngineState::Ready { .. }))
        {
            for u in f.take_updates()? {
                if let ConversationUpdate::SwitchConfirmation { nonce, .. } = u {
                    f.action(ConversationAction::ConfirmSwitch { nonce });
                }
            }
            ensure!(Instant::now() < deadline, "target never became ready");
        }
        assert_eq!(baseline(&f.owner)?, old);
        f.owner.conversation_cards.get_mut(&id).unwrap().start_error = Some("late failure".into());
        f.next(|u| {
            matches!(
                u,
                ConversationUpdate::SwitchFailed(SwitchError::RolledBack { .. })
            )
            .then_some(())
        })?;
        assert_eq!(baseline(&f.owner)?, old);
        assert_eq!(f.active_writers(), (true, false));
        f.owner.restore_test_plan = Some(target("restore-change"));
        f.owner.shells.get_mut(&id).unwrap().prepared_conversation = Some(terminal_sample(&root, true));
        f.switch(Conversation)?;
        let current = baseline(&f.owner)?;
        assert_eq!(current["facts"]["model"], "new-model");
        assert_eq!(current["facts"]["effort"], "high");
        assert_eq!(current["facts"]["id"], "thread-1");
        let card = f.owner.conversation_cards.remove(&id).unwrap();
        card.worker.shutdown()?;
        f.owner.finish_conversation_run(&id, &card)?;
        f.owner.shutdown()?;
        drop(f.owner);
        let matou_native_core::startup::BootstrapResult::Writable {
            connection,
            ownership,
            ..
        } = matou_native_core::startup::open(&root, &Uuid::new_v4().to_string())?
        else {
            anyhow::bail!("db")
        };
        let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        assert_eq!(baseline(&owner)?, current);
        owner.restore_test_plan = Some(target("restore-change"));
        let updates = owner.apply_conversation_action(&root, &id, ConversationAction::Inspect)?;
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ConversationUpdate::Restore(Checking)))
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while !bound(&owner.conversation_cards[&id]) {
            owner.poll_conversations();
            ensure!(Instant::now() < deadline, "restart did not restore");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(owner.conversation_cards[&id].gate.status, Some(Restored));
        owner.shutdown()?;
        Ok(())
    }

    fn poll(owner: &mut ShellOwner, until: impl Fn(&ConversationCard) -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ready_seen = owner.conversation_cards[ID].binding_recorded;
        while !until(&owner.conversation_cards[ID]) {
            let events = owner.poll_conversations();
            for event in &events {
                if let OwnerEvent::Conversation { update, .. } = event {
                    match update {
                        ConversationUpdate::Envelope(e)
                            if matches!(e.event, conversation::ConversationEvent::Ready) =>
                        {
                            assert!(!ready_seen, "duplicate Ready");
                            ready_seen = true;
                        }
                        ConversationUpdate::Envelope(_)
                        | ConversationUpdate::State(EngineState::Ready { .. }) => {
                            assert!(ready_seen, "buffered event bypassed Ready");
                        }
                        _ => {}
                    }
                }
            }
            let card = &owner.conversation_cards[ID];
            if card.gate.locked() {
                assert!(!events.iter().any(|e| matches!(
                    e,
                    OwnerEvent::Conversation {
                        update: ConversationUpdate::Envelope(_)
                            | ConversationUpdate::State(EngineState::Ready { .. }),
                        ..
                    }
                )));
            }
            ensure!(
                Instant::now() < deadline,
                "timeout {:?} {:?}",
                card.state,
                card.gate.status
            );
            std::thread::sleep(Duration::from_millis(3));
        }
        Ok(())
    }
    fn bound(card: &ConversationCard) -> bool {
        card.binding_recorded && matches!(card.state, EngineState::Ready { .. })
    }
    fn close(owner: &mut ShellOwner) -> Result<()> {
        let card = owner.conversation_cards.remove(ID).unwrap();
        let _ = card.worker.shutdown();
        owner.finish_conversation_run(ID, &card)
    }
    #[test]
    #[ignore = "requires isolated native CLI, empty test root and network isolation"]
    fn managed_native_owner_roundtrip_without_input() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let (home, listener, before, _) = conversation::codex::ManagedCodex::isolated_seed(ID)
            .map_err(anyhow::Error::msg)?;
        let root = home.path();
        let mut owner = super::super::interrupted_switch_recovery_tests::open_owner_with_card(root, ID)?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        owner.connection.execute("UPDATE sessions SET kind='codex' WHERE id=?", [ID])?;
        let record = ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            identity: Some(before.id.clone()), ..Default::default()
        };
        record.save(root, ID)?;
        let card = ConversationCard::real_with_listener(owner.session(ID)?.unwrap(), &record,
            listener.resume_plan(&before.id), None, None, Some(listener.clone()))?;
        owner.conversation_cards.insert(ID.into(), card);
        owner.conversation_modes.insert(ID.into());
        poll(&mut owner, bound)?;
        let generation = owner.conversation_cards[ID].worker_generation;
        for mode in [ConversationMode::Terminal, ConversationMode::Conversation] {
            owner.switch_action(root, ID, ConversationAction::SetMode { mode })?;
            assert!(owner.mode_switches.contains_key(ID));
            let deadline = Instant::now() + Duration::from_secs(35);
            while owner.mode_switches.contains_key(ID) {
                assert!(owner.suppress_terminal_write(ID));
                owner.poll(Duration::from_millis(5))?;
                owner.advance_conversation_switches(root, |owner, id, expected| {
                    ensure!(owner.has_managed_relaunch(id), "not a managed relaunch");
                    owner.launch_managed_codex(id, expected, matou_native_terminal::TerminalOptions::new(120,32,8,16))
                });
                ensure!(Instant::now() < deadline, "switch did not complete: {mode:?}");
            }
            assert_eq!(ConversationModeRecord::load(root, ID)?.conversation_mode, mode);
            assert_eq!(owner.codex_binding(ID)?.unwrap().provider_session_id, before.id);
            if mode == ConversationMode::Terminal {
                assert!(!owner.suppress_terminal_write(ID));
                assert!(Arc::ptr_eq(&listener, &owner.codex_terminals[ID].card));
                let until = Instant::now() + Duration::from_millis(500);
                while Instant::now() < until { owner.poll(Duration::from_millis(10))?; }
                assert!(owner.codex_terminals[ID].live());
            }
        }
        let card = &owner.conversation_cards[ID];
        assert!(bound(card) && card.worker_generation != generation);
        assert!(Arc::ptr_eq(&listener, card.gate.managed_codex.as_ref().unwrap()));
        assert_eq!(card.gate.current.as_ref().unwrap().facts, before);
        close(&mut owner)
    }

    fn new_native_card() -> Result<(tempfile::TempDir, ShellOwner)> {
        #[cfg(unix)]
        let parent = Path::new("/tmp").canonicalize()?;
        #[cfg(windows)]
        let parent = PathBuf::from(std::env::var_os("MATOU_TEST_CODEX_ROOT").unwrap());
        let dir = tempfile::tempdir_in(parent)?;
        let root = dir.path();
        let mut owner = super::super::interrupted_switch_recovery_tests::open_owner_with_card(root, ID)?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        owner.connection.execute("UPDATE sessions SET kind='codex' WHERE id=?", [ID])?;
        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            ..Default::default()
        }.save(root, ID)?;
        owner.provider_environment = Some(["HOME", "CODEX_HOME", "USERPROFILE", "LOCALAPPDATA",
                "APPDATA", "TEMP", "TMP", "TMPDIR"].into_iter()
            .map(|k| (k.into(), root.as_os_str().to_owned()))
            .chain(["PATH", "SYSTEMROOT", "WINDIR"].into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k.into(), v))))
            .chain([("MATOU_CODEX_COMMAND".into(), std::env::var_os("MATOU_TEST_CODEX_NATIVE").unwrap())])
            .collect());
        owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        poll(&mut owner, bound)?;
        Ok((dir, owner))
    }

    #[test]
    #[ignore = "requires isolated MATOU_TEST_AGY_NATIVE and local-only network"]
    fn native_acp_empty_resume_keeps_original_id_and_renews_clean_run() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = super::super::interrupted_switch_recovery_tests::open_owner_with_card(root, ID)?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        owner.connection.execute("UPDATE sessions SET kind='antigravity' WHERE id=?", [ID])?;
        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation, ..Default::default()
        }.save(root, ID)?;
        let config = root.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&config)?;
        std::fs::write(config.join("settings.json"), br#"{"modelProvider":"gemini"}"#)?;
        let native = std::env::var_os("MATOU_TEST_AGY_NATIVE").context("isolated CLI required")?;
        owner.provider_environment = Some(["HOME", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP", "TMPDIR"]
            .into_iter().map(|k| (k.into(), root.as_os_str().to_owned()))
            .chain(["PATH", "SYSTEMROOT", "WINDIR"].into_iter()
                .filter_map(|k| std::env::var_os(k).map(|v| (k.into(), v))))
            .chain([("MATOU_ANTIGRAVITY_COMMAND".into(), native),
                ("GEMINI_API_KEY".into(), "test-only".into()),
                ("GOOGLE_GEMINI_BASE_URL".into(), "http://127.0.0.1:1".into())])
            .collect());
        let mut original = None;
        for _ in 0..3 {
            owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
            poll(&mut owner, bound)?;
            let card = &owner.conversation_cards[ID];
            if let Some(expected) = &original {
                assert_eq!(card.identity.as_ref(), Some(expected));
                assert!(card.quit_draft.resumed_empty && card.replay_source.is_none());
                assert_eq!(card.draft.text, "kept");
            } else {
                original = Some(card.identity.clone().context("reservation")?);
                owner.apply_conversation_action(root, ID, ConversationAction::EditDraft {
                    view: Default::default(),
                    generation: card.draft.generation.clone(), version: card.draft.version,
                    request_id: Some(1), edits: None, text: "kept".into(), composing: false,
                })?;
            }
            owner.save_quit_drafts(root)?;
            owner.shutdown_conversations(true)?;
            owner.conversation_cards.remove(ID);
            let saved = ConversationModeRecord::load(root, ID)?;
            assert!(owner.is_unused_card(ID, &saved, owner.antigravity_binding(ID)?.as_ref())?);
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires MATOU_TEST_CODEX_NATIVE and network isolation"]
    fn managed_native_unused_reservation_keeps_the_unsent_draft_only_after_clean_exit() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let (dir, mut owner) = new_native_card()?;
        let root = dir.path();
        let card = &owner.conversation_cards[ID];
        let old = owner.codex_binding(ID)?.unwrap();
        let draft = "not submitted";
        owner.apply_conversation_action(root, ID, ConversationAction::EditDraft {
            view: Default::default(),
            generation: card.draft.generation.clone(), version: card.draft.version,
            request_id: Some(1), edits: None, text: draft.into(), composing: false,
        })?;
        owner.save_quit_drafts(root)?;
        let record = ConversationModeRecord::load(root, ID)?;
        ensure!(record.unused.is_some());
        assert!(!owner.is_unused_card(ID, &record, Some(&old))?);
        owner.shutdown_conversations(true)?;
        owner.conversation_cards.remove(ID);
        assert!(owner.is_unused_card(ID, &record, Some(&old))?);
        assert!(!owner.is_unused_card(ID, &record, None)?);
        owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        poll(&mut owner, bound)?;
        let card = &owner.conversation_cards[ID];
        assert_ne!(card.identity.as_ref(), Some(&old.provider_session_id));
        assert_eq!(card.draft.text, draft);
        assert!(!card.submitted && !card.gate.locked());
        assert!(!owner.is_unused_card(ID, &record, Some(&old))?);
        close(&mut owner)
    }

    #[test]
    #[ignore = "requires MATOU_TEST_CODEX_NATIVE and network isolation"]
    fn managed_native_card_uses_private_service_and_blocks_unverified_terminal() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let (dir, mut owner) = new_native_card()?;
        let root = dir.path();
        let card = &owner.conversation_cards[ID];
        assert!(card.gate.managed_codex.as_ref().unwrap().active());
        let original = card.identity.clone().unwrap();
        owner.switch_action(root, ID, ConversationAction::SetMode { mode: ConversationMode::Terminal })?;
        assert!(matches!(owner.mode_switches[ID].phase, SwitchPhase::ProbeCodex(..)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while owner.mode_switches.contains_key(ID) {
            owner.poll_conversations();
            owner.advance_conversation_switches(root, |_, _, _| panic!("unverified terminal launched"));
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let card = &owner.conversation_cards[ID];
        assert!(bound(card) && owner.suppress_terminal_write(ID));
        assert_eq!(card.identity.as_ref(), Some(&original));
        assert_eq!(owner.codex_binding(ID)?.unwrap().provider_session_id, original);
        close(&mut owner)
    }

    fn initial(root: &Path, kind: &str) -> Result<ShellOwner> {
        initial_with_scenario(root, kind, if kind == "dsh" { "dsh" } else { "restore-same" })
    }
    fn initial_with_scenario(root: &Path, kind: &str, scenario: &str) -> Result<ShellOwner> {
        let mut owner =
            super::super::interrupted_switch_recovery_tests::open_owner_with_card(root, ID)?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        owner
            .connection
            .execute("UPDATE sessions SET kind=? WHERE id=?", [kind, ID])?;
        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            ..Default::default()
        }
        .save(root, ID)?;
        spawn(&mut owner, root, scenario)?;
        poll(&mut owner, bound)?;
        close(&mut owner)?;
        let mut record = ConversationModeRecord::load(root, ID)?;
        record.draft = Some(ConversationDraft {
            text: "saved".into(),
            ..Default::default()
        });
        record.save(root, ID)?;
        Ok(owner)
    }
    #[test]
    fn managed_codex_replay_rejects_unbound_timeline_before_restore() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let home = tempfile::tempdir()?;
        let root = home.path();
        let mut owner = initial(root, "codex")?;
        spawn(&mut owner, root, "restore-same")?;
        let request = ReplayRequest {
            id: 1, scope: ReplayScope::Timeline { snapshot: "old".into() },
            position: conversation::history::ReplayPosition::Latest,
        };
        assert_eq!(owner.read_replay(root, ID, request), Err(HistoryGapKind::InvalidCursor));
        close(&mut owner)
    }

    #[test]
    fn managed_codex_replay_pages_only_the_admitted_ready_without_live_events() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let home = tempfile::tempdir()?;
        let root = home.path();
        let mut owner = initial(root, "codex")?;
        spawn(&mut owner, root, "restore-same")?;
        let card = owner.conversation_cards.get_mut(ID).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while card.gate.locked() {
            card.poll_restore();
            ensure!(Instant::now() < until, "restore timeout");
            std::thread::sleep(Duration::from_millis(3));
        }
        let meta = card.gate.buffer.iter().find_map(|event| match event {
            ConversationWorkerEvent::Envelope(e) if matches!(e.event, conversation::ConversationEvent::Ready) => Some(e.meta.clone()),
            _ => None,
        }).unwrap();
        // Substitute only the private transport's one-shot snapshot; Ready,
        // persistence, inspection, paging and reply delivery use the real owner.
        let (send, inbox) = mpsc::sync_channel(1);
        card.resume_history = Some(inbox);
        let source = ReplaySource::codex(&json!([{"id":"past","status":"completed","items":[
            {"type":"userMessage","content":[{"type":"text","text":"question"},{"type":"image","url":"private"}]},
            {"type":"reasoning","text":"private"}, {"type":"systemMessage","text":"private"},
            {"type":"userMessage","content":[{"type":"text","text":"引用自 private"}]},
            {"type":"commandExecution","status":"completed","exitCode":2,"command":"private","aggregatedOutput":"private"},
            {"type":"agentMessage","text":"answer","account":"private"}
        ]}]));
        send.try_send((meta.clone(), source)).ok().unwrap();
        assert!(card.replay_binding.is_none());
        poll(&mut owner, bound)?;
        let card = &owner.conversation_cards[ID];
        let binding = card.replay_binding.as_ref().unwrap();
        assert_eq!(binding.generation, meta.generation);
        assert_eq!(binding.session_id, meta.session_id);
        assert!(binding.read_on_mount && card.recent_live.is_empty());
        let request = ReplayRequest {
            id: 2, scope: ReplayScope::Timeline { snapshot: binding.snapshot.clone() },
            position: conversation::history::ReplayPosition::Latest,
        };
        assert!(owner.read_replay(root, ID, request.clone()).unwrap());
        let page = loop {
            let result = owner.poll(Duration::ZERO)?.into_iter().find_map(|event| match event {
                OwnerEvent::Conversation { update: ConversationUpdate::HistoryResult { result: HistoryResult::Page(page), .. }, .. } => Some(page),
                _ => None,
            });
            if let Some(page) = result { break page; }
            ensure!(Instant::now() < until, "history timeout");
        };
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.rows[0].payload, "question[图片]");
        assert!(page.images.is_empty());
        assert_eq!(page.rows[1].payload["status"], "Failed");
        assert_eq!(page.rows[2].payload, "answer");
        assert!(!serde_json::to_string(&page)?.contains("private"));
        assert!(page.gap.is_some());
        assert!(matches!(owner.conversation_cards[ID].inspect_replay().collect::<Vec<_>>().as_slice(),
            [ConversationUpdate::HistoryBinding(_)]));
        owner.conversation_cards.get_mut(ID).unwrap().gate.status = Some(Checking);
        assert_eq!(owner.read_replay(root, ID, request.clone()), Err(HistoryGapKind::InvalidCursor));
        owner.conversation_cards.get_mut(ID).unwrap().gate.status = Some(Restored);
        owner.conversation_cards.get_mut(ID).unwrap().identity = Some("different".into());
        assert_eq!(owner.read_replay(root, ID, request.clone()), Err(HistoryGapKind::InvalidCursor));
        owner.conversation_cards.get_mut(ID).unwrap().identity = Some(meta.session_id);
        let panel = ReplayRequest { scope: ReplayScope::Panel, ..request.clone() };
        assert!(owner.read_replay(root, ID, panel).unwrap());
        owner.conversation_cards.get_mut(ID).unwrap().worker_generation += 1;
        while owner.conversation_replay.pending() {
            assert!(!owner.poll(Duration::ZERO)?.iter().any(|event| matches!(event,
                OwnerEvent::Conversation { update: ConversationUpdate::HistoryResult { .. }, .. })));
            ensure!(Instant::now() < until, "late page timeout");
        }
        assert_eq!(owner.read_replay(root, ID, request), Err(HistoryGapKind::InvalidCursor));
        close(&mut owner)
    }

    #[test]
    fn restore_database_restart_confirm_pause_and_next_turn() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let root = root.as_path();
        let mut owner = initial(root, "codex")?;
        let original = owner.codex_binding(ID)?.unwrap().metadata;
        let base = &original["restore_baseline"];
        assert_eq!(base["version"], 1);
        assert_eq!(base["facts"]["id"], "thread-1");
        assert_eq!(base["facts"]["model"], "fake-model");
        assert_eq!(base["facts"]["effort"], "low");
        assert_eq!(base["facts"]["route"], "fixture");
        assert!(!base["facts"]["permission"].is_null());
        owner.shutdown()?;
        drop(owner);
        let matou_native_core::startup::BootstrapResult::Writable {
            connection,
            ownership,
            ..
        } = matou_native_core::startup::open(root, &Uuid::new_v4().to_string())?
        else {
            anyhow::bail!("db")
        };
        let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
        owner.composer_v1 = true;
        owner.conversation_fixtures = false;
        assert_eq!(owner.codex_binding(ID)?.unwrap().metadata, original);
        let legacy = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        assert!(legacy.iter().any(|u|matches!(u,ConversationUpdate::Error{message,..} if message==UNVERIFIED_RESTORE_MESSAGE)));
        owner.restore_verification_v1 = true;
        spawn(&mut owner, root, "restore-wide")?;
        poll(&mut owner, |c| {
            c.gate.status == Some(Blocked(RestoreReason::PermissionWider))
        })?;
        assert_eq!(owner.conversation_cards[ID].state, EngineState::Stopped);
        for accept in [false, true] {
            spawn(&mut owner, root, "restore-change")?;
            poll(&mut owner, |c| {
                matches!(c.gate.status, Some(Confirm { .. }))
            })?;
            let Some(Confirm {
                nonce,
                model,
                effort,
                permission: None,
                network_restricted: false,
            }) = owner.conversation_cards[ID].gate.status.clone()
            else {
                unreachable!()
            };
            assert_eq!(model, Some(["fake-model".into(), "new-model".into()]));
            assert_eq!(effort, Some(["low".into(), "high".into()]));
            assert_eq!(owner.codex_binding(ID)?.unwrap().metadata, original);
            assert_eq!(owner.conversation_cards[ID].draft.text, "saved");
            owner.apply_conversation_action(
                root,
                ID,
                ConversationAction::DecideRestore {
                    nonce: "stale".into(),
                    accept: true,
                },
            )?;
            assert!(owner.conversation_cards[ID].gate.locked());
            owner.apply_conversation_action(
                root,
                ID,
                ConversationAction::DecideRestore { nonce, accept },
            )?;
            if accept {
                poll(&mut owner, bound)?;
            } else {
                poll(&mut owner, |c| {
                    c.gate.status == Some(Blocked(RestoreReason::UserDeclined))
                })?;
                assert_eq!(owner.codex_binding(ID)?.unwrap().metadata, original);
                assert_eq!(owner.conversation_cards[ID].draft.text, "saved");
            }
            if accept {
                close(&mut owner)?;
            }
        }
        assert_eq!(
            owner.codex_binding(ID)?.unwrap().metadata["restore_baseline"]["facts"]["model"],
            "new-model"
        );
        spawn(&mut owner, root, "restore-change")?;
        poll(&mut owner, bound)?;
        assert_eq!(owner.conversation_cards[ID].gate.status, Some(Restored));
        owner
            .conversation_cards
            .get_mut(ID)
            .unwrap()
            .submit("next".into(), None, SendIntent::NewTurn, false)
            .unwrap();
        poll(&mut owner, |c| c.pending.is_none())?;
        let frames = std::fs::read_to_string(root.join("frames"))?;
        assert_eq!(frames.matches("turn/start").count(), 1);
        assert!(!frames.contains("never"));
        close(&mut owner)
    }
    #[test]
    fn old_text_client_cannot_reopen_a_dsh_binding_that_requires_verification() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = initial(root, "dsh")?;
        let bound = owner.dsh_binding(ID)?.unwrap();
        assert!(!bound.metadata["restore_baseline"].is_null());
        owner.composer_v1 = false;
        owner.restore_verification_v1 = false;
        let updates = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        assert!(updates.iter().any(|u| matches!(u,
            ConversationUpdate::Error { message, .. } if message == UNVERIFIED_RESTORE_MESSAGE)));
        assert!(updates.iter().any(|u| matches!(u, ConversationUpdate::Draft(d) if d.text == "saved")));
        assert!(!owner.conversation_cards.contains_key(ID));
        assert_eq!(owner.dsh_binding(ID)?.unwrap().metadata, bound.metadata);
        Ok(())
    }

    #[test]
    fn restore_dsh_without_native_creation_time_blocks_before_starting_a_writer() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = initial(root, "dsh")?;
        let bound = owner.dsh_binding(ID)?.unwrap();
        owner.restore_test_plan = Some(peer(root, "dsh", Some(bound.provider_session_id)));
        let updates = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        assert!(updates.iter().any(|u| matches!(u,
            ConversationUpdate::Restore(Blocked(RestoreReason::BaselineMissing)))));
        assert!(updates.iter().any(|u| matches!(u, ConversationUpdate::Draft(d) if d.text == "saved")));
        assert!(!owner.conversation_cards.contains_key(ID));
        assert_eq!(owner.dsh_binding(ID)?.unwrap().metadata, bound.metadata);
        Ok(())
    }

    #[test]
    fn legacy_cli_binding_without_baseline_auto_adopts_and_persists_baseline() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let root = root.as_path();
        let mut owner = initial(root, "codex")?;
        let cwd = owner.session(ID)?.unwrap().cwd;
        // Strip restore_baseline and mark stale CLI 'restoring' state to simulate
        // an existing historical CLI session opened under unified UI Conversation mode.
        let legacy_meta = json!({
            "provider": "codex",
            "cwd": cwd,
            "model": "legacy-cli-model",
            "permissionMode": "default"
        });
        owner.connection.execute(
            "UPDATE provider_bindings
                SET metadata_json = ?1,
                    resume_state = 'failed',
                    restore_state = 'failed',
                    restore_error = 'provider process could not start',
                    invalidated_at = 42
              WHERE session_id = ?2",
            rusqlite::params![legacy_meta.to_string(), ID],
        )?;
        assert_eq!(owner.clear_stale_restoring_agent_bindings()?, 1);
        let rehabilitated = owner.codex_binding(ID)?.unwrap();
        assert_eq!(rehabilitated.restore_state, "none");
        assert!(rehabilitated.resumable);
        // Re-open with unified_agent_view (composer_v1 + restore_verification_v1)
        // and verify it seamlessly adopts the legacy binding on matching identity.
        owner.shutdown()?;
        drop(owner);
        let matou_native_core::startup::BootstrapResult::Writable {
            connection,
            ownership,
            ..
        } = matou_native_core::startup::open(root, &Uuid::new_v4().to_string())?
        else {
            anyhow::bail!("db")
        };
        let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        spawn(&mut owner, root, "restore-same")?;
        poll(&mut owner, bound)?;
        assert_eq!(owner.conversation_cards[ID].gate.status, Some(Restored));
        let updated = owner.codex_binding(ID)?.unwrap();
        assert_eq!(updated.restore_state, "none");
        assert_eq!(updated.metadata["restore_baseline"]["version"], 1);
        assert_eq!(updated.metadata["restore_baseline"]["facts"]["id"], "thread-1");
        close(&mut owner)
    }

    #[test]
    fn legacy_unbound_and_pending_cards_report_legacy_unbound_not_identity_mismatch() -> Result<()> {
        let _guard = TEST_CARD.lock().unwrap();
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let root = root.as_path();
        let mut owner = initial(root, "codex")?;
        owner.shutdown()?;
        drop(owner);

        // Case 1: legacy terminal card with NO provider_bindings row and bare conversation mode file.
        let matou_native_core::startup::BootstrapResult::Writable {
            connection,
            ownership,
            ..
        } = matou_native_core::startup::open(root, &Uuid::new_v4().to_string())?
        else {
            anyhow::bail!("db")
        };
        let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        owner.conversation_fixtures = false;
        owner
            .connection
            .execute("UPDATE sessions SET kind = 'antigravity' WHERE id = ?1", [ID])?;
        owner
            .connection
            .execute("DELETE FROM provider_bindings WHERE session_id = ?1", [ID])?;
        owner.connection.execute(
            "INSERT INTO session_runs (id, session_id, ordinal, runtime_generation, profile,
             status, cols, rows, started_at, ended_at, exit_code)
             VALUES ('legacy-run-1', ?1, 99, 'old', 'antigravity', 'exited', 80, 24, 1, 2, 0)",
            [ID],
        )?;
        let bare = ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            ..Default::default()
        };
        bare.save(root, ID)?;
        let updates = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        assert!(
            updates.iter().any(|u| matches!(
                u,
                ConversationUpdate::Restore(Blocked(RestoreReason::LegacyUnbound))
            )),
            "no-binding legacy card must emit LegacyUnbound, got {updates:?}"
        );

        // Case 2: legacy card stuck on pending-* / unknown binding.
        owner.connection.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
             resume_state, metadata_json, created_at, updated_at)
             VALUES (?1, ?2, 'antigravity', ?3, 'unknown', '{\"permissionMode\":\"turbo\"}', 1, 1)",
            rusqlite::params![format!("pending:{ID}"), ID, format!("pending-{ID}")],
        )?;
        let updates = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        assert!(
            updates.iter().any(|u| matches!(
                u,
                ConversationUpdate::Restore(Blocked(RestoreReason::LegacyUnbound))
            )),
            "pending/unknown legacy binding must emit LegacyUnbound, got {updates:?}"
        );
        assert!(is_missing_session_error(
            "No conversation found with session ID: 20be8754-fda9-4a26-b613-e9ec8c1f32b6"
        ));
        assert!(!is_missing_session_error("network timeout"));
        Ok(())
    }
}
