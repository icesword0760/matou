use std::collections::BTreeMap;

use matou_native_core::{
    hierarchy::{BootstrapWindowInput, bootstrap_window},
    startup::{self, BootstrapResult},
    storage::CommandMetadata,
};

use super::*;
use crate::conversation::fake::FakeAdapter;

/// Exercises the same owner, PTY worker and action dispatch as the local host.
/// The fixture never loads provider settings and is confined to its temporary root.
pub struct SwitchFixture {
    pub(super) owner: ShellOwner,
    card: String,
    identity: Option<conversation::EventMeta>,
    root: tempfile::TempDir,
    events: VecDeque<ConversationUpdate>,
    terminal_failures: usize,
    terminal_starts: usize,
    pub(super) terminal_readback: Option<restore::Baseline>,
    change_tail_on_start: bool,
}

impl SwitchFixture {
    pub fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        for dir in ["workspace", "home"] {
            std::fs::create_dir(root.path().join(dir))?;
        }
        // The tests model an idle terminal. zsh may briefly have children
        // while reading system startup files. Wait for its first actual
        // prompt instead of racing that activity with the switch preflight.
        std::fs::write(
            root.path().join("home/.zshrc"),
            r#"_matou_test_ready() { print -r -- "$$" > "$HOME/.test-ready" }
precmd_functions+=(_matou_test_ready)
"#,
        )?;
        let generation = Uuid::new_v4().to_string();
        let card = format!("switch-{generation}");
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(root.path(), &generation)?
        else {
            anyhow::bail!("Expected a writable fixture");
        };
        bootstrap_window(
            &mut connection,
            &CommandMetadata {
                command_id: "bootstrap-switch".into(),
                command_type: "window.bootstrap".into(),
                request_hash: "bootstrap-switch".into(),
                causation_id: None,
                correlation_id: None,
            },
            &BootstrapWindowInput {
                window_id: "window".into(),
                default_root_directory: root
                    .path()
                    .join("workspace")
                    .to_string_lossy()
                    .into_owned(),
                default_name: "Workspace".into(),
                now: 1,
            },
            &HierarchyIds {
                workspace_id: "workspace".into(),
                execution_context_id: "context".into(),
                task_id: "task".into(),
                scene_id: "scene".into(),
                root_node_id: "node".into(),
                session_id: card.clone(),
                mount_id: "mount".into(),
            },
            "Fixture",
            1,
        )?;
        let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
        owner.conversation_fixtures = true;
        Ok(Self {
            owner,
            card,
            identity: None,
            root,
            events: VecDeque::new(),
            terminal_failures: 0,
            terminal_starts: 0,
            terminal_readback: None,
            change_tail_on_start: false,
        })
    }

    pub fn path(&self) -> &Path {
        self.root.path()
    }

    pub fn history_path(&self) -> PathBuf {
        fake_conversation_history_path(self.path(), &self.card)
    }

    pub fn action(&mut self, action: ConversationAction) {
        self.owner
            .conversation_action(self.root.path(), &self.card, action);
    }

    pub fn inject_start(&mut self, adapter: FakeAdapter) {
        assert!(self.owner.switch_test_adapter.replace(adapter).is_none());
    }

    pub fn inject_inspect_start(&mut self, adapter: FakeAdapter) {
        assert!(self
            .owner
            .conversation_inspect_adapter
            .replace(adapter)
            .is_none());
    }

    pub fn fail_terminal_start(&mut self) {
        self.terminal_failures += 1;
    }

    pub fn change_tail_on_terminal_start(&mut self) {
        self.change_tail_on_start = true;
    }

    pub fn active_writers(&self) -> (bool, bool) {
        (
            self.owner.has_shell_worker(&self.card),
            self.owner.conversation_cards.contains_key(&self.card),
        )
    }

    pub fn disable_conversation_fixtures(&mut self) {
        self.owner.conversation_fixtures = false;
    }

    pub fn set_provider_environment(
        &mut self,
        env: BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    ) {
        self.owner.provider_environment = Some(env);
    }

    pub fn accept_terminal_identity(&mut self, identity: impl Into<String>) {
        self.owner.test_shell_identity = Some(identity.into());
    }

    pub fn start_plain_terminal(&mut self) -> Result<()> {
        launch_fixture_shell(&mut self.owner, self.root.path(), &self.card)
    }

    pub fn take_updates(&mut self) -> Result<Vec<ConversationUpdate>> {
        self.tick()?;
        Ok(self.events.drain(..).collect())
    }

    pub fn terminal_pid(&self) -> Option<u32> {
        self.owner
            .shells
            .get(&self.card)
            .map(|shell| shell.worker.process_id())
    }

    pub fn terminal_starts(&self) -> usize {
        self.terminal_starts
    }

    pub fn worker_command(&self, command: ConversationWorkerCommand) -> Result<()> {
        self.owner
            .conversation_cards
            .get(&self.card)
            .context("The conversation is not running")?
            .worker
            .send_command(command)?;
        Ok(())
    }

    /// A PTY write and even a file produced by a shell command can precede
    /// the shell's next idle marker. Drive the same observer used by the UI.
    pub fn wait_for_terminal_idle(&mut self) -> Result<()> {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            self.tick()?;
            let current = self.owner.terminal_activity(&self.card)?;
            if !current.pending && !current.running {return Ok(());}
            ensure!(Instant::now() < until, "fixture shell did not become idle");
        }
    }

    pub fn terminal_write(&self, bytes: Vec<u8>) -> Result<()> {
        let (reply, result) = mpsc::channel();
        self.owner.send(
            &self.card,
            WorkerCommand::Write {
                bytes,
                origin: crate::session::InputOrigin::User,
                reply,
            },
        )?;
        result.recv_timeout(Duration::from_secs(2))??;
        Ok(())
    }

    pub fn change_kind(&mut self, kind: &str) -> Result<()> {
        self.owner
            .connection
            .execute("UPDATE sessions SET kind=? WHERE id=?", (kind, &self.card))?;
        Ok(())
    }

    pub fn force_conversation_mode(&mut self) -> Result<()> {
        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            ..Default::default()
        }
        .save(self.path(), &self.card)
    }

    pub fn force_conversation_mode_with_identity(
        &mut self,
        identity: impl Into<String>,
    ) -> Result<()> {
        let kind: String = self.owner.connection.query_row(
            "SELECT kind FROM sessions WHERE id=?",
            [&self.card],
            |row| row.get(0),
        )?;
        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            identity: Some(identity.into()),
            fixture_kind: Some(kind),
            ..Default::default()
        }
        .save(self.path(), &self.card)
    }

    pub fn insert_resumable_binding(
        &mut self,
        provider: &str,
        provider_session_id: &str,
    ) -> Result<()> {
        let binding_id = format!("binding-{}", Uuid::new_v4());
        self.owner.connection.execute(
            "INSERT INTO provider_bindings (
                 id, session_id, provider, provider_session_id,
                 resume_state, restore_state, metadata_json,
                 created_at, updated_at, validated_at, invalidated_at
             ) VALUES (?, ?, ?, ?, 'available', 'none', '{}', 2, 2, 2, NULL)",
            (&binding_id, &self.card, provider, provider_session_id),
        )?;
        Ok(())
    }

    pub fn next<T>(&mut self, mut find: impl FnMut(ConversationUpdate) -> Option<T>) -> Result<T> {
        let until = Instant::now() + Duration::from_secs(9);
        loop {
            while let Some(update) = self.events.pop_front() {
                if let Some(value) = find(update) {
                    return Ok(value);
                }
            }
            ensure!(
                Instant::now() < until,
                "Timed out waiting for a switch event"
            );
            self.tick()?;
        }
    }

    fn tick(&mut self) -> Result<()> {
        let root = self.root.path();
        let mut terminals = self.terminal_starts;
        let mut failures = self.terminal_failures;
        let mut change_tail_on_start = self.change_tail_on_start;
        let owner = &mut self.owner;
        owner.advance_conversation_switches(root, |owner, id, _expected| {
            assert!(!owner.conversation_cards.contains_key(id));
            if failures > 0 {
                failures -= 1;
                anyhow::bail!("Injected terminal launch failure");
            }
            let emulate_fixture_relaunch =
                !owner.conversation_fixtures && owner.test_shell_identity.is_some();
            if emulate_fixture_relaunch {
                owner.conversation_fixtures = true;
            }
            let launch_result = launch_fixture_shell(owner, root, id);
            if emulate_fixture_relaunch {
                owner.conversation_fixtures = false;
            }
            launch_result?;
            owner.shells.get_mut(id).unwrap().handoff_settings = self.terminal_readback.clone();
            if std::mem::take(&mut change_tail_on_start) {
                use std::io::Write;
                let path = fake_conversation_history_path(root, id);
                writeln!(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)?,
                    "{{\"type\":\"assistant\",\"message\":{{\"content\":\"changed tail\"}}}}"
                )?;
            }
            terminals += 1;
            Ok(())
        });
        self.terminal_starts = terminals;
        self.terminal_failures = failures;
        self.change_tail_on_start = change_tail_on_start;
        for event in self.owner.poll(Duration::from_millis(6))? {
            if let OwnerEvent::Conversation { card_id, update } = event {
                assert_eq!(card_id, self.card);
                if let ConversationUpdate::Envelope(envelope) = &update
                    && envelope.event == conversation::ConversationEvent::Ready
                {
                    self.identity = Some(envelope.meta.clone());
                }
                self.events.push_back(update);
            }
        }
        let (terminal, conversation) = self.active_writers();
        assert!(
            !(terminal && conversation),
            "Two workers claimed the same card"
        );
        Ok(())
    }

    pub fn identity(&self) -> &conversation::EventMeta {
        self.identity
            .as_ref()
            .expect("the conversation became ready")
    }

    pub fn card(&self) -> &str {
        &self.card
    }

    pub fn switch(&mut self, mode: ConversationMode) -> Result<SwitchOutcome> {
        self.action(ConversationAction::SetMode { mode });
        loop {
            let result = self.next(|update| match update {
                ConversationUpdate::SwitchConfirmation { nonce, .. } => Some(Err(nonce)),
                ConversationUpdate::SwitchFinished(outcome) => Some(Ok(outcome)),
                ConversationUpdate::SwitchFailed(error) => panic!("Switch failed: {error:?}"),
                _ => None,
            })?;
            match result {
                Ok(outcome) => return Ok(outcome),
                Err(nonce) => self.action(ConversationAction::ConfirmSwitch { nonce }),
            }
        }
    }

    pub fn history(&mut self) -> Result<Vec<crate::conversation::history::HistoryItem>> {
        let mut items = vec![];
        let mut from = HistoryOffset::default();
        let mut through = None;
        loop {
            self.action(ConversationAction::ReadHistory {
                from: Some(from),
                through,
                request: None,
            });
            let (page, tail) = self.next(|update| match update {
                ConversationUpdate::History { page, tail } => Some((page, tail)),
                _ => None,
            })?;
            assert!(page.gaps.is_empty(), "{:?}", page.gaps);
            items.extend(page.items);
            if page.next_offset >= tail {
                return Ok(items);
            }
            assert!(page.next_offset > from);
            from = page.next_offset;
            through = Some(tail);
        }
    }
}

fn launch_fixture_shell(owner: &mut ShellOwner, root: &Path, id: &str) -> Result<()> {
    let home = root.join("home");
    let ready = home.join(".test-ready");
    owner.launch(
        SessionOptions {
            session_id: id.to_owned(),
            launch: ShellLaunch {
                profile: LaunchProfile::Shell,
                executable: "/bin/zsh".into(),
                argv: Vec::new(),
                cwd: root.join("workspace"),
                data_root: root.into(),
                inherited_env: BTreeMap::from([
                    ("HOME".into(), home.clone().into_os_string()),
                    ("ZDOTDIR".into(), home.into_os_string()),
                    ("PATH".into(), "/usr/bin:/bin".into()),
                    ("SHELL".into(), "/bin/zsh".into()),
                    ("LANG".into(), "en_US.UTF-8".into()),
                ]),
                env: BTreeMap::new(),
                cols: 80,
                rows: 24,
            },
            terminal: matou_native_terminal::TerminalOptions::new(80, 24, 9, 18),
            journal: matou_native_core::journal::JournalOptions::default(),
            restored_history: Vec::new(),
            screen_recovery: None,
            collect_history: true,
        },
        true,
        "Restored shell",
    )?;
    let pid = owner.shells[id].worker.process_id().to_string();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !std::fs::read_to_string(&ready).is_ok_and(|value| value.trim() == pid) {
        ensure!(Instant::now() < deadline, "fixture terminal did not reach its first prompt");
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}
