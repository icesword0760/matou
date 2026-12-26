//! One choice for all windows. Only the runtime can see work outside the
//! selected canvas, reserve each writer and commit the preference.
use super::*;
use crate::host::RecoveryState;

pub(super) struct Change {
    target: ConversationMode,
    participants: Vec<(String, String)>,
    skipped: BTreeSet<String>,
    host_busy: HashSet<String>,
    rollback: Option<String>,
    refusal: Option<String>,
    preparing: bool,
    opening: Option<Instant>,
}

impl Change {
    fn new(
        target: ConversationMode,
        participants: Vec<(String, String)>,
        skipped: BTreeSet<String>,
        host_busy: HashSet<String>,
        rollback: Option<String>,
    ) -> Self {
        Self {
            target,
            preparing: !participants.is_empty(),
            opening: None,
            participants,
            skipped,
            host_busy,
            rollback,
            refusal: None,
        }
    }
}

fn encoded_card_stem(card_id: &str) -> String {
    card_id
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl ShellOwner {
    pub(crate) fn agent_view_busy(&self) -> bool {
        self.agent_view_change.is_some()
    }

    pub(crate) fn starting_agent_terminal(&self, id: &str) -> bool {
        self.starting_agent_terminals.contains_key(id)
    }

    pub(crate) fn card_conversation_mode(&self, root: &Path, id: &str) -> ConversationMode {
        ConversationModeRecord::load(root, id)
            .map(|record| {
                if record.reserving_terminal && !self.starting_agent_terminals.contains_key(id) {
                    ConversationMode::Terminal
                } else {
                    record.conversation_mode
                }
            })
            .unwrap_or_else(|_| ConversationMode::agent_launch_mode(root))
    }

    pub(crate) fn unified_agent_view(&self) -> bool {
        self.composer_v1 && self.restore_verification_v1 && !self.conversation_fixtures
    }

    pub(crate) fn mark_promoted_terminal(
        &mut self,
        id: &str,
        run_id: &str,
        permission: &'static str,
    ) {
        if let Some(shell) = self.shells.get_mut(id).filter(|s| s.run_id == run_id) {
            shell.promoted_permission = Some(permission);
        }
    }

    // Before any keystroke a newly promoted CLI may not have a native id
    // yet. This receipt belongs only to the current run. Never infer an
    // empty session from a missing history file, a failed read or a restart.
    pub(super) fn untouched_terminal(&self, id: &str) -> Option<&'static str> {
        let shell = self.shells.get(id)?;
        let mode = shell.promoted_permission?;
        if shell.is_shell
            || shell.ended
            || shell.retiring
            || !shell.emitted_output
            || shell
                .terminal_edited
                .load(std::sync::atomic::Ordering::Relaxed)
            || shell
                .switch_submission_pending
                .load(std::sync::atomic::Ordering::Relaxed)
            || shell
                .hook
                .as_ref()
                .is_some_and(|h| h.last_submission.is_some())
        {
            return None;
        }
        Some(mode)
    }

    pub(super) fn waiting_for_other_agents(&self, id: &str) -> bool {
        self.agent_view_change
            .as_ref()
            .is_some_and(|change| change.preparing)
            && self.changing_agent_view(id)
    }

    pub(super) fn remember_view_refusal(&mut self, id: &str, error: &SwitchError) {
        let Some(change) = self.agent_view_change.as_mut() else {
            return;
        };
        let Some((_, name)) = change.participants.iter().find(|(card, _)| card == id) else {
            return;
        };
        let reason = match error {
            SwitchError::Unavailable(reason) => reason.as_str(),
            SwitchError::WaitingForIdentity => "正在确认会话，请稍后重试。",
            SwitchError::NeedsConfirmation { .. } => "仍有待处理的任务或输入，请处理后重试。",
            SwitchError::StopUnconfirmed => "尚未确认原会话已停止，请先检查这张卡片。",
            SwitchError::RolledBack { .. } => "未能恢复原会话，已回到原界面。",
            SwitchError::RecoveryFailed { .. } => "无法重新连接。请先恢复这张卡片。",
        };
        change
            .refusal
            .get_or_insert_with(|| format!("「{name}」{reason}"));
    }

    pub(crate) fn changing_agent_view(&self, id: &str) -> bool {
        self.agent_view_change
            .as_ref()
            .is_some_and(|change| change.participants.iter().any(|(card, _)| card == id))
    }

    // The control client (including the shell's cc function) can create an
    // agent directly, without a shell promotion. Inspect and the launch queue
    // race each other. Both must make the same decision before any PTY exists.
    pub(crate) fn align_agent_launch(&mut self, root: &Path, id: &str) -> Result<()> {
        if !self.composer_v1
            || self.conversation_fixtures
            || self.agent_view_busy()
            || self.starting_agent_terminal(id)
            || self.has_shell_worker(id)
            || self.conversation_cards.contains_key(id)
            || self.mode_switches.contains_key(id)
            || self.conversation_modes.contains(id)
            || self.pending_conversation_starts.contains(id)
        {
            return Ok(());
        }
        let Some(stored) = self.session(id)? else {
            return Ok(());
        };
        if stored.archived_at.is_some()
            || stored.kind == "shell"
            || conversation::provider::ProviderProfile::for_card_kind(&stored.kind).is_err()
        {
            return Ok(());
        }
        let mut record = ConversationModeRecord::load(root, id)?;
        if record.conversation_mode == ConversationMode::Conversation
            && record.awaiting_agent_choice
        {
            self.conversation_modes.insert(id.to_owned());
            return Ok(());
        }
        if record.reserving_terminal && !self.starting_agent_terminals.contains_key(id) {
            record.conversation_mode = ConversationMode::Terminal;
            record.manual_override = record.reserving_manual_override;
            record.reserving_terminal = false;
            record.reserving_manual_override = false;
            record.save(root, id)?;
            self.conversation_modes.remove(id);
        }
        let desired = if record.manual_override {
            record.conversation_mode
        } else {
            ConversationMode::agent_launch_mode(root)
        };
        if desired == ConversationMode::Conversation && self.fresh_sibling_session(id)? {
            return self.open_promoted_agent_in_conversation(root, id, "default");
        }
        if !self.unified_agent_view() {
            return Ok(());
        }
        let reserved =
            record.identity.is_none() && record.unused.as_ref().is_some_and(|u| u.terminal);
        if record.switching
            || record.switch_error().is_some()
            || !record.manual_override
                && !reserved
                && !root
                    .join(ConversationMode::AGENT_LAUNCH_PREFERENCE)
                    .is_file()
        {
            return Ok(());
        }
        if desired == ConversationMode::Terminal
            && matches!(stored.kind.as_str(), "codex" | "claude-code" | "dsh")
            && self.fresh_sibling_session(id)?
        {
            return self.reserve_terminal(root, id, "default", true);
        }
        if desired == record.conversation_mode
            && (desired == ConversationMode::Conversation || stored.kind != "codex" && !reserved)
        {
            return Ok(());
        }
        let bound = self.environment_provider_binding(id, &stored.kind)?;
        // An archived/parked agent may not have had a live writer at
        // switch time. Reconcile before the first frame, never by opening a
        // second interactive surface. Normal restore checks still apply.
        if desired == ConversationMode::Conversation && record.conversation_mode != desired {
            if !reserved && let Some(binding) = bound.as_ref().filter(|b| b.resumable) {
                record
                    .identity
                    .get_or_insert_with(|| binding.provider_session_id.clone());
            }
            record.conversation_mode = desired;
            record.save(root, id)?;
        } else if desired == ConversationMode::Terminal
            && (record.conversation_mode != desired
                || reserved
                || stored.kind == "codex"
                    && bound.as_ref().is_some_and(|b| {
                        b.resumable
                            && !b.metadata["restore_baseline"].is_null()
                            && b.metadata["codexPermissionPending"].is_null()
                            && b.restore_state != "failed"
                    }))
        {
            self.reserve_terminal(root, id, "default", false)?;
        }
        Ok(())
    }

    fn agent_view_participants(
        &self,
        root: &Path,
        target: ConversationMode,
        scheduled: &HashMap<String, RecoveryState>,
        host_busy: &HashSet<String>,
    ) -> Result<(Vec<(String, String)>, BTreeSet<String>)> {
        ensure!(!self.control_is_read_only()?, "当前为只读模式，无法切换。");
        ensure!(
            self.agent_view_change.is_none(),
            "有卡片正在切换，请稍后重试。"
        );
        let ids: BTreeSet<_> = self
            .shells
            .iter()
            .filter(|(_, s)| !s.ended)
            .map(|(id, _)| id)
            .chain(self.conversation_cards.keys())
            .chain(self.pending_conversation_starts.iter())
            .chain(self.mode_switches.keys())
            .chain(self.starting_agent_terminals.keys())
            .chain(self.control_switches.keys())
            .chain(scheduled.keys())
            .chain(host_busy.iter())
            .collect();
        let mut participants = Vec::new();
        let mut skipped = BTreeSet::new();
        for id in ids {
            let Some(session) = self.session(id)? else {
                continue;
            };
            if session.archived_at.is_some()
                || session.kind == "shell"
                || conversation::provider::ProviderProfile::for_card_kind(&session.kind).is_err()
            {
                continue;
            }
            let record = ConversationModeRecord::load(root, id)?;
            let effective_mode =
                if record.reserving_terminal && !self.starting_agent_terminals.contains_key(id) {
                    ConversationMode::Terminal
                } else {
                    record.conversation_mode
                };
            // Cards already in the target mode never need to switch and must
            // never block idle cards even if they are actively running tasks.
            if effective_mode == target {
                continue;
            }
            let (status, workspace, scene): (String, Option<String>, Option<String>) =
                self.connection.query_row(
                    "SELECT s.work_status, w.name, sc.name FROM sessions s
                     LEFT JOIN tasks t ON t.id=s.task_id
                     LEFT JOIN workspaces w ON w.id=t.workspace_id
                     LEFT JOIN session_canvas_memberships m ON m.session_id=s.id
                     LEFT JOIN scenes sc ON sc.id=m.scene_id WHERE s.id=?",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?;
            let title = if session.title.trim().is_empty() {
                session.kind
            } else {
                session.title
            };
            let name = [workspace, scene, Some(title)]
                .into_iter()
                .flatten()
                .filter(|part| !part.trim().is_empty())
                .map(|s| {
                    let mut chars = s.trim().chars().filter(|c| !c.is_control());
                    let mut short = chars.by_ref().take(18).collect::<String>();
                    if chars.next().is_some() {
                        short.push('…');
                    }
                    short
                })
                .collect::<Vec<_>>()
                .join(" › ");
            let card = self.conversation_cards.get(id);
            let state = card.map(|c| c.state);
            let is_busy_or_blocked = host_busy.contains(id)
                || self.mode_switches.contains_key(id)
                || self.starting_agent_terminals.contains_key(id)
                || self.control_switches.contains_key(id)
                || matches!(
                    scheduled.get(id),
                    Some(RecoveryState::Failed(_) | RecoveryState::StartFailed(_))
                )
                || status == "needs-input"
                || matches!(state, Some(EngineState::Ready { waiting: true, .. }))
                || status == "running"
                || matches!(
                    state,
                    Some(EngineState::Ready {
                        root_running: true,
                        ..
                    })
                )
                || matches!(state, Some(EngineState::Ready { background_tasks, .. }) if background_tasks > 0)
                || self.pending_session_permission(id)?.is_some()
                || self.pending_conversation_starts.contains(id)
                || card.is_some_and(|c| {
                    !matches!(c.state, EngineState::Ready { idle: true, .. })
                        || c.gate.locked()
                        || c.composer.permission_locked()
                        || c.pending.is_some()
                        || c.materials.occupied()
                        || c.composer.busy(&c.draft)
                        || c.composing
                        || c.continuation.blocks_switch()
                        || c.outbox.active()
                })
                || record.continuations.blocks_switch()
                || record.switching
                || record.switch_failure.is_some()
                || (effective_mode == ConversationMode::Terminal && !self.has_shell_worker(id));
            if is_busy_or_blocked {
                // Keep busy/waiting cards undisturbed in their current mode.
                skipped.insert(id.clone());
                continue;
            }
            participants.push((id.clone(), name));
        }
        Ok((participants, skipped))
    }

    pub(crate) fn begin_agent_view_change(
        &mut self,
        root: &Path,
        target: ConversationMode,
        scheduled: &HashMap<String, RecoveryState>,
    ) -> Result<()> {
        self.begin_agent_view_change_with_busy(root, target, scheduled, &HashSet::new())
    }

    pub(crate) fn begin_agent_view_change_with_busy(
        &mut self,
        root: &Path,
        target: ConversationMode,
        scheduled: &HashMap<String, RecoveryState>,
        host_busy: &HashSet<String>,
    ) -> Result<()> {
        self.begin_agent_view_change_inner(root, target, scheduled, host_busy, BTreeSet::new())
    }

    fn begin_agent_view_change_inner(
        &mut self,
        root: &Path,
        target: ConversationMode,
        scheduled: &HashMap<String, RecoveryState>,
        host_busy: &HashSet<String>,
        prior_skipped: BTreeSet<String>,
    ) -> Result<()> {
        ensure!(!self.saving_ag_folder(), "正在确认目录，请稍后再切换。");
        self.ag_folder = None;
        let (participants, mut skipped) =
            self.agent_view_participants(root, target, scheduled, host_busy)?;
        skipped.extend(prior_skipped);
        let mut change = Change::new(
            target,
            participants.clone(),
            skipped,
            host_busy.clone(),
            None,
        );
        // A background canvas has no Inspect until the user visits it. For
        // an explicit change, open only cards already scheduled for restore,
        // in the current view. If one turns out busy on handshake, skip it.
        if target == ConversationMode::Terminal
            && participants
                .iter()
                .any(|(id, _)| !self.conversation_cards.contains_key(id))
        {
            change.opening = Some(Instant::now());
            self.agent_view_change = Some(change);
            for (id, _) in &participants {
                if !self.conversation_cards.contains_key(id) {
                    self.conversation_action(root, id, ConversationAction::Inspect);
                }
            }
            return Ok(());
        }
        self.agent_view_change = Some(change);
        // Switch every idle card that passes its preflight probe. If an
        // individual card cannot switch right now, skip it undisturbed rather
        // than blocking all other idle cards.
        // A stalled card must not delay the shutdown signal to other cards.
        if target == ConversationMode::Terminal {
            for (id, _) in &participants {
                if let Some(tabs) = self.asides.get_mut(id) {
                    for aside in tabs.values_mut() {
                        aside.request_close();
                    }
                }
            }
        }
        let mut active_participants = Vec::with_capacity(participants.len());
        for (id, name) in participants {
            let cleanup = if target == ConversationMode::Terminal {
                self.close_card_asides(&id)
            } else {
                Ok(())
            };
            let attempt = cleanup.and_then(|_| {
                self.switch_action(root, &id, ConversationAction::SetMode { mode: target })
            });
            if attempt.is_err() || !self.mode_switches.contains_key(&id) {
                self.switch_approvals.remove(&id);
                self.mode_switches.remove(&id);
                if let Some(change) = self.agent_view_change.as_mut() {
                    change.refusal = None;
                    change.skipped.insert(id);
                }
            } else {
                active_participants.push((id, name));
            }
        }
        if let Some(change) = self.agent_view_change.as_mut() {
            change.preparing = !active_participants.is_empty();
            change.participants = active_participants;
        }
        Ok(())
    }

    fn commit_global_agent_view_preference(
        &self,
        root: &Path,
        target: ConversationMode,
        skipped: &BTreeSet<String>,
    ) -> Result<()> {
        let pref_path = root.join(ConversationMode::AGENT_LAUNCH_PREFERENCE);
        let previous_pref = std::fs::read(&pref_path).ok();
        target.save_agent_launch_mode(root)?;
        let update_overrides = (|| -> Result<()> {
            let mut keep_encoded = BTreeSet::new();
            for id in skipped {
                let mut record = ConversationModeRecord::load(root, id)?;
                if record.conversation_mode != target && !record.switching {
                    record.manual_override = true;
                    record.save(root, id)?;
                    keep_encoded.insert(encoded_card_stem(id));
                }
            }
            ConversationModeRecord::clear_manual_overrides_except(root, &keep_encoded)
        })();
        if let Err(err) = update_overrides {
            match previous_pref {
                Some(bytes) => {
                    let _ = std::fs::write(&pref_path, bytes);
                }
                None => {
                    let _ = std::fs::remove_file(&pref_path);
                }
            }
            return Err(err);
        }
        Ok(())
    }

    // A result is sent after all participating idle cards either reach target
    // or are isolated into skipped; healthy switched cards are never rolled back.
    pub(crate) fn finish_agent_view_change(
        &mut self,
        root: &Path,
    ) -> Option<(ConversationMode, Option<String>)> {
        let change = self.agent_view_change.as_ref()?;
        if let Some(since) = change.opening {
            let target = change.target;
            let mut waiting = false;
            let mut newly_skipped = Vec::new();
            for (id, _) in &change.participants {
                let ready = self
                    .conversation_cards
                    .get(id)
                    .context("未能恢复连接")
                    .and_then(|card| card.ready_for_terminal(since));
                match ready {
                    Ok(true) => (),
                    Ok(false) => waiting = true,
                    Err(_) => newly_skipped.push(id.clone()),
                }
            }
            if !newly_skipped.is_empty()
                && let Some(change) = self.agent_view_change.as_mut()
            {
                change
                    .participants
                    .retain(|(id, _)| !newly_skipped.contains(id));
                change.skipped.extend(newly_skipped);
            }
            if waiting && self.agent_view_change.as_ref().is_some_and(|c| {
                c.participants.iter().any(|(id, _)| {
                    self.conversation_cards
                        .get(id)
                        .and_then(|card| card.ready_for_terminal(since).ok())
                        != Some(true)
                })
            }) {
                return None;
            }
            let (prior_skipped, saved_host_busy) = self
                .agent_view_change
                .take()
                .map(|c| (c.skipped, c.host_busy))
                .unwrap_or_default();
            return self
                .begin_agent_view_change_inner(
                    root,
                    target,
                    &HashMap::new(),
                    &saved_host_busy,
                    prior_skipped,
                )
                .err()
                .map(|error| (target, Some(error.to_string())));
        }
        if change.preparing {
            if change
                .participants
                .iter()
                .any(|(id, _)| !self.mode_switches.contains_key(id))
            {
                if let Some(change) = self.agent_view_change.as_mut() {
                    let dropped: Vec<String> = change
                        .participants
                        .iter()
                        .filter(|(id, _)| !self.mode_switches.contains_key(id))
                        .map(|(id, _)| id.clone())
                        .collect();
                    if change.rollback.is_none() && !dropped.is_empty() {
                        for id in &dropped {
                            self.switch_approvals.remove(id);
                        }
                        change.participants.retain(|(id, _)| !dropped.contains(id));
                        change.skipped.extend(dropped);
                        change.refusal = None;
                        change.preparing = !change.participants.is_empty();
                    }
                }
            }
            let change = self.agent_view_change.as_ref()?;
            if change.preparing {
                if change
                    .participants
                    .iter()
                    .all(|(id, _)| matches!(self.mode_switches[id].phase, SwitchPhase::Prepared(..)))
                {
                    self.agent_view_change.as_mut()?.preparing = false;
                }
                return None;
            }
        }
        let change = self.agent_view_change.as_ref()?;
        if change.participants.iter().any(|(id, _)| {
            self.mode_switches
                .get(id)
                .is_some_and(|s| !matches!(s.phase, SwitchPhase::Unconfirmed))
        }) {
            return None;
        }
        let mut change = self.agent_view_change.take()?;
        let target = change.target;
        for (id, _) in change.participants {
            let reached = ConversationModeRecord::load(root, &id).is_ok_and(|r| {
                r.conversation_mode == target && !r.switching && r.switch_error().is_none()
            });
            if !reached {
                change.skipped.insert(id);
            }
        }
        if let Some(error) = change.rollback {
            return Some((target, Some(error)));
        }
        match self.commit_global_agent_view_preference(root, target, &change.skipped) {
            Ok(()) => Some((target, None)),
            Err(err) => Some((target, Some(format!("未能保存 Agent 界面设置：{err}")))),
        }
    }
}

impl ConversationCard {
    // Wait only for the connection, never for a user decision or running job.
    fn ready_for_terminal(&self, since: Instant) -> Result<bool> {
        ensure!(
            !self.worker_failed
                && !matches!(
                    self.gate.status,
                    Some(RestoreStatus::Blocked(_) | RestoreStatus::Confirm { .. })
                ),
            "需要先确认恢复设置"
        );
        match self.state {
            EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            } => {
                if self.binding_recorded && !self.gate.locked() {
                    return Ok(true);
                }
            }
            EngineState::Ready { .. } => anyhow::bail!("有任务或问题待处理"),
            EngineState::Starting | EngineState::Recovering => (),
            _ => anyhow::bail!("未能恢复连接"),
        }
        ensure!(since.elapsed() < Duration::from_secs(20), "等待连接超时");
        Ok(false)
    }
}

// A CLI opened first needs the same live provider connection and settings
// receipt as a CLI opened from a conversation. Reserve the identity without a
// prompt or a visible conversation, then attach the real native UI. We never
// infer a sandbox, account or model from the title of a terminal.
pub(super) struct TerminalStart {
    since: Instant,
    connecting: bool,
    original: ConversationModeRecord,
}

impl ShellOwner {
    pub(crate) fn reserve_terminal(
        &mut self,
        root: &Path,
        id: &str,
        permission: &str,
        fresh: bool,
    ) -> Result<()> {
        let mut original = ConversationModeRecord::load(root, id)?;
        original.reserving_terminal = false;
        original.reserving_manual_override = false;
        if fresh {
            self.open_promoted_agent_in_conversation(root, id, permission)?;
            let mut record = ConversationModeRecord::load(root, id)?;
            record.reserving_terminal = true;
            record.reserving_manual_override = original.manual_override;
            record.save(root, id)?;
        } else {
            let mut record = original.clone();
            record.conversation_mode = ConversationMode::Conversation;
            record.reserving_terminal = true;
            record.reserving_manual_override = original.manual_override;
            record.save(root, id)?;
            self.conversation_modes.insert(id.to_owned());
        }
        self.starting_agent_terminals.insert(
            id.into(),
            TerminalStart {
                since: Instant::now(),
                connecting: false,
                original,
            },
        );
        if let Err(e) = self.conversation_card(root, id) {
            self.cancel_terminal_reservation(root, id)?;
            return Err(e);
        }
        Ok(())
    }

    pub(crate) fn reserved_terminals(&self) -> Vec<String> {
        self.starting_agent_terminals.keys().cloned().collect()
    }

    pub(crate) fn advance_terminal_reservation(&mut self, root: &Path, id: &str) -> Result<bool> {
        let Some(pending) = self.starting_agent_terminals.get(id) else {
            return Ok(false);
        };
        if self.mode_switches.contains_key(id) {
            return Ok(false);
        }
        if pending.connecting {
            let mut record = ConversationModeRecord::load(root, id)?;
            ensure!(
                self.has_shell_worker(id)
                    && !self.conversation_cards.contains_key(id)
                    && record.conversation_mode == ConversationMode::Terminal,
                "无法连接原生终端。"
            );
            let original_manual = pending.original.manual_override;
            self.starting_agent_terminals.remove(id);
            if record.manual_override != original_manual
                || record.reserving_terminal
                || record.reserving_manual_override
            {
                record.manual_override = original_manual;
                record.reserving_terminal = false;
                record.reserving_manual_override = false;
                record.save(root, id)?;
            }
            self.publish_switch(id, ConversationUpdate::Mode(ConversationMode::Terminal));
            return Ok(true);
        }
        let card = self
            .conversation_cards
            .get(id)
            .context("Agent 会话已关闭。")?;
        if !card.ready_for_terminal(pending.since)? {
            return Ok(false);
        }
        self.close_card_asides(id)?;
        self.switch_action(
            root,
            id,
            ConversationAction::SetMode {
                mode: ConversationMode::Terminal,
            },
        )?;
        ensure!(
            self.mode_switches.contains_key(id),
            "无法确认 CLI 的会话设置。"
        );
        self.starting_agent_terminals
            .get_mut(id)
            .unwrap()
            .connecting = true;
        Ok(false)
    }

    pub(crate) fn cancel_terminal_reservation(&mut self, root: &Path, id: &str) -> Result<()> {
        ensure!(
            !self.mode_switches.contains_key(id) && !self.has_shell_worker(id),
            "原会话尚未退出，请稍后重试。"
        );
        if let Some(card) = self.conversation_cards.get(id) {
            ensure!(
                card.pending.is_none()
                    && !card.composing
                    && !matches!(card.state, EngineState::Ready { idle: false, .. }),
                "请先处理原会话中的任务。"
            );
            card.worker.shutdown()?;
            let card = self.conversation_cards.remove(id).unwrap();
            self.finish_conversation_run(id, &card)?;
        }
        if let Some(pending) = self.starting_agent_terminals.remove(id) {
            pending.original.save(root, id)?;
        }
        self.pending_conversation_starts.remove(id);
        self.conversation_modes.remove(id);
        Ok(())
    }
}

/// Claude reserves a UUID at launch. Before the first message there is no
/// JSONL file, so --resume would fail even though a live writer owns the ID.
/// Pin the selections on that writer and use --session-id only for this case.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ClaudeTransfer {
    pub(super) id: String,
    pub(super) empty: bool,
    pub(super) settings: Value,
}

impl ClaudeTransfer {
    fn selections(metadata: &Value) -> Option<Value> {
        let mut values = json!({});
        for key in ["providerConfigId", "model", "permissionMode"] {
            values[key] = Value::String(metadata[key].as_str()?.to_string());
        }
        for key in ["effort", "assignedRole", "modelSelection"] {
            if let Some(value) = metadata[key].as_str() {
                values[key] = value.into();
            }
        }
        Some(values)
    }

    pub(super) fn validate(&self, settings: &Value) -> Result<()> {
        ensure!(
            Self::selections(settings).as_ref() == Some(&self.settings),
            "Claude 服务商、模型或权限已变化，无法沿用原会话。"
        );
        Ok(())
    }
}

impl ShellOwner {
    pub(super) fn claude_transfer(
        &self,
        id: &str,
        mode: ConversationMode,
        record: &ConversationModeRecord,
        scope: &SwitchScope,
    ) -> Option<ClaudeTransfer> {
        if scope.kind != "claude-code"
            || self.conversation_fixtures
            || !self.restore_verification_v1
        {
            return None;
        }
        let expected = record.identity.as_deref()?;
        let binding = self.environment_provider_binding(id, &scope.kind).ok()??;
        if !binding.resumable
            || binding.provider_session_id != expected
            || !binding.metadata["claudePermissionPending"].is_null()
        {
            return None;
        }
        let empty = self.claude_switch_binding_is_empty(&scope.cwd, Some(&binding), record);
        if empty && Uuid::parse_str(expected).ok()?.get_version_num() != 4 {
            return None;
        }
        let settings = match mode {
            ConversationMode::Conversation => {
                let card = self.conversation_cards.get(id)?;
                let current = card.gate.current.as_ref()?;
                if current.facts.id != expected
                    || current.cwd != Path::new(&scope.cwd)
                    || current.facts.provider != ProviderId::Claude
                    || empty && card.submitted
                    || current.facts.route.is_none()
                    || current.facts.token_source.is_none()
                {
                    return None;
                }
                let crate::protocol::PermissionFact::Claude(permission) =
                    current.facts.permission?
                else {
                    return None;
                };
                let mut settings = ClaudeTransfer::selections(&card.launch_metadata)?;
                if !(permission == crate::protocol::ClaudeMode::Default
                    && settings["permissionMode"] == "manual")
                {
                    settings["permissionMode"] = permission.as_cli_str().into();
                }
                settings
            }
            ConversationMode::Terminal => {
                if !self.terminal_relaunch_identity_confirmed(id, expected) {
                    return None;
                }
                let hook = self.shells.get(id)?.hook.as_ref()?;
                let observed = hook.last_observation.as_ref()?;
                if hook.profile != LaunchProfile::ClaudeCode
                    || hook.launch_metadata["cwd"] != scope.cwd
                    || observed
                        .cwd
                        .as_deref()
                        .is_some_and(|cwd| Path::new(cwd) != Path::new(&scope.cwd))
                {
                    return None;
                }
                let mut settings = ClaudeTransfer::selections(&hook.launch_metadata)?;
                if let Some(mode) = observed.permission_mode.as_deref() {
                    settings["permissionMode"] = mode.into();
                } else if let Some(mode) = binding.metadata["permissionMode"].as_str() {
                    settings["permissionMode"] = mode.into();
                }
                // SessionStart reports the resolved model even when the
                // configured selection is the project default.
                if observed.event != "SessionStart"
                    && let Some(model) = binding.metadata["model"].as_str()
                {
                    settings["model"] = model.into();
                }
                settings
            }
        };
        Some(ClaudeTransfer {
            id: expected.to_owned(),
            empty,
            settings,
        })
    }

    pub(crate) fn claude_handoff_metadata(&self, id: &str) -> Option<(Value, bool)> {
        let transfer = self.launching_claude.as_ref()?;
        let (session, expected) = self.switch_terminal_authority.as_ref()?;
        (session == id && expected.as_ref() == Some(&transfer.id))
            .then(|| (transfer.settings.clone(), transfer.empty))
    }

    pub(crate) fn check_claude_relaunch(
        &self,
        launch: &matou_native_core::provider_launch::ClaudeLaunch,
    ) -> Result<()> {
        if let Some(transfer) = &self.launching_claude {
            transfer.validate(&conversation::launch::claude_settings(launch))?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "conversation-fake"))]
mod tests {
    use super::super::interrupted_switch_recovery_tests::open_owner_with_card;
    use super::*;
    use ConversationMode::{Conversation, Terminal};

    #[test]
    fn global_change_skips_busy_cards_and_switches_idle_cards() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = open_owner_with_card(root, "first-agent")?;
        owner.conversation_fixtures = true;
        owner.composer_v1 = true;
        Conversation.save_agent_launch_mode(root)?;
        owner.connection.execute(
            "UPDATE sessions SET kind='codex',title='First' WHERE id='first-agent'",
            [],
        )?;
        owner.connection.execute("INSERT INTO sessions
            (id,task_id,execution_context_id,kind,status,title,cwd,created_at,updated_at,last_activity_at)
            SELECT 'other-agent',task_id,execution_context_id,'claude-code','running','Other',cwd,1,1,1
            FROM sessions WHERE id='first-agent'", [])?;
        for id in ["first-agent", "other-agent"] {
            let record = ConversationModeRecord {
                conversation_mode: Conversation,
                ..Default::default()
            };
            record.save(root, id)?;
            let mut fixture = owner.session(id)?.unwrap();
            fixture.kind = "shell".into();
            let card = ConversationCard::local_fixture(
                fixture,
                fake_conversation_history_path(root, id),
                &record,
                Some(
                    conversation::fake::FakeAdapter::scripted(vec![])
                        .initial_id(Uuid::new_v4().to_string()),
                ),
            )?;
            owner.conversation_cards.insert(id.into(), card);
            owner.conversation_modes.insert(id.into());
        }
        let limit = Instant::now() + Duration::from_secs(5);
        while !owner
            .conversation_cards
            .values()
            .all(|c| matches!(c.state, EngineState::Ready { idle: true, .. }))
        {
            for card in owner.conversation_cards.values_mut() {
                card.poll_events(false, 64);
            }
            std::thread::sleep(Duration::from_millis(3));
            ensure!(Instant::now() < limit, "initial state did not settle");
        }
        // Mark other-agent as running; first-agent is idle.
        owner.connection.execute(
            "UPDATE sessions SET work_status='running' WHERE id='other-agent'",
            [],
        )?;
        owner.begin_agent_view_change(root, Terminal, &HashMap::new())?;
        assert!(owner.mode_switches.contains_key("first-agent"));
        assert!(!owner.mode_switches.contains_key("other-agent"));

        // Cancel in-flight test switch and verify an all-busy / 0-idle-participant
        // toggle still updates the global launch default and marks busy cards with
        // manual_override so they remain undisturbed in Conversation mode.
        owner.agent_view_change = None;
        owner.mode_switches.clear();
        owner.switch_approvals.clear();
        owner.connection.execute(
            "UPDATE sessions SET work_status='needs-input' WHERE id='first-agent'",
            [],
        )?;
        owner.begin_agent_view_change(root, Terminal, &HashMap::new())?;
        assert!(owner.mode_switches.is_empty());
        let (committed_mode, err) = owner.finish_agent_view_change(root).unwrap();
        assert_eq!(committed_mode, Terminal);
        assert_eq!(err, None);
        assert_eq!(ConversationMode::agent_launch_mode(root), Terminal);
        for id in ["first-agent", "other-agent"] {
            let rec = ConversationModeRecord::load(root, id)?;
            assert_eq!(rec.conversation_mode, Conversation);
            assert!(rec.manual_override);
        }
        owner.shutdown_conversations(false)
    }

    #[test]
    fn crashed_terminal_reservation_restores_terminal_and_manual_override_on_align() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = open_owner_with_card(root, "card-crash")?;
        owner.conversation_fixtures = false;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        Conversation.save_agent_launch_mode(root)?;
        owner.connection.execute(
            "UPDATE sessions SET kind='claude-code',title='CrashCard' WHERE id='card-crash'",
            [],
        )?;
        let record = ConversationModeRecord {
            conversation_mode: Conversation,
            manual_override: true,
            reserving_terminal: true,
            reserving_manual_override: true,
            ..Default::default()
        };
        record.save(root, "card-crash")?;

        assert_eq!(owner.card_conversation_mode(root, "card-crash"), Terminal);
        owner.align_agent_launch(root, "card-crash")?;
        let recovered = ConversationModeRecord::load(root, "card-crash")?;
        assert_eq!(recovered.conversation_mode, Terminal);
        assert!(recovered.manual_override);
        assert!(!recovered.reserving_terminal);

        // R2 P2-02: Fresh terminal reservation when no global preference file exists
        // must ALSO persist reserving_terminal=true and recover to Terminal after crash.
        let fresh_dir = tempfile::tempdir()?;
        let fresh_root = fresh_dir.path();
        let mut fresh_owner = open_owner_with_card(fresh_root, "fresh-crash")?;
        fresh_owner.conversation_fixtures = false;
        fresh_owner.composer_v1 = true;
        fresh_owner.restore_verification_v1 = true;
        fresh_owner.connection.execute(
            "UPDATE sessions SET kind='claude-code',title='FreshCrash' WHERE id='fresh-crash'",
            [],
        )?;
        // Intentionally use a missing command so conversation_card fails OR inspect disk
        // right after open_promoted_agent_in_conversation + reserving_terminal write:
        // set MATOU_CLAUDE_COMMAND to current_exe so conversation_card spawns & stays starting.
        fresh_owner.provider_environment = Some(
            [(
                std::ffi::OsString::from("MATOU_CLAUDE_COMMAND"),
                std::env::current_exe()?.into_os_string(),
            )]
            .into(),
        );
        fresh_owner.reserve_terminal(fresh_root, "fresh-crash", "default", true)?;
        let on_disk_during_reserve = ConversationModeRecord::load(fresh_root, "fresh-crash")?;
        assert!(
            on_disk_during_reserve.reserving_terminal,
            "fresh reserve_terminal must persist reserving_terminal=true on disk"
        );
        fresh_owner.shutdown_conversations(false)?;

        // Simulate crash/restart by clearing volatile in-memory reservation state
        // while keeping no agent-launch-mode.json on disk.
        fresh_owner.starting_agent_terminals.clear();
        fresh_owner.conversation_cards.clear();
        fresh_owner.conversation_modes.clear();
        fresh_owner.pending_conversation_starts.clear();
        assert!(!fresh_root
            .join(ConversationMode::AGENT_LAUNCH_PREFERENCE)
            .exists());
        fresh_owner.align_agent_launch(fresh_root, "fresh-crash")?;
        let recovered_fresh = ConversationModeRecord::load(fresh_root, "fresh-crash")?;
        assert_eq!(recovered_fresh.conversation_mode, Terminal);
        assert!(!recovered_fresh.reserving_terminal);
        Ok(())
    }

    #[test]
    fn stuck_unconfirmed_switch_card_is_skipped_without_blocking_global_agent_view_save() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = open_owner_with_card(root, "stuck-card")?;
        owner.conversation_fixtures = true;
        owner.composer_v1 = true;
        Conversation.save_agent_launch_mode(root)?;
        owner.connection.execute(
            "UPDATE sessions SET kind='codex',title='Stuck' WHERE id='stuck-card'",
            [],
        )?;
        ConversationModeRecord {
            conversation_mode: Conversation,
            ..Default::default()
        }
        .save(root, "stuck-card")?;
        // Insert a stuck StopUnconfirmed ModeSwitch entry (Counterexample A).
        owner.mode_switches.insert(
            "stuck-card".into(),
            ModeSwitch {
                codex: None,
                antigravity: None,
                claude: None,
                dsh_target: None,
                source: None,
                scope: None,
                target: Terminal,
                record: ConversationModeRecord {
                    conversation_mode: Conversation,
                    ..Default::default()
                },
                phase: SwitchPhase::Unconfirmed,
                stopped_tasks: false,
                deadline: Instant::now(),
                checkpoint: None,
                failure: None,
                terminal_ready: false,
                terminal_session: None,
                rollback_error: None,
                late_terminal_stop: None,
                terminal_cleanup_unprovable: false,
                checkpoint_error: None,
            },
        );
        owner.begin_agent_view_change(root, Terminal, &HashMap::new())?;
        let (committed, err) = owner.finish_agent_view_change(root).unwrap();
        assert_eq!(committed, Terminal);
        assert_eq!(err, None);
        assert_eq!(ConversationMode::agent_launch_mode(root), Terminal);
        let stuck_rec = ConversationModeRecord::load(root, "stuck-card")?;
        assert_eq!(stuck_rec.conversation_mode, Conversation);
        assert!(stuck_rec.manual_override);
        Ok(())
    }

    #[test]
    fn single_card_manual_override_survives_align_launch_and_resets_on_global_clear() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = open_owner_with_card(root, "card-override")?;
        owner.conversation_fixtures = false;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        Conversation.save_agent_launch_mode(root)?;
        owner.connection.execute(
            "UPDATE sessions SET kind='claude-code',title='OverrideCard' WHERE id='card-override'",
            [],
        )?;
        let record = ConversationModeRecord {
            conversation_mode: Terminal,
            manual_override: true,
            ..Default::default()
        };
        record.save(root, "card-override")?;

        owner.align_agent_launch(root, "card-override")?;
        let after_align = ConversationModeRecord::load(root, "card-override")?;
        assert_eq!(after_align.conversation_mode, Terminal);
        assert!(after_align.manual_override);

        ConversationModeRecord::clear_manual_overrides(root)?;
        owner.align_agent_launch(root, "card-override")?;
        let after_global = ConversationModeRecord::load(root, "card-override")?;
        assert_eq!(after_global.conversation_mode, Conversation);
        assert!(!after_global.manual_override);
        Ok(())
    }

    #[test]
    fn empty_card_reconfigure_switches_agent_cwd_and_shell_and_blocks_after_prompt() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let sub_dir = root.join("packages/web");
        std::fs::create_dir_all(&sub_dir)?;

        let mut owner = open_owner_with_card(root, "empty-card")?;
        owner.conversation_fixtures = false;
        owner.composer_v1 = true;
        owner.restore_verification_v1 = true;
        assert!(!owner.tracks_shell_input("empty-card"));
        assert_eq!(ConversationMode::agent_launch_mode(root), Conversation);

        owner.promote_shell_to_agent("empty-card", LaunchProfile::Codex)?;
        owner.open_standby_agent_launchpad(root, "empty-card")?;

        // Standby card must emit AwaitingAgentChoice(true) on Inspect with 0 workers spawned.
        let standby_updates =
            owner.apply_conversation_action(root, "empty-card", ConversationAction::Inspect)?;
        assert!(
            standby_updates
                .iter()
                .any(|u| matches!(u, ConversationUpdate::AwaitingAgentChoice(true))),
            "standby card must report AwaitingAgentChoice(true)"
        );
        assert!(
            !owner.conversation_cards.contains_key("empty-card"),
            "standby card must not spawn any ConversationCard worker before Agent selection"
        );
        let run_count: i64 = owner.connection.query_row(
            "SELECT COUNT(*) FROM session_runs WHERE session_id = 'empty-card'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(run_count, 0, "standby card must create 0 session_runs");

        // Restart alignment must preserve awaiting_agent_choice = true with 0 workers.
        owner.conversation_modes.clear();
        owner.align_agent_launch(root, "empty-card")?;
        assert!(
            ConversationModeRecord::load(root, "empty-card")?.awaiting_agent_choice,
            "restart alignment must preserve standby awaiting_agent_choice"
        );
        assert!(!owner.conversation_cards.contains_key("empty-card"));

        // One-way ignition selects the chosen Agent once and clears awaiting_agent_choice.
        let sub_str = sub_dir.to_string_lossy().into_owned();
        owner.reconfigure_empty_card(
            root,
            "empty-card",
            LaunchProfile::ClaudeCode,
            Some(&sub_str),
            Some("保留的草稿内容"),
        )?;
        let updated = owner.session("empty-card")?.expect("reconfigured session");
        assert_eq!(updated.kind, "claude-code");
        assert_eq!(updated.title, "Claude");
        assert_eq!(updated.cwd, sub_str);
        let saved_record = ConversationModeRecord::load(root, "empty-card")?;
        assert_eq!(saved_record.conversation_mode, Conversation);
        assert!(!saved_record.awaiting_agent_choice);
        assert_eq!(
            saved_record.draft.as_ref().map(|d| d.text.as_str()),
            Some("保留的草稿内容")
        );

        // Once an Agent is ignited, a second in-place Agent reconfigure is rejected (one-way lock).
        assert!(
            owner
                .reconfigure_empty_card(root, "empty-card", LaunchProfile::Dsh, None, None)
                .is_err()
        );
        assert!(
            owner
                .reconfigure_empty_card(root, "empty-card", LaunchProfile::Shell, None, None)
                .is_err()
        );
        Ok(())
    }
}
