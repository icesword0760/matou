// Loaded inside owner so the transaction shares the PTY and conversation authorities.
use crate::conversation::history::ConversationHistory;
use crate::conversation::switching::{
    BackfillStatus, SwitchActivity, SwitchError, SwitchOutcome, SwitchRequest,
};
use crate::transcript_backfill::TerminalBackfill;

#[derive(Debug)]
struct SwitchOwnershipUnconfirmed;

impl std::fmt::Display for SwitchOwnershipUnconfirmed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The failed terminal could not confirm that its process stopped")
    }
}

impl std::error::Error for SwitchOwnershipUnconfirmed {}

#[cfg(feature = "conversation-fake")]
const SWITCH_TIMEOUT: Duration = Duration::from_secs(6);
#[cfg(not(feature = "conversation-fake"))]
const SWITCH_TIMEOUT: Duration = Duration::from_secs(30);

struct SwitchApproval {
    nonce: String,
    request: SwitchRequest,
    activity: SwitchActivity,
}

struct ModeSwitch {
    target: ConversationMode,
    record: ConversationModeRecord,
    phase: SwitchPhase,
    stopped_tasks: bool,
    deadline: Instant,
    checkpoint: Option<TranscriptTail>,
    failure: Option<String>,
    terminal_ready: bool,
    terminal_session: Option<u32>,
    rollback_error: Option<String>,
    late_terminal_stop: Option<mpsc::Receiver<Result<()>>>,
    terminal_cleanup_unprovable: bool,
    checkpoint_error: Option<anyhow::Error>,
}

enum SwitchPhase {
    Check(mpsc::Receiver<SwitchActivity>, Option<SwitchActivity>),
    Arm(
        mpsc::Receiver<SwitchActivity>,
        SwitchActivity,
        conversation::SwitchDrain,
    ),
    DrainConversation(conversation::SwitchDrain),
    StopConversation,
    StopTerminal(mpsc::Receiver<Result<()>>),
    Start,
    ReadyConversation,
    CleanupConversation,
    CleanupTerminal(mpsc::Receiver<Result<()>>),
    ReadyTerminal,
    Unconfirmed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TranscriptTail {
    offset: HistoryOffset,
    digest: [u8; 32],
}

impl TranscriptTail {
    fn empty() -> Self {
        use sha2::{Digest, Sha256};
        Self {
            offset: HistoryOffset::default(),
            digest: Sha256::digest([]).into(),
        }
    }

    fn read(path: &Path) -> Result<Self> {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek, SeekFrom};
        let mut file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self {
                    offset: HistoryOffset::default(),
                    digest: Sha256::digest([]).into(),
                });
            }
            Err(error) => return Err(error.into()),
        };
        file.sync_all()?;
        let offset = ClaudeHistory::new(path).tail_offset()?;
        ensure!(
            file.metadata()?.len() == offset.byte,
            "The transcript ends with an incomplete record"
        );
        let count = offset.byte.min(4096);
        file.seek(SeekFrom::Start(offset.byte - count))?;
        let mut bytes = vec![0; count as usize];
        file.read_exact(&mut bytes)?;
        Ok(Self {
            offset,
            digest: Sha256::digest(bytes).into(),
        })
    }
}

impl ShellOwner {
    pub(crate) fn suppress_terminal_launch(&self, root: &Path, id: &str) -> bool {
        self.mode_switches.contains_key(id)
            || ConversationModeRecord::load(root, id).map_or(true, |record| {
                record.switching
                    || matches!(
                        record.switch_failure,
                        Some(SwitchError::RecoveryFailed { .. })
                    )
                    || record.conversation_mode == ConversationMode::Conversation
            })
    }

    pub(crate) fn recover_interrupted_switches<'a>(
        &mut self,
        root: &Path,
        candidate_ids: impl IntoIterator<Item = &'a str>,
    ) -> Result<Vec<String>> {
        let mut recovered = Vec::new();
        for id in candidate_ids {
            if self.mode_switches.contains_key(id) {
                continue;
            }
            let Ok(mut record) = ConversationModeRecord::load(root, id) else {
                continue;
            };
            if !record.switching {
                continue;
            }
            record.switching = false;
            if record.conversation_mode == ConversationMode::Conversation {
                record.switch_failure = Some(SwitchError::StopUnconfirmed);
            } else {
                record.switch_failure = None;
            }
            record.save(root, id)?;
            recovered.push(id.to_owned());
        }
        Ok(recovered)
    }

    pub(crate) fn suppress_terminal_write(&self, id: &str) -> bool {
        self.mode_switches
            .get(id)
            .is_some_and(|switch| !matches!(switch.phase, SwitchPhase::Check(..)))
            || self.conversation_modes.contains(id)
            || self.switch_blocked.contains(id)
    }

    fn publish_switch(&mut self, id: &str, update: ConversationUpdate) {
        self.pending.push(conversation_update(id, update));
    }

    fn require_confirmation(&mut self, id: &str, mode: ConversationMode, activity: SwitchActivity) {
        let approval = SwitchApproval {
            nonce: Uuid::new_v4().to_string(),
            request: SwitchRequest {
                mode,
                allow_stop: true,
            },
            activity,
        };
        self.publish_switch(
            id,
            ConversationUpdate::SwitchConfirmation {
                nonce: approval.nonce.clone(),
                mode,
                reason: SwitchError::NeedsConfirmation {
                    pending: approval.activity.pending,
                    running: approval.activity.running,
                },
            },
        );
        self.switch_approvals.insert(id.into(), approval);
    }

    #[cfg(unix)]
    fn terminal_has_children(pid: u32) -> Result<bool> {
        // A background job can be in a different process group while still
        // belonging to this PTY's session. Inspect IDs and state only.
        let output = std::process::Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,stat="])
            .output()?;
        ensure!(
            output.status.success(),
            "Could not verify the PTY process session"
        );
        let session = libc::pid_t::try_from(pid)?;
        Ok(String::from_utf8_lossy(&output.stdout).lines().any(|line| {
            let mut columns = line.split_ascii_whitespace();
            let Some(member) = columns
                .next()
                .and_then(|pid| pid.parse::<libc::pid_t>().ok())
            else {
                return false;
            };
            member != session
                && member > 1
                && columns.next().is_some_and(|state| !state.starts_with('Z'))
                && unsafe { libc::getsid(member) } == session
        }))
    }

    #[cfg(not(unix))]
    fn terminal_has_children(_: u32) -> Result<bool> {
        // The PTY worker remains the source of process exit evidence here.
        Ok(false)
    }

    fn terminal_release_is_confirmed(&self, switch: &ModeSwitch) -> bool {
        switch.terminal_session.is_none_or(|pid| {
            Self::terminal_has_children(pid).is_ok_and(|has_children| !has_children)
        })
    }

    fn terminal_activity(&self, id: &str) -> Result<SwitchActivity> {
        let shell = self.shells.get(id);
        let status: String = self.connection.query_row(
            "SELECT work_status FROM sessions WHERE id=?",
            [id],
            |row| row.get(0),
        )?;
        let live = shell.is_some_and(|shell| !shell.ended);
        let submitted = shell.is_some_and(|shell| {
            shell
                .switch_submission_pending
                .load(std::sync::atomic::Ordering::Relaxed)
        });
        let pending = live && status == "needs-input";
        let children =
            if live && !submitted && !matches!(status.as_str(), "running" | "needs-input") {
                Self::terminal_has_children(shell.expect("live terminal").worker.process_id())?
            } else {
                false
            };
        let running =
            live && (submitted || children || matches!(status.as_str(), "running" | "needs-input"));
        Ok(SwitchActivity {
            generation: format!("{:?}", shell.map(|shell| &shell.run_id)),
            pending,
            running,
        })
    }

    fn switch_action(&mut self, root: &Path, id: &str, action: ConversationAction) -> Result<()> {
        if let ConversationAction::CancelSwitch { nonce } = action {
            if self
                .switch_approvals
                .get(id)
                .is_some_and(|approval| approval.nonce == nonce)
            {
                self.switch_approvals.remove(id);
            }
            return Ok(());
        }
        if matches!(action, ConversationAction::RetrySwitchCleanup) {
            return self.retry_switch_cleanup(root, id);
        }
        if self.mode_switches.contains_key(id) {
            return Ok(());
        }
        let (request, approval) = match action {
            ConversationAction::SetMode { mode } => {
                if self
                    .switch_approvals
                    .get(id)
                    .is_some_and(|approval| approval.request.mode == mode)
                {
                    return Ok(());
                }
                (
                    SwitchRequest {
                        mode,
                        allow_stop: false,
                    },
                    None,
                )
            }
            ConversationAction::ConfirmSwitch { nonce } => {
                let Some(approval) = self
                    .switch_approvals
                    .get(id)
                    .filter(|approval| approval.nonce == nonce)
                else {
                    return Ok(());
                };
                (approval.request, Some(approval.activity.clone()))
            }
            _ => unreachable!("only switch actions enter the handoff"),
        };
        self.switch_approvals.remove(id);
        let mode = request.mode;
        let approved = if request.allow_stop { approval } else { None };
        let card = self.session(id)?.context("Conversation card was removed")?;
        ensure!(
            !self.control_is_read_only()? && card.archived_at.is_none(),
            "The card is read-only"
        );
        ensure!(
            Path::new(&card.cwd).is_dir(),
            "The card's working directory is unavailable"
        );
        let unavailable = if card.kind != "shell"
            && conversation::provider::ProviderProfile::for_card_kind(&card.kind).is_err()
        {
            Some("此类卡片尚未接入会话界面")
        } else {
            None
        };
        if let Some(reason) = unavailable {
            self.publish_switch(
                id,
                ConversationUpdate::SwitchFailed(SwitchError::Unavailable(reason.into())),
            );
            return Ok(());
        }
        let mut record = ConversationModeRecord::load(root, id)?;
        #[cfg(feature = "conversation-fake")]
        if self.conversation_fixtures {
            if let Err(error) = record.check_fixture_kind(&card.kind) {
                self.publish_switch(
                    id,
                    ConversationUpdate::SwitchFailed(SwitchError::Unavailable(error.to_string())),
                );
                return Ok(());
            }
            if record.fixture_kind.is_none() {
                record.fixture_kind = Some(card.kind);
            }
        }
        if let Some(error) = record.switch_error() {
            self.publish_switch(id, ConversationUpdate::SwitchFailed(error));
            return Ok(());
        }
        if record.conversation_mode == mode {
            self.publish_switch(id, ConversationUpdate::Mode(mode));
            return Ok(());
        }
        let mut switch = ModeSwitch {
            target: mode,
            record,
            phase: SwitchPhase::Start,
            deadline: Instant::now() + SWITCH_TIMEOUT,
            stopped_tasks: false,
            checkpoint: None,
            failure: None,
            terminal_ready: false,
            terminal_session: self.shells.get(id).map(|shell| shell.worker.process_id()),
            rollback_error: None,
            late_terminal_stop: None,
            terminal_cleanup_unprovable: false,
            checkpoint_error: None,
        };
        if let Some(card) = self.conversation_cards.get(id) {
            if card.history_fault.is_some()
                || card.pending.is_some()
                || card.composing
                || (card.submitted && card.identity.is_none())
            {
                self.publish_switch(
                    id,
                    ConversationUpdate::SwitchFailed(SwitchError::WaitingForIdentity),
                );
                return Ok(());
            }
            switch.phase = SwitchPhase::Check(card.worker.preflight_stop(None, false)?.0, approved);
        } else {
            let activity = self.terminal_activity(id)?;
            if (activity.pending || activity.running) && approved.as_ref() != Some(&activity) {
                self.require_confirmation(id, mode, activity);
                return Ok(());
            }
            self.arm_switch(root, id, &mut switch, activity)?;
            self.publish_switch(id, ConversationUpdate::SwitchStarted);
            if self
                .shells
                .get(id)
                .is_some_and(|shell| shell.ended && shell.worker.is_finished() && !shell.retiring)
            {
                let mut shell = self.shells.remove(id).expect("verified finished terminal");
                if shell.exit_error.is_some() || shell.worker.join_after_shutdown().is_err() {
                    switch.terminal_cleanup_unprovable = true;
                    self.mark_switch_unconfirmed(root, id, &mut switch);
                }
            } else if self.has_shell_worker(id) {
                match self.stop_for_catalog_load(id) {
                    Ok(receiver) => switch.phase = SwitchPhase::StopTerminal(receiver),
                    Err(_) => {
                        switch.terminal_cleanup_unprovable = true;
                        self.mark_switch_unconfirmed(root, id, &mut switch);
                    }
                }
            }
        }
        self.mode_switches.insert(id.into(), switch);
        Ok(())
    }

    fn arm_switch(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        activity: SwitchActivity,
    ) -> Result<()> {
        switch.stopped_tasks = activity.pending || activity.running;
        switch.record.switching = true;
        if let Some(card) = self.conversation_cards.get(id) {
            switch.record.draft = Some(card.draft.clone());
            if card.identity.is_some() {
                switch.record.identity.clone_from(&card.identity);
            }
        }
        if let Err(error) = switch.record.save(root, id) {
            switch.record.switching = false;
            eprintln!(
                "[switch] card={id} arm failed: kind={}",
                conversation_failure_kind(&error),
            );
            return Err(error);
        }
        Ok(())
    }

    fn persist_old_tail(&mut self, root: &Path, id: &str, switch: &mut ModeSwitch) -> Result<()> {
        if switch.checkpoint.is_none() {
            switch.checkpoint = Some(self.capture_switch_tail(root, id)?);
        }
        if let Some(card) = self.conversation_cards.remove(id) {
            card.worker.shutdown()?;
            self.finish_conversation_run(id, &card)?;
            if !card.deliveries.is_empty() {
                self.parked_conversation_deliveries
                    .insert(id.into(), card.deliveries);
            }
            switch.record.draft = Some(card.draft);
            if card.identity.is_some() {
                switch.record.identity = card.identity;
            }
        }
        Ok(())
    }

    fn capture_switch_tail(&self, root: &Path, id: &str) -> Result<TranscriptTail> {
        if !self.conversation_fixtures {
            return Ok(TranscriptTail::empty());
        }
        if let Some(card) = self.conversation_cards.get(id) {
            ensure!(
                card.history_fault.is_none(),
                "Could not save the completed conversation"
            );
        }
        TranscriptTail::read(&fake_conversation_history_path(root, id))
    }

    fn claude_switch_transcript(&self, cwd: &str, identity: &str) -> Option<PathBuf> {
        let cwd = Path::new(cwd);
        let projects = claude_projects_for(cwd, &self.launch_environment())?;
        provider_catalog::resume_transcript(&projects, cwd, identity)
    }

    fn claude_switch_binding_is_empty(
        &self,
        cwd: &str,
        binding: Option<&ProviderBinding>,
        record: &ConversationModeRecord,
    ) -> bool {
        // Claude can reserve an ID and report Ready before it saves a transcript.
        let Some(identity) = binding
            .map(|binding| binding.provider_session_id.as_str())
            .or(record.identity.as_deref())
        else {
            return true;
        };
        if binding.is_some_and(|binding| {
            binding.metadata["observedUserPrompt"] == true
                || binding.metadata["loadedFromCatalog"] == true
        }) {
            return false;
        }
        let Some(path) = self.claude_switch_transcript(cwd, identity) else {
            return !record.backfill.as_ref().is_some_and(|window| {
                window.provider_session_id == identity
                    && [window.start, window.end]
                        .into_iter()
                        .flatten()
                        .any(|offset| offset.byte > 0)
            });
        };
        let history = ClaudeHistory::new(path);
        let Ok(tail) = history.tail_offset() else {
            return false;
        };
        let page = history.read_range(HistoryOffset::default(), tail, 1);
        page.items.is_empty() && page.gaps.is_empty() && page.next_offset >= tail
    }

    fn prepare_switch_backfill(
        &self,
        root: &Path,
        id: &str,
        stored: &StoredSession,
        switch: &mut ModeSwitch,
    ) -> Option<TerminalBackfill> {
        let identity = switch.record.identity.as_deref()?;
        if self.conversation_fixtures {
            let window = switch.record.backfill.as_mut()?;
            window.end = switch.checkpoint.as_ref().map(|tail| tail.offset);
            return if window.provider_session_id == identity {
                Some(switch_backfill(window, &fake_conversation_history_path(root, id)))
            } else {
                None
            };
        }
        if stored.kind != "claude-code"
            || switch.record.conversation_mode == ConversationMode::Terminal
        {
            return None;
        }
        let window = switch
            .record
            .backfill
            .get_or_insert_with(|| ConversationHistoryWindow {
                id: Uuid::new_v4().to_string(),
                provider_session_id: identity.to_owned(),
                start: Some(HistoryOffset::default()),
                end: None,
                applied: false,
            });
        if window.provider_session_id != identity {
            return Some(TerminalBackfill::without_output(Some(
                HistoryGapKind::InvalidCursor,
            )));
        }
        let Some(path) = self.claude_switch_transcript(&stored.cwd, identity) else {
            return Some(TerminalBackfill::without_output(Some(
                HistoryGapKind::MissingTranscript,
            )));
        };
        window.end = ClaudeHistory::new(&path).tail_offset().ok();
        Some(switch_backfill(window, &path))
    }

    fn mark_switch_unconfirmed(&mut self, root: &Path, id: &str, switch: &mut ModeSwitch) {
        switch.phase = SwitchPhase::Unconfirmed;
        switch.record.switching = true;
        eprintln!("[switch] card={id} stop or cleanup was not confirmed");
        // The initial intention was saved before asking an engine to stop.
        let _ = switch.record.save(root, id);
        self.publish_switch(
            id,
            ConversationUpdate::SwitchFailed(SwitchError::StopUnconfirmed),
        );
    }

    fn retry_switch_cleanup(&mut self, root: &Path, id: &str) -> Result<()> {
        let Some(mut switch) = self.mode_switches.remove(id) else {
            let mut record = ConversationModeRecord::load(root, id)?;
            if matches!(
                record.switch_failure,
                Some(SwitchError::RecoveryFailed { .. })
            ) {
                // A failed terminal launch left the card in conversation mode.
                // Clear the durable failure before creating a fresh handoff so
                // the retry can reuse the same card and provider binding.
                record.switch_failure = None;
                record.switching = false;
                record.save(root, id)?;
                self.switch_blocked.remove(id);
                self.switch_action(
                    root,
                    id,
                    ConversationAction::SetMode {
                        mode: ConversationMode::Terminal,
                    },
                )?;
            } else if matches!(record.switch_failure, Some(SwitchError::StopUnconfirmed)) {
                // Startup recovery cleared an interrupted switch without a live
                // in-memory ModeSwitch. No previous worker remains, so retrying
                // cleanup clears the failure marker and restores the active mode.
                record.switch_failure = None;
                record.switching = false;
                record.save(root, id)?;
                self.switch_blocked.remove(id);
                match record.conversation_mode {
                    ConversationMode::Terminal => {
                        self.publish_switch(
                            id,
                            ConversationUpdate::Mode(ConversationMode::Terminal),
                        );
                        self.publish_switch(
                            id,
                            ConversationUpdate::SwitchFinished(SwitchOutcome {
                                mode: ConversationMode::Terminal,
                                stopped_tasks: false,
                                backfill: BackfillStatus::NotNeeded,
                            }),
                        );
                    }
                    ConversationMode::Conversation => {
                        self.conversation_modes.insert(id.to_owned());
                        let card = self.conversation_card(root, id)?;
                        let draft = card.draft.clone();
                        let state = card.state;
                        self.publish_switch(id, ConversationUpdate::SwitchStarted);
                        self.publish_switch(
                            id,
                            ConversationUpdate::Mode(ConversationMode::Conversation),
                        );
                        self.publish_switch(id, ConversationUpdate::Draft(draft));
                        self.publish_switch(id, ConversationUpdate::State(state));
                        self.publish_switch(
                            id,
                            ConversationUpdate::SwitchFinished(SwitchOutcome {
                                mode: ConversationMode::Conversation,
                                stopped_tasks: false,
                                backfill: BackfillStatus::NotNeeded,
                            }),
                        );
                    }
                }
            } else if record.switching {
                self.publish_switch(
                    id,
                    ConversationUpdate::SwitchFailed(SwitchError::StopUnconfirmed),
                );
            }
            return Ok(());
        };
        if matches!(switch.phase, SwitchPhase::Unconfirmed) {
            let cleanup = if let Some(receiver) = switch.late_terminal_stop.take() {
                Some(SwitchPhase::CleanupTerminal(receiver))
            } else if let Some(card) = self.conversation_cards.get_mut(id) {
                card.worker
                    .send_command(ConversationWorkerCommand::Stop)
                    .map(|()| {
                        if card.state != EngineState::Stopped {
                            card.state = EngineState::Stopping;
                        }
                        SwitchPhase::CleanupConversation
                    })
                    .ok()
            } else if self.has_shell_worker(id) {
                self.stop_for_catalog_load(id)
                    .map(SwitchPhase::CleanupTerminal)
                    .ok()
            } else if !switch.terminal_cleanup_unprovable {
                Some(SwitchPhase::Start)
            } else {
                None
            };
            if let Some(phase) = cleanup {
                switch
                    .failure
                    .get_or_insert_with(|| "The original stop was not confirmed".into());
                switch.phase = phase;
                switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                self.publish_switch(id, ConversationUpdate::SwitchStarted);
            } else {
                self.publish_switch(
                    id,
                    ConversationUpdate::SwitchFailed(SwitchError::StopUnconfirmed),
                );
            }
        }
        self.mode_switches.insert(id.into(), switch);
        Ok(())
    }

    pub(crate) fn advance_conversation_switches(
        &mut self,
        root: &Path,
        mut launch_terminal: impl FnMut(&mut Self, &str, Option<&str>) -> Result<()>,
    ) -> Vec<String> {
        let mut launched = Vec::new();
        let ids: Vec<_> = self.mode_switches.keys().cloned().collect();
        for id in ids {
            let Some(mut switch) = self.mode_switches.remove(&id) else {
                continue;
            };
            let result = self.advance_switch(root, &id, &mut switch, &mut launch_terminal);
            match result {
                Ok(true) => {
                    if switch.terminal_ready {
                        launched.push(id);
                    }
                }
                Ok(false) => {
                    self.mode_switches.insert(id, switch);
                }
                Err(error) => {
                    eprintln!(
                        "[switch] card={id} advance failed: target={:?} kind={}",
                        switch.launch_mode(),
                        conversation_failure_kind(&error),
                    );
                    if switch.record.switching {
                        self.mark_switch_unconfirmed(root, &id, &mut switch);
                        self.mode_switches.insert(id, switch);
                    } else {
                        self.publish_switch(
                            &id,
                            ConversationUpdate::SwitchFailed(SwitchError::Unavailable(format!(
                                "{error:#}"
                            ))),
                        );
                    }
                }
            }
        }
        launched
    }

    fn advance_switch(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        launch_terminal: &mut impl FnMut(&mut Self, &str, Option<&str>) -> Result<()>,
    ) -> Result<bool> {
        let expired = Instant::now() >= switch.deadline;
        match &switch.phase {
            SwitchPhase::Check(reply, approved) => match reply.try_recv() {
                Ok(activity)
                    if (activity.pending || activity.running)
                        && approved.as_ref() != Some(&activity) =>
                {
                    self.require_confirmation(id, switch.target, activity);
                    return Ok(true);
                }
                Ok(activity) => {
                    let card = self
                        .conversation_cards
                        .get(id)
                        .context("Conversation worker disappeared")?;
                    if card.pending.is_some()
                        || card.composing
                        || (card.submitted && card.identity.is_none())
                    {
                        self.publish_switch(
                            id,
                            ConversationUpdate::SwitchFailed(SwitchError::WaitingForIdentity),
                        );
                        return Ok(true);
                    }
                    self.arm_switch(root, id, switch, activity.clone())?;
                    let (reply, drain) = self.conversation_cards[id]
                        .worker
                        .preflight_stop(Some(activity.clone()), true)?;
                    switch.phase = SwitchPhase::Arm(
                        reply,
                        activity,
                        drain.expect("armed stops have a drain barrier"),
                    );
                }
                Err(mpsc::TryRecvError::Empty) if !expired => {}
                Err(error) => return Err(error.into()),
            },
            SwitchPhase::Arm(reply, approved, _) => match reply.try_recv() {
                Ok(activity) if (activity.pending || activity.running) && *approved != activity => {
                    switch.record.switching = false;
                    if let Err(error) = switch.record.save(root, id) {
                        switch.record.switching = true;
                        return Err(error);
                    }
                    self.require_confirmation(id, switch.target, activity);
                    return Ok(true);
                }
                Ok(_) => {
                    let SwitchPhase::Arm(_, _, drain) =
                        std::mem::replace(&mut switch.phase, SwitchPhase::StopConversation)
                    else {
                        unreachable!()
                    };
                    switch.phase = SwitchPhase::DrainConversation(drain);
                    self.publish_switch(id, ConversationUpdate::SwitchStarted);
                }
                Err(mpsc::TryRecvError::Empty) if !expired => {}
                Err(error) => return Err(error.into()),
            },
            SwitchPhase::DrainConversation(drain) => match drain.drained.try_recv() {
                Ok(result) => {
                    let updates = self
                        .conversation_cards
                        .get_mut(id)
                        .map(|card| card.poll_events(false, usize::MAX));
                    if let Some(updates) = updates {
                        self.record_conversation_updates(id, &updates);
                        self.pending.extend(
                            updates
                                .into_iter()
                                .map(|update| conversation_update(id, update)),
                        );
                    }
                    match result
                        .map_err(anyhow::Error::from)
                        .and_then(|()| self.capture_switch_tail(root, id))
                    {
                        Ok(tail) => switch.checkpoint = Some(tail),
                        Err(error) => switch.checkpoint_error = Some(error),
                    }
                    let _ = drain.close.send(());
                    switch.phase = SwitchPhase::StopConversation;
                }
                Err(mpsc::TryRecvError::Empty) if !expired => {}
                _ => self.mark_switch_unconfirmed(root, id, switch),
            },
            SwitchPhase::StopConversation | SwitchPhase::CleanupConversation => {
                let card = self
                    .conversation_cards
                    .get(id)
                    .context("Conversation worker disappeared")?;
                match card.state {
                    EngineState::Stopped => {
                        if matches!(switch.phase, SwitchPhase::CleanupConversation) {
                            let card = self.conversation_cards.remove(id).unwrap();
                            card.worker.shutdown()?;
                            self.finish_conversation_run(id, &card)?;
                            if !card.deliveries.is_empty() {
                                self.parked_conversation_deliveries
                                    .insert(id.into(), card.deliveries);
                            }
                            self.after_failed_start(root, id, switch)?;
                        } else if let Err(error) = switch
                            .checkpoint_error
                            .take()
                            .map_or_else(|| self.persist_old_tail(root, id, switch), Err)
                        {
                            self.handle_bad_tail(root, id, switch, error)?;
                        } else {
                            switch.phase = SwitchPhase::Start;
                        }
                    }
                    EngineState::StopUnconfirmed => self.mark_switch_unconfirmed(root, id, switch),
                    _ if expired => self.mark_switch_unconfirmed(root, id, switch),
                    _ => {}
                }
            }
            SwitchPhase::StopTerminal(reply) | SwitchPhase::CleanupTerminal(reply) => {
                match reply.try_recv() {
                    Ok(Ok(())) => {
                        if matches!(switch.phase, SwitchPhase::CleanupTerminal(_)) {
                            self.after_failed_start(root, id, switch)?;
                        } else if let Err(error) = self.persist_old_tail(root, id, switch) {
                            self.handle_bad_tail(root, id, switch, error)?;
                        } else {
                            switch.phase = SwitchPhase::Start;
                        }
                    }
                    Err(mpsc::TryRecvError::Empty) if !expired => {}
                    Err(mpsc::TryRecvError::Empty) => {
                        let phase = std::mem::replace(&mut switch.phase, SwitchPhase::Unconfirmed);
                        if let SwitchPhase::StopTerminal(receiver)
                        | SwitchPhase::CleanupTerminal(receiver) = phase
                        {
                            switch.late_terminal_stop = Some(receiver);
                        }
                        self.mark_switch_unconfirmed(root, id, switch);
                    }
                    _ => {
                        switch.terminal_cleanup_unprovable = true;
                        self.mark_switch_unconfirmed(root, id, switch);
                    }
                }
            }
            SwitchPhase::Start => {
                if !self.terminal_release_is_confirmed(switch) {
                    self.mark_switch_unconfirmed(root, id, switch);
                    return Ok(false);
                }
                let mode = switch.launch_mode();
                if switch.checkpoint.is_none() {
                    self.persist_old_tail(root, id, switch)?;
                }
                match mode {
                    ConversationMode::Conversation => {
                        match self.start_switch_conversation(root, id, &mut switch.record) {
                            Ok(()) => {
                                switch.phase = SwitchPhase::ReadyConversation;
                                switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                            }
                            Err(error) => {
                                return self.start_failed(
                                    root,
                                    id,
                                    switch,
                                    "conversation_launch",
                                    error.to_string(),
                                );
                            }
                        }
                    }
                    ConversationMode::Terminal => {
                        if let Err(error) = self.verify_switch_tail(root, id, switch) {
                            return self.start_failed(
                                root,
                                id,
                                switch,
                                "transcript_tail",
                                format!("{error:#}"),
                            );
                        }
                        let stored = self.session(id)?.context("Conversation card was removed")?;
                        let binding = self
                            .environment_provider_binding(id, &stored.kind)?
                            .filter(|binding| !binding.provider_session_id.trim().is_empty());
                        switch.record.identity = if self.conversation_fixtures {
                            binding
                                .filter(|binding| binding.resumable)
                                .map(|binding| binding.provider_session_id)
                                .or(switch.record.identity.take())
                        } else if stored.kind == "claude-code" {
                            if self.claude_switch_binding_is_empty(
                                &stored.cwd,
                                binding.as_ref(),
                                &switch.record,
                            ) {
                                None
                            } else {
                                binding
                                    .map(|binding| binding.provider_session_id)
                                    .or(switch.record.identity.take())
                            }
                        } else {
                            binding.map(|binding| binding.provider_session_id)
                        };
                        self.switch_terminal_backfill =
                            self.prepare_switch_backfill(root, id, &stored, switch);
                        self.switch_terminal_authority =
                            Some((id.into(), switch.record.identity.clone()));
                        let result = launch_terminal(self, id, switch.record.identity.as_deref());
                        self.switch_terminal_authority = None;
                        self.switch_terminal_backfill = None;
                        if let Err(error) = result {
                            if error.is::<SwitchOwnershipUnconfirmed>() {
                                switch.terminal_cleanup_unprovable = true;
                                self.mark_switch_unconfirmed(root, id, switch);
                                return Ok(false);
                            }
                            return self.start_failed(
                                root,
                                id,
                                switch,
                                "terminal_launch",
                                format!("{error:#}"),
                            );
                        }
                        switch.phase = SwitchPhase::ReadyTerminal;
                        switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                        return Ok(false);
                    }
                }
            }
            SwitchPhase::ReadyTerminal => {
                let expected = switch.record.identity.as_deref();
                let ready = match expected {
                    Some(expected) => self.terminal_relaunch_identity_confirmed(id, expected),
                    None => self.environment_worker_active(id),
                };
                if !ready {
                    if expired || expected.is_none() {
                        let shell = self.shells.get(id);
                        let secrets = shell
                            .and_then(|shell| shell.hook.as_ref())
                            .map_or(&[][..], |hook| hook.secrets.as_slice());
                        let safe_expected = expected.map(|identity| {
                            safe_hook_text(identity, secrets)
                                .filter(|identity| dsh_catalog::is_session_id(identity))
                                .unwrap_or("[redacted]")
                        });
                        let reason = if expected.is_some() {
                            "The provider did not confirm the saved session identity"
                        } else {
                            "The new terminal stopped before the handoff completed"
                        };
                        eprintln!(
                            "[switch] card={id} {reason}: expected_identity={safe_expected:?} shell_worker_present={} shell_worker_active={}",
                            shell.is_some(),
                            self.environment_worker_active(id),
                        );
                        let reason = reason.to_owned();
                        if self.shells.get(id).is_some_and(|shell| {
                            shell.ended && shell.worker.is_finished() && !shell.retiring
                        }) {
                            let mut shell =
                                self.shells.remove(id).expect("verified finished terminal");
                            let _ = shell.worker.join_after_shutdown();
                        } else if self.has_shell_worker(id) {
                            let pid = self.shells.get(id).map(|shell| shell.worker.process_id());
                            if let Ok(receiver) = self.stop_for_catalog_load(id) {
                                switch.terminal_ready = false;
                                switch.terminal_session = pid;
                                switch.note_failed_start(reason);
                                switch.phase = SwitchPhase::CleanupTerminal(receiver);
                                switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                                return Ok(false);
                            }
                        }
                        return self.start_failed(root, id, switch, "terminal_identity", reason);
                    }
                    return Ok(false);
                }
                switch.terminal_ready = true;
                let backfill = self.shells[id].worker.conversation_backfill_status;
                if let Err(error) = self
                    .verify_switch_tail(root, id, switch)
                    .and_then(|()| self.commit_switch(root, id, switch, backfill))
                {
                    switch.terminal_ready = false;
                    switch.terminal_session =
                        self.shells.get(id).map(|shell| shell.worker.process_id());
                    switch.note_failed_start(format!("{error:#}"));
                    switch.phase = SwitchPhase::CleanupTerminal(self.stop_for_catalog_load(id)?);
                    switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                    return Ok(false);
                }
                return Ok(true);
            }
            SwitchPhase::ReadyConversation => {
                let card = self
                    .conversation_cards
                    .get(id)
                    .context("Conversation worker disappeared")?;
                let reported_error = card.start_error.is_some();
                let ready = matches!(card.state, EngineState::Ready { .. });
                let failure = if let Some(error) = &card.start_error {
                    Some(error.clone())
                } else if ready {
                    let valid = card.ready_identity_matches(id, switch.record.identity.as_deref());
                    let result = if valid {
                        self.verify_switch_tail(root, id, switch)
                    } else {
                        Err(anyhow::anyhow!("The target opened a different session"))
                    };
                    match result.and_then(|()| {
                        self.commit_switch(root, id, switch, BackfillStatus::NotNeeded)
                    }) {
                        Ok(()) => return Ok(true),
                        Err(error) => Some(format!("{error:#}")),
                    }
                } else if expired {
                    Some("The target did not become ready".into())
                } else {
                    None
                };
                if let Some(error) = failure {
                    eprintln!(
                        "[switch] card={id} start failed: target=Conversation reported_error={reported_error} ready={ready} timed_out={expired}",
                    );
                    switch.note_failed_start(error);
                    self.conversation_cards[id]
                        .worker
                        .send_command(ConversationWorkerCommand::Stop)?;
                    switch.phase = SwitchPhase::CleanupConversation;
                    switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                }
            }
            SwitchPhase::Unconfirmed => {}
        }
        Ok(!switch.record.switching && !matches!(switch.phase, SwitchPhase::Check(..)))
    }

    fn terminal_relaunch_identity_confirmed(&self, id: &str, expected: &str) -> bool {
        let Some(shell) = self
            .shells
            .get(id)
            .filter(|shell| !shell.ended && !shell.retiring && !shell.worker.is_finished())
        else {
            return false;
        };
        let Some(hook) = shell.hook.as_ref() else {
            #[cfg(feature = "conversation-fake")]
            if let Some(observed) = self.test_shell_identity.as_deref() {
                return observed == expected;
            }
            if self.conversation_fixtures && shell.is_shell {
                return true;
            }
            return false;
        };
        match hook.profile {
            LaunchProfile::ClaudeCode => {
                hook.last_observation
                    .as_ref()
                    .and_then(|observation| observation.identity.as_deref())
                    == Some(expected)
            }
            LaunchProfile::Codex => {
                hook.last_observation
                    .as_ref()
                    .and_then(|observation| observation.identity.as_deref())
                    == Some(expected)
                    && hook.codex_resume.is_none()
            }
            LaunchProfile::Antigravity => {
                hook.antigravity
                    .as_ref()
                    .and_then(|run| run.run.conversation_id())
                    == Some(expected)
            }
            LaunchProfile::Dsh => matches!(
                hook.dsh.as_ref().map(|observation| observation),
                Some(crate::owner::DshObservation::Resume(resume, _))
                    if matches!(
                        resume.state(),
                        crate::dsh_resume::ResumeState::Ready { session_id, .. }
                            if session_id == expected
                    )
            ),
            LaunchProfile::Shell => false,
        }
    }

    fn verify_switch_tail(&self, root: &Path, id: &str, switch: &ModeSwitch) -> Result<()> {
        if !self.conversation_fixtures {
            return Ok(());
        }
        let readback = TranscriptTail::read(&fake_conversation_history_path(root, id))?;
        ensure!(
            switch.checkpoint.as_ref() == Some(&readback),
            "The target could not read back the saved transcript tail"
        );
        Ok(())
    }

    fn handle_bad_tail(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        error: anyhow::Error,
    ) -> Result<()> {
        // An incomplete or changed tail is insufficient evidence to start either writer.
        let reason = format!("{error:#}");
        eprintln!(
            "[switch] card={id} transcript tail verification failed: kind={}",
            conversation_failure_kind(&error),
        );
        if let Some(card) = self.conversation_cards.remove(id) {
            card.worker.shutdown()?;
            self.finish_conversation_run(id, &card)?;
            if !card.deliveries.is_empty() {
                self.parked_conversation_deliveries
                    .insert(id.into(), card.deliveries);
            }
        }
        self.record_recovery_failure(root, id, switch, reason.clone(), reason)
    }

    fn start_failed(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        stage: &str,
        error: String,
    ) -> Result<bool> {
        eprintln!(
            "[switch] card={id} start failed: target={:?} stage={stage}",
            switch.launch_mode(),
        );
        switch.note_failed_start(error);
        self.after_failed_start(root, id, switch)?;
        Ok(!switch.record.switching)
    }

    fn after_failed_start(&mut self, root: &Path, id: &str, switch: &mut ModeSwitch) -> Result<()> {
        if let Some(old_engine) = switch.rollback_error.take() {
            let new_engine = switch.failure.clone().unwrap_or_default();
            self.record_recovery_failure(root, id, switch, old_engine, new_engine)?;
        } else {
            switch.phase = SwitchPhase::Start;
        }
        Ok(())
    }

    fn record_recovery_failure(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        old_engine: String,
        new_engine: String,
    ) -> Result<()> {
        let error = SwitchError::RecoveryFailed {
            old_engine,
            new_engine,
        };
        switch.record.switching = false;
        switch.record.switch_failure = Some(error.clone());
        if let Err(error) = switch.record.save(root, id) {
            switch.record.switching = true;
            eprintln!(
                "[switch] card={id} recovery failure could not be saved: kind={}",
                conversation_failure_kind(&error),
            );
            return Err(error);
        }
        self.switch_blocked.insert(id.into());
        self.publish_switch(id, ConversationUpdate::SwitchFailed(error));
        Ok(())
    }

    fn commit_switch(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        backfill: BackfillStatus,
    ) -> Result<()> {
        let mode = switch.launch_mode();
        let previous = switch.record.conversation_mode;
        let previous_backfill = switch.record.backfill.clone();
        if switch.failure.is_none() && mode == ConversationMode::Conversation {
            if let Some(identity) = self.conversation_cards[id].identity.as_ref() {
                switch.record.identity = Some(identity.clone());
                let start = if self.conversation_fixtures {
                    switch.checkpoint.as_ref().map(|tail| tail.offset)
                } else if self.conversation_cards[id].spec.provider == ProviderId::Claude {
                    let cwd = self.conversation_cards[id].spec.cwd.to_string_lossy();
                    match self.claude_switch_transcript(&cwd, identity) {
                        Some(path) => ClaudeHistory::new(path).tail_offset().ok(),
                        None => Some(HistoryOffset::default()),
                    }
                } else {
                    None
                };
                switch.record.backfill = (self.conversation_fixtures
                    || self.conversation_cards[id].spec.provider == ProviderId::Claude)
                    .then(|| ConversationHistoryWindow {
                        id: Uuid::new_v4().to_string(),
                        provider_session_id: identity.clone(),
                        start,
                        end: None,
                        applied: false,
                    });
            }
        } else if mode == ConversationMode::Conversation && switch.record.identity.is_none() {
            if let Some(identity) = self.conversation_cards[id].identity.as_ref() {
                switch.record.identity = Some(identity.clone());
            }
        } else if previous == ConversationMode::Conversation && mode == ConversationMode::Terminal {
            if backfill == BackfillStatus::NotNeeded {
                switch.record.backfill = None;
            } else if let Some(window) = switch.record.backfill.as_mut() {
                window.applied = backfill == BackfillStatus::Applied;
            }
        }
        switch.record.conversation_mode = mode;
        switch.record.switching = false;
        if let Err(error) = switch.record.save(root, id) {
            switch.record.conversation_mode = previous;
            switch.record.backfill = previous_backfill;
            switch.record.switching = true;
            eprintln!(
                "[switch] card={id} commit failed: target={mode:?} kind={}",
                conversation_failure_kind(&error),
            );
            return Err(error);
        }
        if mode == ConversationMode::Conversation {
            self.conversation_modes.insert(id.into());
        } else {
            self.conversation_modes.remove(id);
        }
        self.switch_blocked.remove(id);
        self.publish_switch(id, ConversationUpdate::Mode(mode));
        if mode == ConversationMode::Conversation {
            let card = self.conversation_cards.get_mut(id).unwrap();
            let draft = card.draft.clone();
            let state = card.state;
            let mut buffered = std::mem::take(&mut card.start_updates);
            buffered.retain(|update| !matches!(update, ConversationUpdate::Draft(snapshot) if snapshot.is_older_than(&draft)));
            #[cfg(feature = "conversation-fake")]
            for update in &buffered {
                if let ConversationUpdate::Envelope(envelope) = update
                    && let Some(history_path) = card.history_path.as_deref()
                    && let Err(error) = record_demo_history(history_path, envelope, None)
                {
                    card.history_fault = Some(format!("{error:#}"));
                }
            }
            self.publish_switch(id, ConversationUpdate::Draft(draft));
            self.pending.extend(
                buffered
                    .into_iter()
                    .map(|update| conversation_update(id, update)),
            );
            self.publish_switch(id, ConversationUpdate::State(state));
        }
        if let Some(new_engine) = switch.failure.take() {
            let message = format!(
                "切回终端失败，已回到会话界面：{new_engine}。可以继续对话，或再次尝试切换。"
            );
            self.publish_switch(
                id,
                ConversationUpdate::SwitchFailed(SwitchError::RolledBack { new_engine, stopped_tasks: switch.stopped_tasks }),
            );
            // RolledBack is a transport-level result. Publish a user-facing
            // error as well so a provider cannot silently return to the card.
            self.publish_switch(
                id,
                ConversationUpdate::Error {
                    code: "CONVERSATION_SWITCH_ROLLED_BACK".into(),
                    message,
                },
            );
        } else {
            self.publish_switch(
                id,
                ConversationUpdate::SwitchFinished(SwitchOutcome {
                    mode,
                    stopped_tasks: switch.stopped_tasks,
                    backfill,
                }),
            );
        }
        Ok(())
    }

    fn start_switch_conversation(
        &mut self,
        root: &Path,
        id: &str,
        record: &mut ConversationModeRecord,
    ) -> Result<()> {
        if !self.conversation_fixtures {
            let parked = self
                .parked_conversation_deliveries
                .remove(id)
                .unwrap_or_default();
            let card = self
                .conversation_card_with_record(root, id, Some(record))
                .inspect_err(|error| {
                    eprintln!(
                        "[switch] card={id} conversation card build failed: kind={}",
                        conversation_failure_kind(error),
                    );
                })?;
            card.deliveries = parked;
            return Ok(());
        }
        #[cfg(feature = "conversation-fake")]
        {
            let stored = self.session(id)?.context("Conversation card was removed")?;
            ensure!(stored.archived_at.is_none(), "Conversation card was closed");
            ensure!(
                !self.has_shell_worker(id),
                "The terminal still owns the card"
            );
            let path = fake_conversation_history_path(root, id);
            let adapter = self.switch_test_adapter.take();
            let mut card = ConversationCard::local_fixture(stored, path, record, adapter)?;
            card.deliveries = self
                .parked_conversation_deliveries
                .remove(id)
                .unwrap_or_default();
            self.conversation_cards.insert(id.into(), card);
            Ok(())
        }
        #[cfg(not(feature = "conversation-fake"))]
        {
            let _ = (root, id, record);
            anyhow::bail!("Conversation mode is unavailable")
        }
    }
}

impl ModeSwitch {
    fn launch_mode(&self) -> ConversationMode {
        if self.failure.is_some() {
            self.record.conversation_mode
        } else {
            self.target
        }
    }

    fn note_failed_start(&mut self, reason: String) {
        if self.failure.is_some() {
            self.rollback_error = Some(reason);
        } else {
            self.failure = Some(reason);
        }
    }
}

fn switch_backfill(window: &ConversationHistoryWindow, path: &Path) -> TerminalBackfill {
    if let (Some(start), Some(end)) = (window.start, window.end) {
        if start == end {
            // An empty window also prevents cold-start scrollback recovery
            // from copying the entire transcript again during this handoff.
            return TerminalBackfill::without_output(None);
        }
        return TerminalBackfill::conversation(
            &ClaudeHistory::new(path),
            &window.id,
            start,
            end,
        );
    }
    TerminalBackfill::without_output(Some(HistoryGapKind::InvalidCursor))
}
