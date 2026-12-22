//! One choice for all windows. Only the runtime can see work outside the
//! selected canvas, reserve each writer and commit the preference.
use super::*;
use crate::host::RecoveryState;

pub(super) struct Change {
    target: ConversationMode,
    participants: Vec<(String, String)>,
    rollback: Option<String>,
    refusal: Option<String>,
    preparing: bool,
    opening: Option<Instant>,
}

impl Change {
    fn new(
        target: ConversationMode,
        participants: Vec<(String, String)>,
        rollback: Option<String>,
    ) -> Self {
        Self {
            target,
            preparing: participants.len() > 1,
            opening: None,
            participants,
            rollback,
            refusal: None,
        }
    }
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
            .map(|record| record.conversation_mode)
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
    ) -> Result<Vec<(String, String)>> {
        ensure!(!self.control_is_read_only()?, "当前为只读模式，无法切换。");
        ensure!(
            self.mode_switches.is_empty()
                && self.starting_agent_terminals.is_empty()
                && self.control_switches.is_empty()
                && self.agent_view_change.is_none(),
            "有卡片正在切换，请稍后重试。"
        );
        let ids: BTreeSet<_> = self
            .shells
            .iter()
            .filter(|(_, s)| !s.ended)
            .map(|(id, _)| id)
            .chain(self.conversation_cards.keys())
            .chain(self.pending_conversation_starts.iter())
            .chain(scheduled.keys())
            .collect();
        let mut participants = Vec::new();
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
            // The busy card may be in a background workspace or share its
            // provider name with several tabs. Name the place to return to.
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
            ensure!(
                !matches!(
                    scheduled.get(id),
                    Some(RecoveryState::Failed(_) | RecoveryState::StartFailed(_))
                ),
                "「{name}」未能恢复。请先重试或关闭这张卡片，再重新切换。"
            );
            let card = self.conversation_cards.get(id);
            let state = card.map(|c| c.state);
            ensure!(
                status != "needs-input"
                    && !matches!(state, Some(EngineState::Ready { waiting: true, .. })),
                "「{name}」正在等你审批或回答。请先处理，再重新切换。"
            );
            ensure!(
                status != "running"
                    && !matches!(
                        state,
                        Some(EngineState::Ready {
                            root_running: true,
                            ..
                        })
                    )
                    && !matches!(state, Some(EngineState::Ready {background_tasks, ..}) if background_tasks > 0),
                "「{name}」还有任务在运行。请先完成或停止任务，再重新切换。"
            );
            ensure!(
                self.pending_session_permission(id)?.is_none()
                    && !self.pending_conversation_starts.contains(id)
                    && card.is_none_or(|c| matches!(
                        c.state,
                        EngineState::Ready { idle: true, .. }
                    ) && !c.gate.locked()
                        && !c.composer.permission_locked()
                        && c.pending.is_none()
                        && !c.materials.occupied()
                        && !c.composer.busy(&c.draft)
                        && !c.composing),
                "「{name}」正在连接、处理附件或确认设置。请处理完再重新切换。"
            );
            let record = ConversationModeRecord::load(root, id)?;
            ensure!(card.is_none_or(|c| !c.continuation.blocks_switch() && !c.outbox.active()) && !record.continuations.blocks_switch()
                && !self.asides.contains_key(id),
                "「{name}」有未发送的历史编辑、分支或临时旁聊。请先处理，再重新切换。");
            ensure!(
                !record.switching && record.switch_failure.is_none(),
                "「{name}」上次切换未完成，请先恢复这张卡片。"
            );
            if record.conversation_mode != target {
                ensure!(
                    record.conversation_mode == ConversationMode::Conversation
                        || self.has_shell_worker(id),
                    "「{name}」还在启动，请就绪后重新切换。"
                );
                participants.push((id.clone(), name));
            }
        }
        Ok(participants)
    }

    pub(crate) fn begin_agent_view_change(
        &mut self,
        root: &Path,
        target: ConversationMode,
        scheduled: &HashMap<String, RecoveryState>,
    ) -> Result<()> {
        ensure!(!self.saving_ag_folder(), "正在确认目录，请稍后再切换。");
        self.ag_folder = None;
        let participants = self.agent_view_participants(root, target, scheduled)?;
        let mut change = Change::new(target, participants.clone(), None);
        // A background canvas has no Inspect until the user visits it. For
        // an explicit change, open only cards already scheduled for restore,
        // in the current view. Nobody may commit before they too are checked.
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
        // No worker can advance past its read-only probes in this loop.
        // A refusal from one member cancels all the other probes.
        for (id, name) in &participants {
            let attempt =
                self.switch_action(root, id, ConversationAction::SetMode { mode: target });
            if attempt.is_err() || !self.mode_switches.contains_key(id) {
                for (member, _) in &participants {
                    self.switch_approvals.remove(member);
                    self.mode_switches.remove(member);
                }
                if let Some(reason) = self
                    .agent_view_change
                    .take()
                    .and_then(|change| change.refusal)
                {
                    anyhow::bail!(reason);
                }
                let reason = attempt
                    .err()
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "无法核实当前会话的模型和权限，已保留原界面。".into());
                anyhow::bail!("「{name}」{reason}");
            }
        }
        Ok(())
    }

    // A result is sent only after all cards reach their target or the original
    // mode has been restored. No persisted retry, delayed stop or force action.
    pub(crate) fn finish_agent_view_change(
        &mut self,
        root: &Path,
    ) -> Option<(ConversationMode, Option<String>)> {
        let change = self.agent_view_change.as_ref()?;
        if let Some(since) = change.opening {
            let target = change.target;
            let mut waiting = false;
            for (id, name) in &change.participants {
                let ready = self
                    .conversation_cards
                    .get(id)
                    .context("未能恢复连接")
                    .and_then(|card| card.ready_for_terminal(since));
                match ready {
                    Ok(true) => (),
                    Ok(false) => waiting = true,
                    Err(reason) => {
                        let error = format!("「{name}」{reason}。请先处理，再重新切换。");
                        self.agent_view_change = None;
                        return Some((target, Some(error)));
                    }
                }
            }
            if waiting {
                return None;
            }
            // Recheck all active writers after the startup handshake. A new
            // task must refuse the request now, never resume it after a turn.
            self.agent_view_change = None;
            return self
                .begin_agent_view_change(root, target, &HashMap::new())
                .err()
                .map(|error| (target, Some(error.to_string())));
        }
        if change.preparing {
            if let Some((_, name)) = change
                .participants
                .iter()
                .find(|(id, _)| !self.mode_switches.contains_key(id))
            {
                let message = change
                    .refusal
                    .clone()
                    .unwrap_or_else(|| format!("「{name}」未能确认空闲，已保留原界面。"));
                let change = self.agent_view_change.take()?;
                for (id, _) in change.participants {
                    self.mode_switches.remove(&id);
                    self.switch_approvals.remove(&id);
                }
                let error = match change.rollback {
                    Some(previous) => format!("{previous} 恢复时遇到问题。{message}"),
                    None => message,
                };
                return Some((change.target, Some(error)));
            }
            if change
                .participants
                .iter()
                .all(|(id, _)| matches!(self.mode_switches[id].phase, SwitchPhase::Prepared(..)))
            {
                self.agent_view_change.as_mut()?.preparing = false;
            }
            return None;
        }
        if change.participants.iter().any(|(id, _)| {
            self.mode_switches
                .get(id)
                .is_some_and(|s| !matches!(s.phase, SwitchPhase::Unconfirmed))
        }) {
            return None;
        }
        let change = self.agent_view_change.take()?;
        let target = change.target;
        let mut switched = Vec::new();
        let mut failed = None;
        for (id, name) in change.participants {
            if ConversationModeRecord::load(root, &id).is_ok_and(|r| {
                r.conversation_mode == target && !r.switching && r.switch_error().is_none()
            }) {
                switched.push((id, name));
            } else {
                failed.get_or_insert(name);
            }
        }
        if let Some(error) = change.rollback {
            let message = failed
                .map(|name| format!("{error}「{name}」未恢复，请检查这张卡片。"))
                .unwrap_or(error);
            return Some((target, Some(message)));
        }
        let error = if let Some(name) = failed {
            change.refusal.unwrap_or_else(|| {
                format!("「{name}」未能完成切换。请检查卡片中的任务、输入或连接后重试。")
            })
        } else if target.save_agent_launch_mode(root).is_err() {
            "未能保存 Agent 界面设置，请重试。".into()
        } else {
            ConversationModeRecord::clear_manual_overrides(root);
            return Some((target, None));
        };
        if switched.is_empty() {
            return Some((target, Some(error)));
        }
        let original = if target == ConversationMode::Terminal {
            ConversationMode::Conversation
        } else {
            ConversationMode::Terminal
        };
        self.agent_view_change = Some(Change::new(original, switched.clone(), Some(error)));
        for (id, _) in switched {
            let _ = self.switch_action(root, &id, ConversationAction::SetMode { mode: original });
        }
        None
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
        let original = ConversationModeRecord::load(root, id)?;
        if fresh {
            self.open_promoted_agent_in_conversation(root, id, permission)?;
        } else {
            let mut record = original.clone();
            record.conversation_mode = ConversationMode::Conversation;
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
            ensure!(
                self.has_shell_worker(id)
                    && !self.conversation_cards.contains_key(id)
                    && ConversationModeRecord::load(root, id)?.conversation_mode
                        == ConversationMode::Terminal,
                "无法连接原生终端。"
            );
            self.starting_agent_terminals.remove(id);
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
    fn global_change_refuses_background_tasks_without_queuing_and_waits_for_every_card()
    -> Result<()> {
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
            // Use an idle adapter. The standard demo includes a pending question.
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
        for state in ["running", "needs-input"] {
            owner.connection.execute(
                "UPDATE sessions SET work_status=? WHERE id='other-agent'",
                [state],
            )?;
            assert!(
                owner
                    .begin_agent_view_change(root, Terminal, &HashMap::new())
                    .unwrap_err()
                    .to_string()
                    .contains("Other")
            );
            assert!(owner.agent_view_change.is_none() && owner.mode_switches.is_empty());
        }
        owner
            .connection
            .execute("UPDATE sessions SET work_status='idle'", [])?;
        assert!(owner.finish_agent_view_change(root).is_none());
        assert_eq!(ConversationMode::agent_launch_mode(root), Conversation);
        // A canvas without a first Inspect is still part of this change.
        // Discovering a question during its handshake must not release the
        // visible writer or leave a change queued for when it becomes idle.
        let idle = owner.conversation_cards.remove("other-agent").unwrap();
        owner.conversation_modes.remove("other-agent");
        let mut scheduled = HashMap::from([(
            "other-agent".into(),
            RecoveryState::Failed("offline".into()),
        )]);
        let error = owner
            .begin_agent_view_change(root, Terminal, &scheduled)
            .unwrap_err();
        assert!(error.to_string().contains("Other") && error.to_string().contains("未能恢复"));
        assert!(!owner.agent_view_busy() && owner.mode_switches.is_empty());

        scheduled.insert("other-agent".into(), RecoveryState::Restoring);
        owner.begin_agent_view_change(root, Terminal, &scheduled)?;
        assert!(owner.agent_view_busy() && owner.mode_switches.is_empty());
        // Supply the same local adapter as above, without requiring an
        // external provider fixture or a process-wide environment change.
        if let Some(worker) = owner.conversation_cards.insert("other-agent".into(), idle) {
            worker.worker.shutdown()?;
        }
        let opening = owner.conversation_cards.get_mut("other-agent").unwrap();
        let ready = opening.state;
        opening.state = EngineState::Ready {
            idle: false,
            root_running: false,
            waiting: true,
            background_tasks: 0,
        };
        let (_, Some(refusal)) = owner.finish_agent_view_change(root).unwrap() else {
            anyhow::bail!("a hidden question was ignored");
        };
        assert!(refusal.contains("Other") && refusal.contains("待处理"));
        owner
            .conversation_cards
            .get_mut("other-agent")
            .unwrap()
            .state = ready;
        assert!(owner.finish_agent_view_change(root).is_none());
        assert!(owner.agent_view_change.is_none() && owner.mode_switches.is_empty());
        assert_eq!(ConversationMode::agent_launch_mode(root), Conversation);

        owner.begin_agent_view_change(root, Terminal, &HashMap::new())?;
        // Hold back the second probe for multiple event-loop turns.
        let mut first = owner.mode_switches.remove("first-agent").unwrap();
        let mut no_launch = |_: &mut ShellOwner, _: &str, _: Option<&str>| -> Result<()> {
            anyhow::bail!("the other card has not consented to release")
        };
        while !matches!(first.phase, SwitchPhase::Prepared(..)) {
            assert!(!owner.advance_switch(root, "first-agent", &mut first, &mut no_launch)?);
            std::thread::sleep(Duration::from_millis(2));
            ensure!(Instant::now() < limit);
        }
        first.deadline = Instant::now();
        assert!(!owner.advance_switch(root, "first-agent", &mut first, &mut no_launch)?);
        assert!(!first.record.switching);
        owner.mode_switches.insert("first-agent".into(), first);
        assert!(owner.finish_agent_view_change(root).is_none());
        owner.mode_switches.remove("other-agent");
        assert!(
            owner
                .finish_agent_view_change(root)
                .unwrap()
                .1
                .unwrap()
                .contains("Other")
        );
        assert!(owner.mode_switches.is_empty());
        assert_eq!(ConversationMode::agent_launch_mode(root), Conversation);
        assert_eq!(owner.conversation_cards.len(), 2);
        owner.shutdown_conversations(false)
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

        ConversationModeRecord::clear_manual_overrides(root);
        owner.align_agent_launch(root, "card-override")?;
        let after_global = ConversationModeRecord::load(root, "card-override")?;
        assert_eq!(after_global.conversation_mode, Conversation);
        assert!(!after_global.manual_override);
        Ok(())
    }
}
