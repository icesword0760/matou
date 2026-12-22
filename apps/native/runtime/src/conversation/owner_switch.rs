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

#[cfg(all(test, target_os = "macos"))]
#[test]
fn terminal_switch_detects_the_session_job_until_it_exits() -> Result<()> {
    use std::{io::{BufRead, BufReader}, os::unix::process::CommandExt, process::{Command, Stdio}};
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "exec 3<&0; /bin/cat <&3 >/dev/null & echo ready; wait"])
        .stdin(Stdio::piped()).stdout(Stdio::piped());
    // SAFETY: setsid is async-signal-safe. Use a new session just like a PTY.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 { return Err(std::io::Error::last_os_error()); }
            Ok(())
        });
    }
    let mut shell = cmd.spawn()?;
    let mut ready = String::new();
    BufReader::new(shell.stdout.take().unwrap()).read_line(&mut ready)?;
    let active = ShellOwner::terminal_has_children(shell.id());
    drop(shell.stdin.take());
    assert!(shell.wait()?.success());
    assert_eq!(ready.trim(), "ready");
    assert!(active?);
    assert!(!ShellOwner::terminal_has_children(shell.id())?);
    Ok(())
}

// A preview build can include fixture support and still run real agents.
// Only a fixture may use the short timeout.
const SWITCH_TIMEOUT: Duration = Duration::from_secs(30);

fn switch_start_deadline(fixture: bool) -> Instant {
    Instant::now() + if fixture { Duration::from_secs(6) } else { SWITCH_TIMEOUT }
}

// A private connection may only reuse a preflight for the same card location.
// Provider session echoes alone do not attest account, permission or model.
#[derive(Clone, PartialEq, Eq)]
struct SwitchScope {
    kind: String,
    cwd: String,
    context: String,
}
impl SwitchScope {
    fn capture(card: &StoredSession) -> Self {
        Self {
            kind: card.kind.clone(),
            cwd: card.cwd.clone(),
            context: card.execution_context_id.clone(),
        }
    }
    fn matches(&self, card: &StoredSession) -> bool {
        card.archived_at.is_none()
            && *self == Self::capture(card)
            && std::path::Path::new(&card.cwd).is_dir()
    }
}

struct SwitchApproval {
    scope: Option<SwitchScope>,
    nonce: String,
    request: SwitchRequest,
    activity: SwitchActivity,
}

#[derive(Clone, PartialEq, Eq)]
struct FrozenWriter {
    run: String,
    settings: restore::Baseline,
}

#[derive(Clone)]
struct CodexTransfer {
    card: Arc<conversation::codex::ManagedCodex>,
    facts: restore::RestoreFacts,
}

struct ModeSwitch {
    codex: Option<CodexTransfer>,
    antigravity: Option<AgTransfer>,
    claude: Option<agent_view::ClaudeTransfer>,
    dsh_target: Option<DshLaunch>,
    source: Option<FrozenWriter>,
    scope: Option<SwitchScope>,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalRoute { Direct, Antigravity, Codex, Dsh }

#[derive(Clone)]
enum Release {
    Conversation(Option<(u64, restore::RestoreFacts)>),
    Terminal(Option<mpsc::Sender<bool>>),
    Direct,
}

enum SwitchPhase {
    Prepared(SwitchActivity, Release),
    CheckTerminalInput {
        run: String,
        route: TerminalRoute,
        revision: mpsc::Receiver<Option<u64>>,
        approved: Option<SwitchActivity>,
    },
    ProbeAg(u64, mpsc::Receiver<Option<restore::RestoreFacts>>),
    PrepareAg(AgTransfer, mpsc::Receiver<Result<()>>),
    VerifyAg(u64, mpsc::Receiver<Option<restore::RestoreFacts>>),
    FreezeCodex(mpsc::Receiver<restore::RestoreFacts>, mpsc::Sender<bool>, String),
    DisconnectCodex,
    RecheckCodex(mpsc::Receiver<bool>),
    StartCheckedTerminal,
    ProbeCodex(u64, mpsc::Receiver<Option<restore::RestoreFacts>>),
    ProbeDsh(u64, mpsc::Receiver<Option<restore::RestoreFacts>>),
    FreezeDsh(String, Option<restore::Baseline>),
    PrepareDsh(FrozenWriter, mpsc::Receiver<Result<(restore::Baseline, Option<DshLaunch>)>>),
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

    pub(crate) fn has_managed_relaunch(&self, id: &str) -> bool {
        self.launching_codex.is_some() && self.switch_terminal_authority.as_ref().is_some_and(|a| a.0 == id)
    }

    pub(crate) fn launch_managed_codex(&mut self, id: &str, expected: Option<&str>, terminal: matou_native_terminal::TerminalOptions) -> Result<()> {
        let transfer = self.launching_codex.clone().context("缺少受管服务")?;
        ensure!(self.has_managed_relaunch(id) && expected == Some(transfer.facts.id.as_str())
            && !self.codex_terminals.contains_key(id), "原会话身份不符");
        let mut launch = transfer.card.terminal_launch(&transfer.facts).context("受管服务尚未释放")?;
        launch.cols = terminal.cols;
        launch.rows = terminal.rows;
        // Do not install provider hooks or rebuild argv. The relay is the sole
        // identity observer and the private endpoint must never enter metadata.
        self.launch_run(SessionOptions {
            session_id: id.into(), terminal, launch, journal: Default::default(),
            restored_history: Vec::new(), screen_recovery: None, collect_history: false,
        }, false, "", None, None, None, LaunchActivity::Preserve).map_err(|error| {
            if error.is::<SwitchOwnershipUnconfirmed>() { error } else { anyhow::anyhow!("无法启动受管终端") }
        })?;
        let pid = self.shells[id].worker.process_id();
        let relay = transfer.card.connect_terminal(pid, self.shells[id].run_id.clone(), transfer.facts).map_err(|_| SwitchOwnershipUnconfirmed)?;
        self.codex_terminals.insert(id.into(), relay);
        Ok(())
    }

    pub(crate) fn suppress_terminal_write(&self, id: &str) -> bool {
        self.shells.get(id).and_then(|s| s.ag_guard.as_ref()).is_some_and(|g| !g.admitted || g.rejected)
            || self.shells.get(id).and_then(|s| s.hook.as_ref())
            .and_then(|h| h._registration.dsh_guard.as_ref()).is_some_and(|g| !g.admitted)
            || self.codex_terminals.get(id).is_some_and(|t| !t.live()
            || self.shells.get(id).is_none_or(|s| !t.owns(id, &s.run_id, s.worker.process_id())))
            || self.mode_switches.get(id).is_some_and(|switch| !matches!(switch.phase, SwitchPhase::Check(..)))
            || self.conversation_modes.contains(id)
            || self.changing_agent_view(id)
            || self.switch_blocked.contains(id)
    }

    fn publish_switch(&mut self, id: &str, update: ConversationUpdate) {
        if let ConversationUpdate::SwitchFailed(error) = &update {
            self.remember_view_refusal(id, error);
        }
        self.pending.push(conversation_update(id, update));
    }

    fn require_confirmation(&mut self, id: &str, mode: ConversationMode, activity: SwitchActivity) {
        if self.changing_agent_view(id) {
            self.publish_switch(
                id,
                ConversationUpdate::SwitchFailed(SwitchError::Unavailable(
                    "请先处理正在执行的任务、待答请求或终端中尚未发送的内容，再重新切换。".into(),
                )),
            );
            return;
        }
        let scope = if self.composer_v1 {
            let Ok(Some(card)) = self.session(id) else {
                return;
            };
            Some(SwitchScope::capture(&card))
        } else {
            None
        };
        let approval = SwitchApproval {
            scope,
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

    fn terminal_has_children(pid: u32) -> Result<bool> {
        Ok(!Self::terminal_children(pid)?.is_empty())
    }

    #[cfg(target_os = "macos")]
    fn terminal_children(pid: u32) -> Result<BTreeSet<u32>> {
        // /bin/ps is setuid on macOS and cannot launch in a sandbox. Check
        // the whole session, including jobs in other process groups.
        let session = libc::pid_t::try_from(pid)?;
        let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        ensure!(count > 0, "Could not size the PTY process list");
        let mut pids = vec![0 as libc::pid_t; count as usize + 64];
        let bytes = i32::try_from(std::mem::size_of_val(pids.as_slice()))?;
        // SAFETY: the kernel writes at most bytes into the initialized array.
        let read = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes) };
        ensure!(read > 0 && (read as usize) < pids.len(), "Incomplete PTY process list");
        let mut children = BTreeSet::new();
        for &member in &pids[..read as usize] {
            if member <= 1 || member == session || unsafe { libc::getsid(member) } != session {
                continue;
            }
            let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
            let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>())?;
            // SAFETY: only inspect a complete response. A member whose state
            // can't be verified is conservatively treated as running.
            let got = unsafe {
                libc::proc_pidinfo(member, libc::PROC_PIDTBSDINFO, 0, info.as_mut_ptr().cast(), size)
            };
            if got != size || unsafe { info.assume_init() }.pbi_status != libc::SZOMB {
                children.insert(member as u32);
            }
        }
        Ok(children)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn terminal_children(pid: u32) -> Result<BTreeSet<u32>> {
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
        Ok(String::from_utf8_lossy(&output.stdout).lines().filter_map(|line| {
            let mut columns = line.split_ascii_whitespace();
            let member = columns.next()?.parse::<libc::pid_t>().ok()?;
            (member != session
                && member > 1
                && !columns.next()?.starts_with('Z')
                && unsafe { libc::getsid(member) } == session).then_some(member as u32)
        }).collect())
    }

    #[cfg(not(unix))]
    fn terminal_children(_: u32) -> Result<BTreeSet<u32>> {
        // The PTY worker remains the source of process exit evidence here.
        Ok(BTreeSet::new())
    }

    fn terminal_release_is_confirmed(&self, switch: &ModeSwitch) -> bool {
        switch.terminal_session.is_none_or(|pid| {
            Self::terminal_has_children(pid).is_ok_and(|has_children| !has_children)
        })
    }

    // Claude keeps the Mac awake briefly after a completed response.
    // Only discount the system helper directly owned by that idle CLI.
    // Shell jobs and nested processes still block, and the post-stop check
    // below still requires every member of the PTY session to exit.
    #[cfg(target_os = "macos")]
    fn claude_keep_awake(parent: u32, pid: u32) -> bool {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of_val(&info) as i32;
        let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: both calls are bounded by their respective output buffers.
        // A process whose identity cannot be confirmed remains a blocker.
        unsafe {
            if libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            ) != size
                || info.assume_init().pbi_ppid != parent
            {
                return false;
            }
            let length =
                libc::proc_pidpath(pid as i32, path.as_mut_ptr().cast(), path.len() as u32);
            length > 0 && path.get(..length as usize) == Some(b"/usr/bin/caffeinate".as_slice())
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn claude_keep_awake(_: u32, _: u32) -> bool {
        false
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
                let shell = shell.expect("live terminal");
                // An idle, newly opened Claude can already own persistent MCP
                // processes. Never treat their presence as a submitted turn.
                let unsubmitted = shell.hook.as_ref().is_some_and(|hook| {
                    hook.profile == LaunchProfile::ClaudeCode
                        && hook.last_submission.is_none()
                        && hook
                            .last_observation
                            .as_ref()
                            .is_some_and(|o| o.event == "SessionStart")
                });
                if unsubmitted || self.untouched_terminal(id).is_some() {
                    false
                } else if let Some(hook) = shell.hook.as_ref().filter(|h| {
                    h.profile == LaunchProfile::ClaudeCode
                        && status == "idle"
                        && h.claude_waiting_since_ms.is_none()
                        && h.last_observation
                            .as_ref()
                            .is_some_and(|o| o.event == "Stop")
                }) {
                    // Stop settles the prompt, never a newer background job.
                    // Release still checks that the whole PTY session exits.
                    let parent = shell.worker.process_id();
                    Self::terminal_children(parent)?
                        .difference(&hook.claude_startup_processes)
                        .any(|&pid| !Self::claude_keep_awake(parent, pid))
                } else {
                    Self::terminal_has_children(shell.worker.process_id())?
                }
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
                if let Some(scope) = &approval.scope
                    && !self.session(id)?.is_some_and(|c| scope.matches(&c))
                {
                    self.switch_approvals.remove(id);
                    self.publish_switch(
                        id,
                        ConversationUpdate::SwitchFailed(SwitchError::WaitingForIdentity),
                    );
                    return Ok(());
                }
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
        let scope = self.composer_v1.then(|| SwitchScope::capture(&card));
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
                record.fixture_kind = Some(card.kind.clone());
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
        // Pin the identity on first entry without replacing a different saved ID.
        if self.restore_verification_v1
            && !self.conversation_fixtures
            && let Some(binding) = self.environment_provider_binding(id, &card.kind)?
        {
            record.identity.get_or_insert(binding.provider_session_id);
        }
        if mode == ConversationMode::Conversation
            && record.identity.is_none()
            && let Some(permission) = self.untouched_terminal(id)
        {
            record.initial_permission = (permission != "default").then(|| permission.to_owned());
        }
        let probe_codex = mode == ConversationMode::Terminal && card.kind == "codex"
            && scope.is_some() && self.restore_verification_v1 && !self.conversation_fixtures
            && self.conversation_cards.get(id).is_some_and(|c| {
                c.gate.managed_codex.as_ref().is_some_and(|service| service.active())
            });
        let returning_codex = mode == ConversationMode::Conversation && card.kind == "codex"
            && scope.is_some() && self.restore_verification_v1 && !self.conversation_fixtures
            && self.codex_terminals.get(id).is_some_and(|t| {
                Some(&t.source.id) == record.identity.as_ref() && self.environment_worker_active(id)
                    && t.owns(id, &self.shells[id].run_id, self.shells[id].worker.process_id())
            });
        // A lost relay must not fall through to the ordinary terminal stop path.
        if mode == ConversationMode::Conversation && self.codex_terminals.contains_key(id) && !returning_codex {
            self.publish_switch(id, ConversationUpdate::SwitchFailed(SwitchError::Unavailable(
                "无法核实受管终端连接，已保留终端模式".into())));
            return Ok(());
        }
        let managed_dsh = scope.is_some() && card.kind == "dsh" && !self.conversation_fixtures
            && self.restore_verification_v1 && record.identity.is_some()
            && match mode {
                ConversationMode::Terminal => self.conversation_cards.contains_key(id),
                ConversationMode::Conversation => self.shells.get(id).and_then(|s| s.hook.as_ref())
                    .and_then(|h| h._registration.dsh_guard.as_ref()).is_some_and(|g| g.admitted),
            };
        let managed_ag = scope.is_some() && card.kind == "antigravity" && !self.conversation_fixtures
            && self.restore_verification_v1 && record.identity.is_some()
            && match mode {
                ConversationMode::Terminal => self.conversation_cards.get(id)
                    .is_some_and(|c| c.gate.launch.ag_client.is_some() && matches!(c.state,
                        EngineState::Ready { idle: true, root_running: false, waiting: false, background_tasks: 0 })),
                ConversationMode::Conversation => self.shells.get(id).is_some_and(|s| s.ag_guard.is_some()),
            };
        let claude = scope
            .as_ref()
            .and_then(|s| self.claude_transfer(id, record.conversation_mode, &record, s));
        let source = self.preflight_writer(id, &record, scope.as_ref());
        if let Some(scope) = &scope
            && (!self.switch_scope_valid(id, scope, &record, true)?
                || (!self.conversation_fixtures && record.identity.is_some() && source.is_none()
                    && claude.is_none() && !probe_codex && !returning_codex && !managed_dsh && !managed_ag))
        {
            let locale = sessions::current_interface_locale(sessions::read_locale_preference(root));
            let message = match self.conversation_cards.get(id).map(|c| c.state) {
                Some(EngineState::Ready { waiting: true, .. }) => locale.text(
                    "未切换。请回到会话，先处理待审批或待回答的请求。",
                    "View unchanged. Return to the conversation to handle the pending approval or question.",
                ),
                Some(EngineState::Ready { root_running: true, .. }) => locale.text(
                    "无法安全切换，当前任务仍在原会话中运行。",
                    "Can’t switch safely. The current task is still running in the conversation.",
                ),
                _ if matches!(card.kind.as_str(), "claude-code" | "antigravity") && source.is_none() => locale.text(
                    "无法确认终端会沿用当前会话的权限和模型。请继续使用原界面。",
                    "Can’t verify the terminal’s permissions and model for this session. Keep using the current view.",
                ),
                _ => locale.text(
                    "无法核实原会话的账号、权限与模型，已保留当前模式。",
                    "Couldn’t verify the account, permissions and model for this session. View unchanged.",
                ),
            };
            self.publish_switch(
                id,
                ConversationUpdate::SwitchFailed(SwitchError::Unavailable(message.into())),
            );
            return Ok(());
        }
        let mut switch = ModeSwitch {
            claude,
            codex: None,
            antigravity: None,
            dsh_target: None,
            source,
            scope,
            target: mode,
            record,
            phase: SwitchPhase::Start,
            deadline: switch_start_deadline(self.conversation_fixtures),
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
                || card.materials.occupied()
                || card.composer.busy(&card.draft)
                || card.composing
                || (card.submitted && card.identity.is_none())
            {
                self.publish_switch(
                    id,
                    ConversationUpdate::SwitchFailed(SwitchError::WaitingForIdentity),
                );
                return Ok(());
            }
            switch.phase = if managed_ag {
                SwitchPhase::ProbeAg(card.worker_generation, card.worker.probe_detach(card.worker_generation))
            } else if managed_dsh {
                SwitchPhase::ProbeDsh(card.worker_generation, card.worker.probe_detach(card.worker_generation))
            } else if probe_codex {
                SwitchPhase::ProbeCodex(card.worker_generation, card.worker.probe_detach(card.worker_generation))
            } else {
                SwitchPhase::Check(card.worker.preflight_stop(None, false)?.0, approved)
            };
        } else if let Some(shell) = self.shells.get(id).filter(|s| !s.ended && !s.retiring) {
            // Read behind all accepted writes, then block further input until
            // this attempt finishes. A provider can be idle with a nonempty
            // prompt, e.g. when a resize causes a fresh status-line report.
            let route = if managed_ag { TerminalRoute::Antigravity }
                else if managed_dsh { TerminalRoute::Dsh }
                else if returning_codex { TerminalRoute::Codex }
                else { TerminalRoute::Direct };
            let (reply, revision) = mpsc::channel();
            shell.worker.send(WorkerCommand::PendingInputRevision { reply })?;
            switch.phase = SwitchPhase::CheckTerminalInput {
                run: shell.run_id.clone(), route, revision, approved,
            };
        } else {
            ensure!(!managed_ag && !managed_dsh && !returning_codex, "原终端已关闭");
            let activity = self.terminal_activity(id)?;
            if (activity.pending || activity.running) && approved.as_ref() != Some(&activity) {
                self.require_confirmation(id, mode, activity);
                return Ok(());
            }
            self.stage_release(root, id, &mut switch, activity, Release::Direct)?;
        }
        self.mode_switches.insert(id.into(), switch);
        Ok(())
    }

    // A global change has a common boundary. Until every card is ready,
    // keep the old writers alive, even if other probes take several seconds.
    fn stage_release(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        activity: SwitchActivity,
        release: Release,
    ) -> Result<()> {
        if self.waiting_for_other_agents(id) {
            switch.phase = SwitchPhase::Prepared(activity, release);
            return Ok(());
        }
        match release {
            Release::Direct => self.release_direct_terminal(root, id, switch, activity)?,
            Release::Terminal(decision) => {
                self.arm_switch(root, id, switch, activity)?;
                self.publish_switch(id, ConversationUpdate::SwitchStarted);
                let stopped = self.stop_for_catalog_load(id)?;
                if let Some(decision) = decision {
                    decision.send(true).context("终端连接未确认释放")?;
                }
                switch.phase = SwitchPhase::StopTerminal(stopped);
            }
            Release::Conversation(detach) => {
                self.arm_switch(root, id, switch, activity.clone())?;
                let (reply, drain) = self.conversation_cards[id].worker.preflight_stop_checked(
                    Some(activity.clone()),
                    true,
                    detach,
                )?;
                switch.phase = SwitchPhase::Arm(
                    reply,
                    activity,
                    drain.expect("armed stops have a drain barrier"),
                );
            }
        }
        switch.deadline = Instant::now() + SWITCH_TIMEOUT;
        Ok(())
    }

    fn release_direct_terminal(
        &mut self, root: &Path, id: &str, switch: &mut ModeSwitch, activity: SwitchActivity,
    ) -> Result<()> {
        self.arm_switch(root, id, switch, activity)?;
        self.publish_switch(id, ConversationUpdate::SwitchStarted);
        if self
            .shells
            .get(id)
            .is_some_and(|shell| shell.ended && shell.worker.is_finished() && !shell.retiring)
        {
            let mut shell = self.shells.remove(id).expect("verified finished terminal");
            if shell.exit_error.is_some() || shell.worker.join_after_shutdown().is_err() {
                switch.terminal_cleanup_unprovable = true;
                self.mark_switch_unconfirmed(root, id, switch);
            }
        } else if self.has_shell_worker(id) {
            match self.stop_for_catalog_load(id) {
                Ok(receiver) => switch.phase = SwitchPhase::StopTerminal(receiver),
                Err(_) => {
                    switch.terminal_cleanup_unprovable = true;
                    self.mark_switch_unconfirmed(root, id, switch);
                }
            }
        }
        Ok(())
    }

    fn switch_scope_valid(
        &self,
        id: &str,
        scope: &SwitchScope,
        record: &ConversationModeRecord,
        before_launch: bool,
    ) -> Result<bool> {
        let Some(stored) = self.session(id)? else {
            return Ok(false);
        };
        if !scope.matches(&stored) || self.control_is_read_only()? {
            return Ok(false);
        }
        if self.conversation_fixtures {
            return Ok(true);
        }
        if !before_launch && record.identity.is_none() {
            return Ok(true);
        }
        let Some(binding) = self.environment_provider_binding(id, &stored.kind)? else {
            let untouched = self.changing_agent_view(id)
                && record.conversation_mode == ConversationMode::Terminal
                && (self.untouched_terminal(id).is_some()
                    || record.switching && !self.has_shell_worker(id))
                && !self.connection.query_row(
                    "SELECT EXISTS(SELECT 1 FROM provider_bindings WHERE session_id=?)",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?;
            return Ok(record.identity.is_none()
                && (untouched || self.fresh_sibling_session(id)?)
                && !self.conversation_cards.contains_key(id));
        };
        if !self.restore_verification_v1
            || stored.kind == "dsh" && (binding.metadata["restore_baseline"]["facts"]["id"] != binding.provider_session_id
                || !binding.metadata["dshPermissionPending"].is_null())
            || !binding.resumable || binding.provider_session_id.trim().is_empty()
            || record.identity.as_ref().is_some_and(|saved| saved != &binding.provider_session_id)
        {
            return Ok(false);
        }
        if !before_launch {
            return Ok(true);
        }
        // A rejected/recovering conversation cannot escape to a writable CLI.
        Ok(match self.conversation_cards.get(id) {
            Some(card) => !card.gate.locked() && card.binding_recorded
                && card.ready_identity_matches(id, Some(&binding.provider_session_id)),
            None => record.conversation_mode == ConversationMode::Terminal || record.switching,
        })
    }

    // Both readbacks belong to this live writer, never to the saved binding.
    // A prepared target must guarantee an inert launch until admission. In
    // particular, argv reconstructed from metadata is not a preflight.
    fn preflight_writer(
        &self,
        id: &str,
        record: &ConversationModeRecord,
        scope: Option<&SwitchScope>,
    ) -> Option<FrozenWriter> {
        let scope = scope?;
        if self.conversation_fixtures {
            return None;
        }
        let expected = record.identity.as_deref()?;
        let (run, current, prepared) = match record.conversation_mode {
            ConversationMode::Terminal => {
                let shell = self.shells.get(id)?;
                if !self.terminal_relaunch_identity_confirmed(id, expected) {
                    return None;
                }
                (
                    &shell.run_id,
                    shell.handoff_settings.as_ref()?,
                    shell.prepared_conversation.as_ref()?,
                )
            }
            ConversationMode::Conversation => {
                let card = self.conversation_cards.get(id)?;
                let (generation, prepared) = card.gate.prepared_terminal.as_ref()?;
                if *generation != card.worker_generation {
                    return None;
                }
                (
                    card.conversation_run_id.as_ref()?,
                    card.gate.current.as_ref()?,
                    prepared,
                )
            }
        };
        (current.facts.id == expected
            && provider_kind(current.facts.provider) == scope.kind
            && current.cwd == Path::new(&scope.cwd)
            && prepared.matches_handoff(current))
        .then(|| FrozenWriter {
            run: run.clone(),
            settings: current.clone(),
        })
    }

    fn arm_switch(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        activity: SwitchActivity,
    ) -> Result<()> {
        if let Some(before) = &switch.antigravity {
            self.check_ag_source(id, switch, before)?;
        }
        if let Some(scope) = &switch.scope {
            ensure!(
                self.switch_scope_valid(id, scope, &switch.record, true)?
                    && self.claude_transfer(
                        id,
                        switch.record.conversation_mode,
                        &switch.record,
                        scope
                    ) == switch.claude
                    && self.preflight_writer(id, &switch.record, Some(scope)) == switch.source,
                "The switch source changed before release"
            );
        }
        switch.stopped_tasks = activity.pending || activity.running;
        switch.record.switching = true;
        if let Some(card) = self.conversation_cards.get(id) {
            switch.record.draft = Some(card.draft.clone());
            switch.record.reattach_materials = false;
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
            switch.record.reattach_materials = false;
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
                Some(switch_backfill(
                    window,
                    &fake_conversation_history_path(root, id),
                ))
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
            // A verified empty Claude handoff keeps the reserved ID, but
            // Claude creates its transcript only on the first message.
            let empty = switch.claude.as_ref().is_some_and(|c| c.empty && c.id == identity);
            return Some(TerminalBackfill::without_output(
                (!empty).then_some(HistoryGapKind::MissingTranscript),
            ));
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
                // A failed return to a managed terminal has no surviving
                // listener proof. Never clear the marker into a generic PTY.
                if record.conversation_mode == ConversationMode::Terminal
                    && self.session(id)?.is_some_and(|card| card.kind == "codex") {
                    self.publish_switch(id, ConversationUpdate::SwitchFailed(record.switch_failure.unwrap()));
                    return Ok(());
                }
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
                        let composer = self.composer_v1;
                        let card = self.conversation_card(root, id)?;
                        let draft = card.draft.clone();
                        let state = card.state;
                        let updates = if composer && !card.composer.subscribed() {
                            card.subscribe()
                        } else {
                            Vec::new()
                        };
                        self.publish_switch(id, ConversationUpdate::SwitchStarted);
                        self.publish_switch(
                            id,
                            ConversationUpdate::Mode(ConversationMode::Conversation),
                        );
                        self.publish_switch(id, ConversationUpdate::Draft(draft));
                        self.pending.extend(updates.into_iter().map(|update| conversation_update(id, update)));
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
            } else {
                retry_after_workers(switch.terminal_cleanup_unprovable, switch.codex.is_some() && self.codex_terminals.contains_key(id))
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
            SwitchPhase::Prepared(activity, release) => {
                // Each outstanding probe has its own deadline. Once prepared,
                // only the group can release or cancel this member.
                if !self.waiting_for_other_agents(id) {
                    let (activity, release) = (activity.clone(), release.clone());
                    self.stage_release(root, id, switch, activity, release)?;
                }
            }
            SwitchPhase::CheckTerminalInput { run, route, revision, approved } => {
                let line = match revision.try_recv() {
                    Err(mpsc::TryRecvError::Empty) if !expired => return Ok(false),
                    Ok(revision) if !expired => revision,
                    _ => anyhow::bail!("无法核实终端里是否还有未发送的输入，已保留原终端。"),
                };
                ensure!(self.shells.get(id).is_some_and(|shell| {
                    shell.run_id == *run && !shell.retiring && !shell.ended
                }), "原终端已变化");
                let mut activity = if *route == TerminalRoute::Direct {
                    self.terminal_activity(id)?
                } else {
                    // Managed clients still verify their own activity before
                    // release. Consent to discard a line never permits a stop.
                    SwitchActivity { generation: run.clone(), pending: false, running: false }
                };
                if let Some(revision) = line {
                    activity.generation.push_str(&format!(":input:{revision}"));
                }
                if (line.is_some() || activity.pending || activity.running)
                    && approved.as_ref() != Some(&activity)
                {
                    if *route == TerminalRoute::Antigravity {
                        self.ag_terminal_source(id).map_err(|e| ag_handoff::Blocked::localized(root, e))?;
                    }
                    self.require_confirmation(id, switch.target, activity);
                    return Ok(true);
                }
                if approved.is_some() && approved.as_ref() != Some(&activity) {
                    self.publish_switch(id, ConversationUpdate::SwitchFailed(SwitchError::WaitingForIdentity));
                    return Ok(true);
                }
                match route {
                    TerminalRoute::Antigravity => {
                        let before = self.ag_terminal_source(id).map_err(|e| ag_handoff::Blocked::localized(root, e))?;
                        switch.phase = self.prepare_ag_switch(id, before)?;
                    }
                    TerminalRoute::Dsh => {
                        let shell = self.shells.get_mut(id).context("原终端已关闭")?;
                        shell.hook.as_mut().context("无法连接原终端")?._registration.challenge_dsh()?;
                        switch.phase = SwitchPhase::FreezeDsh(run.clone(), None);
                    }
                    TerminalRoute::Codex => {
                        let (reply, decision) = self.codex_terminals.get(id)
                            .and_then(|t| t.freeze()).context("无法确认终端连接")?;
                        switch.phase = SwitchPhase::FreezeCodex(reply, decision, run.clone());
                    }
                    TerminalRoute::Direct => {
                        self.stage_release(root, id, switch, activity, Release::Direct)?
                    }
                }
                return Ok(false);
            }
            SwitchPhase::ProbeAg(..) | SwitchPhase::PrepareAg(..) => {
                return self.advance_ag_probe(root, id, switch, expired)
                    .map_err(|e| ag_handoff::Blocked::localized(root, e));
            }
            SwitchPhase::ProbeDsh(..) | SwitchPhase::FreezeDsh(..) | SwitchPhase::PrepareDsh(..) => {
                return self.advance_dsh_probe(root, id, switch, expired);
            }
            SwitchPhase::FreezeCodex(reply, decision, run) => {
                let facts = match reply.try_recv() {
                    Err(mpsc::TryRecvError::Empty) if !expired => return Ok(false),
                    Ok(facts) if !expired => facts,
                    _ => {
                        self.publish_switch(id, ConversationUpdate::SwitchFailed(SwitchError::Unavailable(
                            "终端仍有活动或无法核实设置，已保留终端模式".into())));
                        return Ok(true);
                    }
                };
                let decision = decision.clone();
                let terminal = self.codex_terminals.get(id).context("终端连接已关闭")?;
                ensure!(Some(&facts.id) == switch.record.identity.as_ref() && self.environment_worker_active(id)
                    && self.shells[id].run_id == *run && terminal.source.id == facts.id
                    && terminal.owns(id, run, self.shells[id].worker.process_id()) && terminal.verified_idle(), "终端身份已变更");
                switch.codex = Some(CodexTransfer { card: terminal.card.clone(), facts });
                // Freeze can race the owner's ordinary poll. Persist its preceding
                // turn receipt before reading the same work-status guard.
                let mut events = Vec::new();
                self.sync_managed_work(id, &mut events)?;
                self.pending.extend(events);
                let activity = self.terminal_activity(id)?;
                ensure!(!activity.pending && !activity.running, "终端仍有待处理的操作");
                self.stage_release(root, id, switch, activity, Release::Terminal(Some(decision)))?;
            }
            SwitchPhase::DisconnectCodex => {
                let terminal = self.codex_terminals.get(id).context("缺少终端释放凭证")?;
                ensure!(switch.codex.as_ref().is_some_and(|t| Arc::ptr_eq(&terminal.card, &t.card)
                    && terminal.source.id == t.facts.id), "终端释放凭证不匹配");
                match terminal.released.try_recv() {
                    Ok(true) => {
                        self.codex_terminals.remove(id);
                        self.after_failed_start(root, id, switch)?;
                        return Ok(!switch.record.switching);
                    }
                    Err(mpsc::TryRecvError::Empty) if !expired => (),
                    Ok(false) if terminal.card.proxy_stopped() => {
                        self.codex_terminals.remove(id);
                        self.record_recovery_failure(root, id, switch,
                            "终端连接已关闭，但无法确认原会话仍为空闲".into(),
                            "无法核实会话交接，未启动新的写入方".into())?;
                        return Ok(true);
                    }
                    _ => self.mark_switch_unconfirmed(root, id, switch),
                }
            }
            SwitchPhase::ProbeCodex(generation, reply) => {
                let facts = match reply.try_recv() {
                    Err(mpsc::TryRecvError::Empty) if !expired => return Ok(false),
                    Ok(facts) if !expired => facts,
                    _ => None,
                };
                let verified = switch.scope.as_ref().is_some_and(|scope| {
                    self.session(id).ok().flatten().is_some_and(|stored| scope.matches(&stored))
                }) && self.conversation_cards.get(id).is_some_and(|card| {
                    card.worker_generation == *generation && !card.gate.locked()
                        && facts.as_ref().is_some_and(|f| f.provider == ProviderId::Codex
                            && Some(&f.id) == switch.record.identity.as_ref()
                            && card.identity.as_ref() == Some(&f.id))
                });
                if verified && let Some(facts) = facts
                    && let Some(card) = self.conversation_cards.get(id)
                    && let Some(service) = card.gate.managed_codex.as_ref()
                    && service.prepared(*generation, &facts.id) {
                    switch.codex = Some(CodexTransfer { card: service.clone(), facts });
                    switch.phase = SwitchPhase::Check(card.worker.preflight_stop(None, false)?.0, None);
                    return Ok(false);
                }
                let message = if verified {
                    "无法在开放输入前核实终端实际连接的会话和设置，已保留会话模式"
                } else {
                    "无法核实 Codex 的空闲状态、目标、账号或设置，已保留会话模式"
                };
                self.publish_switch(id, ConversationUpdate::SwitchFailed(SwitchError::Unavailable(message.into())));
                return Ok(true);
            }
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
                        || card.materials.occupied()
                        || card.composer.busy(&card.draft)
                        || card.composing
                        || (card.submitted && card.identity.is_none())
                    {
                        self.publish_switch(
                            id,
                            ConversationUpdate::SwitchFailed(SwitchError::WaitingForIdentity),
                        );
                        return Ok(true);
                    }
                    if let Some(transfer) = &switch.codex {
                        ensure!(card.gate.managed_codex.as_ref().is_some_and(|service|
                            Arc::ptr_eq(service, &transfer.card) && service.prepared(card.worker_generation, &transfer.facts.id)),
                            "受管会话已变化，已保留会话模式");
                    }
                    let detach = switch.codex.as_ref().map(|t| (card.worker_generation, t.facts.clone()))
                        .or_else(|| switch.antigravity.as_ref().map(|t| (card.worker_generation, t.settings.facts.clone())))
                        .or_else(|| switch.dsh_source().map(|b| (card.worker_generation, b.facts.clone())));
                    self.stage_release(root, id, switch, activity, Release::Conversation(detach))?;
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
                    Err(mpsc::TryRecvError::Disconnected) if switch.codex.is_some() || switch.dsh_source().is_some() || switch.antigravity.is_some() => {
                    switch.record.switching = false;
                    switch.record.save(root, id)?;
                    self.publish_switch(id, ConversationUpdate::SwitchFailed(SwitchError::Unavailable(
                        "会话活动或设置已变化，已保留会话模式".into())));
                    return Ok(true);
                }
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
                            if switch.codex.is_some() && self.codex_terminals.contains_key(id) {
                                switch.phase = SwitchPhase::DisconnectCodex;
                            } else {
                                self.after_failed_start(root, id, switch)?;
                            }
                        } else if let Err(error) = self.persist_old_tail(root, id, switch) {
                            self.handle_bad_tail(root, id, switch, error)?;
                        } else {
                            switch.phase = if switch.codex.is_some() {
                                SwitchPhase::DisconnectCodex
                            } else { SwitchPhase::Start };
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
            SwitchPhase::RecheckCodex(reply) => {
                match reply.try_recv() {
                    Ok(true) if !expired => switch.phase = SwitchPhase::StartCheckedTerminal,
                    // A deadline is not a shutdown receipt. Keep the single
                    // bounded probe until it returns; never race it on Retry.
                    Err(mpsc::TryRecvError::Empty) => (),
                    _ if switch.codex.as_ref().is_some_and(|t| t.card.proxy_stopped()) => {
                        return self.start_failed(root, id, switch, "codex_recheck",
                            "已关闭新连接，但无法重新核实原终端的会话、设置和空闲状态".into());
                    }
                    _ => self.mark_switch_unconfirmed(root, id, switch),
                }
            }
            SwitchPhase::Start | SwitchPhase::StartCheckedTerminal => {
                if !self.terminal_release_is_confirmed(switch) {
                    self.mark_switch_unconfirmed(root, id, switch);
                    return Ok(false);
                }
                if let Some(scope) = &switch.scope
                    && (!self.switch_scope_valid(id, scope, &switch.record, true)?
                        || switch.antigravity.as_ref().is_some_and(|t| Some(&t.settings.facts.id) != switch.record.identity.as_ref())
                        || switch.source.as_ref().is_some_and(|source| {
                            Some(&source.settings.facts.id) != switch.record.identity.as_ref()
                        }))
                {
                    self.mark_switch_unconfirmed(root, id, switch);
                    return Ok(false);
                }
                let mode = switch.launch_mode();
                if let Some(t) = &switch.codex {
                    if self.codex_terminals.contains_key(id) || Some(&t.facts.id) != switch.record.identity.as_ref()
                        || !t.card.proxy_stopped() {
                        self.mark_switch_unconfirmed(root, id, switch);
                        return Ok(false);
                    }
                    if mode == ConversationMode::Terminal && switch.failure.is_some()
                        && matches!(switch.phase, SwitchPhase::Start) {
                        // The old endpoint was single-use. Do not launch a PTY
                        // until a fresh client has verified and disconnected.
                        let transfer = t.clone();
                        let (tx, rx) = mpsc::channel();
                        std::thread::Builder::new().name("matou-codex-recheck".into()).spawn(move || {
                            let _ = tx.send(transfer.card.prepare_rollback(&transfer.facts));
                        })?;
                        switch.phase = SwitchPhase::RecheckCodex(rx);
                        switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                        return Ok(false);
                    }
                    if !t.card.released(&t.facts) {
                        return self.start_failed(root, id, switch, "codex_evidence",
                            "连接已关闭，无法核实原会话与设置".into());
                    }
                }
                if switch.checkpoint.is_none() {
                    self.persist_old_tail(root, id, switch)?;
                }
                match mode {
                    ConversationMode::Conversation => {
                        self.launching_claude = switch.claude.clone();
                        self.launching_ag = switch.antigravity.clone();
                        self.launching_dsh = switch.dsh_source().cloned();
                        let result = self.start_switch_conversation(root, id, &mut switch.record, switch.codex.as_ref());
                        self.launching_claude = None;
                        self.launching_ag = None;
                        self.launching_dsh = None;
                        match result {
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
                        switch.record.identity = if let Some(claude) = &switch.claude {
                            Some(claude.id.clone())
                        } else if let Some(ag) = &switch.antigravity {
                            Some(ag.settings.facts.id.clone())
                        } else if let Some(source) = &switch.source {
                            // A previously bound writer must never fall through to
                            // legacy empty-transcript handling and start a new ID.
                            Some(source.settings.facts.id.clone())
                        } else if self.conversation_fixtures {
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
                        self.launching_codex = switch.codex.clone();
                        self.launching_claude = switch.claude.clone();
                        self.launching_ag = switch.antigravity.clone();
                        self.launching_dsh = switch.dsh_source().cloned();
                        self.prepared_dsh_relaunch = switch.dsh_target.take();
                        let result = launch_terminal(self, id, switch.record.identity.as_deref());
                        self.launching_claude = None;
                        self.launching_ag = None;
                        self.prepared_dsh_relaunch = None;
                        self.launching_dsh = None;
                        self.launching_codex = None;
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
                        switch.deadline = switch_start_deadline(self.conversation_fixtures);
                        return Ok(false);
                    }
                }
            }
            SwitchPhase::ReadyTerminal => {
                let expected = switch.record.identity.as_deref();
                let ready = if let Some(transfer) = &switch.codex {
                    self.codex_terminals.get(id).is_some_and(|terminal| {
                        terminal.live() && Arc::ptr_eq(&terminal.card, &transfer.card) && self.environment_worker_active(id)
                            && self.shells[id].worker.process_id() == terminal.pid
                            && terminal.ready.try_recv().is_ok_and(|facts| facts == transfer.facts)
                    })
                } else { match expected {
                    Some(expected) => self.terminal_relaunch_identity_confirmed(id, expected),
                    None => self.environment_worker_active(id),
                }};
                if !ready {
                    let exited = self.shells.get(id).is_some_and(|s| s.ended && s.worker.is_finished() && !s.retiring);
                    let rejected = switch.antigravity.is_some() && self.shells.get(id)
                        .and_then(|s| s.ag_guard.as_ref()).is_none_or(|g| g.rejected);
                    if expired || exited || rejected || expected.is_none() || switch.codex.is_some() && self.codex_terminals.get(id).is_none_or(|t| !t.live()) {
                        if let Some(t) = self.codex_terminals.get(id) { t.admit(false); }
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
                        if exited {
                            let mut shell =
                                self.shells.remove(id).expect("verified finished terminal");
                            switch.terminal_session = Some(shell.worker.process_id());
                            let joined = shell.worker.join_after_shutdown();
                            if shell.exit_error.is_some() || joined.is_err() {
                                switch.terminal_cleanup_unprovable = true;
                                self.mark_switch_unconfirmed(root, id, switch);
                                return Ok(false);
                            }
                            if switch.codex.is_some() {
                                switch.note_failed_start(reason);
                                switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                                switch.phase = SwitchPhase::DisconnectCodex;
                                return Ok(false);
                            }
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
                        if switch.codex.is_some() {
                            self.mark_switch_unconfirmed(root, id, switch);
                            return Ok(false);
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
                    if let Some(t) = self.codex_terminals.get(id) { t.admit(false); }
                    switch.terminal_ready = false;
                    switch.terminal_session =
                        self.shells.get(id).map(|shell| shell.worker.process_id());
                    switch.note_failed_start(format!("{error:#}"));
                    switch.phase = SwitchPhase::CleanupTerminal(self.stop_for_catalog_load(id)?);
                    switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                    return Ok(false);
                }
                if let Some(t) = self.codex_terminals.get(id) { t.admit(true); }
                return Ok(true);
            }
            SwitchPhase::ReadyConversation | SwitchPhase::VerifyAg(..) => {
                let card = self
                    .conversation_cards
                    .get(id)
                    .context("Conversation worker disappeared")?;
                let reported_error = card.start_error.is_some();
                let ready = matches!(card.state, EngineState::Ready { .. });
                let mut verified = true;
                if ready && !reported_error && let Some(ag) = &switch.antigravity {
                    if let SwitchPhase::VerifyAg(generation, reply) = &switch.phase {
                        verified = match reply.try_recv() {
                            Ok(Some(facts)) => !expired && *generation == card.worker_generation && facts == ag.settings.facts,
                            Err(mpsc::TryRecvError::Empty) if !expired => return Ok(false),
                            _ => false,
                        };
                    } else {
                        switch.phase = SwitchPhase::VerifyAg(card.worker_generation, card.worker.probe_detach(card.worker_generation));
                        return Ok(false);
                    }
                }
                let failure = if let Some(error) = &card.start_error {
                    Some(error.clone())
                } else if !verified {
                    Some("无法核实反重力会话的当前账号、权限和模型".into())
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
                    // A restore refusal may already have joined the target
                    // worker. Do not send Stop twice and strand the original.
                    let card = &self.conversation_cards[id];
                    if card.state != EngineState::Stopped && card.gate.stopping.is_none() {
                        card.worker.send_command(ConversationWorkerCommand::Stop)?;
                    }
                    switch.phase = SwitchPhase::CleanupConversation;
                    switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                }
            }
            SwitchPhase::Unconfirmed => {}
        }
        // A prepared card is still part of the operation. Its writer has
        // not been stopped and the on-disk switching bit is deliberately clear.
        Ok(!switch.record.switching
            && !matches!(
                switch.phase,
                SwitchPhase::Check(..) | SwitchPhase::Prepared(..)
            ))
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
                shell.ag_guard.as_ref().is_none_or(|g| g.admitted && !g.rejected)
                    && hook.antigravity
                    .as_ref()
                    .and_then(|run| run.run.conversation_id())
                    == Some(expected)
            }
            LaunchProfile::Dsh => hook._registration.dsh_guard.as_ref().is_none_or(|guard| guard.admitted)
                && matches!(
                hook.dsh.as_ref(),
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
        if let Some(scope) = &switch.scope {
            ensure!(
                self.switch_scope_valid(id, scope, &switch.record, false)?,
                "The switch target changed before admission"
            );
        }
        let mode = switch.launch_mode();
        if let Some(transfer) = &switch.codex {
            ensure!(Some(&transfer.facts.id) == switch.record.identity.as_ref(), "原会话身份不符");
            match mode {
                ConversationMode::Conversation => {
                    let card = &self.conversation_cards[id];
                    ensure!(card.gate.managed_codex.as_ref().is_some_and(|c| Arc::ptr_eq(c, &transfer.card))
                        && card.gate.current.as_ref().is_some_and(|b| b.facts == transfer.facts), "无法确认原会话设置");
                }
                ConversationMode::Terminal => ensure!(switch.terminal_ready && self.codex_terminals.get(id)
                    .is_some_and(|t| Arc::ptr_eq(&t.card, &transfer.card) && t.source == transfer.facts), "无法确认终端设置"),
            }
        } else if let Some(ag) = &switch.antigravity {
            let actual = match mode {
                ConversationMode::Conversation => self.conversation_cards.get(id)
                    .filter(|c| c.gate.launch.ag_client.as_ref() == Some(&ag.client))
                    .and_then(|c| c.gate.current.as_ref()),
                ConversationMode::Terminal => self.shells.get(id)
                    .and_then(|s| s.ag_guard.as_ref())
                    .filter(|g| g.client == ag.client && switch.terminal_ready)
                    .and_then(|g| g.current()),
            };
            ensure!(switch.record.identity.as_ref() == Some(&ag.settings.facts.id)
                && actual.is_some_and(|s| ag_handoff::same_settings(s, &ag.settings)), "无法核实交接后的反重力会话设置");
        } else if let Some(transfer) = &switch.claude {
            let scope = switch.scope.as_ref().context("Claude 切换缺少工作目录")?;
            let actual = self
                .claude_transfer(id, mode, &switch.record, scope)
                .context("无法核对 Claude 会话")?;
            ensure!(
                actual.id == transfer.id && actual.empty == transfer.empty,
                "Claude 会话身份已变更"
            );
            transfer.validate(&actual.settings)?;
        } else if switch.source.is_some()
            || (switch.scope.is_some()
                && !self.conversation_fixtures
                && switch.record.identity.is_some())
        {
            let source = switch.source.as_ref().context("缺少原会话设置")?;
            let actual = match mode {
                ConversationMode::Conversation => self
                    .conversation_cards
                    .get(id)
                    .and_then(|card| card.gate.current.as_ref()),
                ConversationMode::Terminal => self
                    .shells
                    .get(id)
                    .and_then(|shell| shell.handoff_settings.as_ref()),
            };
            ensure!(
                switch.record.identity.as_ref() == Some(&source.settings.facts.id)
                    && actual.is_some_and(|snapshot| snapshot.matches_handoff(&source.settings)),
                "无法核实交接后的会话设置"
            );
        }
        let staged = mode == ConversationMode::Conversation
            && self.restore_verification_v1 && !self.conversation_fixtures;
        let staged_ready = if staged {
            let card = &self.conversation_cards[id];
            let snapshot = card.gate.current.as_ref().context("缺少会话设置")?;
            ensure!(snapshot.facts.provider == card.spec.provider
                && Some(&snapshot.facts.id) == card.identity.as_ref(), "原会话身份不符");
            if let Some(expected) = card.resume_expected.as_deref() {
                let binding = self.environment_provider_binding(id, provider_kind(card.spec.provider))?;
                ensure!(binding.is_some_and(|b| b.resumable && b.provider_session_id == expected)
                    && switch.record.identity.as_deref() == Some(expected), "原会话身份不符");
                // Older protocols have no source-settings contract.
                if switch.scope.is_none() {
                    ensure!(snapshot.check_target(expected, None).is_ok(), "无法核实交接后的会话设置");
                }
            }
            Some(card.start_updates.iter().find_map(|u| match u {
                ConversationUpdate::Envelope(e) if matches!(e.event, conversation::ConversationEvent::Ready) => Some(e.clone()),
                _ => None,
            }).context("未收到会话就绪确认")?)
        } else { None };
        let previous = switch.record.conversation_mode;
        let previous_manual_override = switch.record.manual_override;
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
        if let Some(claude) = switch.claude.as_ref().filter(|c| c.empty)
            && mode == ConversationMode::Conversation
        {
            switch.record.initial_permission = claude.settings["permissionMode"]
                .as_str()
                .map(str::to_owned);
        }
        if switch.failure.is_none() {
            if self.changing_agent_view(id) {
                switch.record.manual_override = false;
            } else if !self.starting_agent_terminals.contains_key(id) {
                switch.record.manual_override = true;
            }
        }
        switch.record.conversation_mode = mode;
        switch.record.switching = false;
        if let Err(error) = switch.record.save(root, id) {
            switch.record.conversation_mode = previous;
            switch.record.manual_override = previous_manual_override;
            switch.record.backfill = previous_backfill;
            switch.record.switching = true;
            eprintln!(
                "[switch] card={id} commit failed: target={mode:?} kind={}",
                conversation_failure_kind(&error),
            );
            return Err(error);
        }
        if let Some(ready) = staged_ready {
            // Last fallible step. Never refresh the baseline on a rollback.
            let mut card = self.conversation_cards.remove(id).unwrap();
            let result = self.persist_conversation_identity(id, &mut card, &ready, switch.failure.is_none());
            self.conversation_cards.insert(id.into(), card);
            match result {
                Ok(events) => self.pending.extend(events),
                Err(error) => {
                    switch.record.conversation_mode = previous;
                    switch.record.manual_override = previous_manual_override;
                    switch.record.backfill = previous_backfill;
                    switch.record.switching = true;
                    switch.record.save(root, id)?;
                    return Err(error);
                }
            }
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
            // A rollback can reuse the mounted view, so it won't subscribe
            // again. The replacement worker always needs a fresh catalog.
            if self.composer_v1 && !card.composer.subscribed() {
                buffered.extend(card.subscribe());
            }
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
                ConversationUpdate::SwitchFailed(SwitchError::RolledBack {
                    new_engine,
                    stopped_tasks: switch.stopped_tasks,
                }),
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
        codex: Option<&CodexTransfer>,
    ) -> Result<()> {
        if let Some(transfer) = codex {
            ensure!(!self.has_shell_worker(id) && !self.conversation_cards.contains_key(id)
                && transfer.card.released(&transfer.facts), "未确认终端退出");
            let stored = self.session(id)?.context("原卡已关闭")?;
            let binding = self.codex_binding(id)?.context("未找到原会话")?;
            ensure!(stored.kind == "codex" && binding.resumable && binding.provider_session_id == transfer.facts.id,
                "未确认原会话绑定");
            let reserved = transfer.card.reserved_thread(&transfer.facts.id);
            let mut card = ConversationCard::real_with_listener(stored, record,
                transfer.card.resume_plan(&transfer.facts.id), Some(&binding), None, Some(transfer.card.clone()))?;
            if !self.conversation_fixtures {
                let allocated_run_id = (self.next_id)();
                let guard = self.run_control.as_ref().and_then(|control| {
                    match control.rebind_managed_codex(
                        transfer.card.launch(),
                        id,
                        &allocated_run_id,
                    ) {
                        Ok(guard) => Some(guard),
                        Err(error) => {
                            eprintln!("[host-control] rebind managed Codex failed: {error:#}");
                            None
                        }
                    }
                });
                card.pending_run_id = Some(allocated_run_id);
                card._control_guard = guard;
            }
            if reserved {
                card.quit_draft.resumed_empty = true;
                card.submitted = false;
            }
            card.deliveries = self.parked_conversation_deliveries.remove(id).unwrap_or_default();
            self.conversation_cards.insert(id.into(), card);
            return Ok(());
        }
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
            let mut card = ConversationCard::fixture_at(stored, path, record, adapter, self.fourcard_slot(root, id)?)?;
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
    fn dsh_source(&self) -> Option<&restore::Baseline> {
        self.source.as_ref().map(|source| &source.settings)
            .filter(|b| b.facts.provider == ProviderId::Dsh)
    }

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
        return TerminalBackfill::conversation(&ClaudeHistory::new(path), &window.id, start, end);
    }
    TerminalBackfill::without_output(Some(HistoryGapKind::InvalidCursor))
}

fn retry_after_workers(unprovable: bool, awaiting_relay: bool) -> Option<SwitchPhase> {
    if unprovable { return None; }
    Some(if awaiting_relay { SwitchPhase::DisconnectCodex } else { SwitchPhase::Start })
}

#[test]
fn quit15_retry_must_collect_late_relay_receipt_before_start() {
    assert!(retry_after_workers(true, true).is_none());
    assert!(matches!(retry_after_workers(false, false), Some(SwitchPhase::Start)));
    assert!(matches!(retry_after_workers(false, true), Some(SwitchPhase::DisconnectCodex)));
}
