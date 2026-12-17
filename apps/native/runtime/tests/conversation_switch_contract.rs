#![cfg(all(unix, feature = "conversation-fake"))]

use anyhow::Result;
use matou_native_runtime::{
    conversation::{ConversationEvent, EngineState},
    owner::ConversationMode::{Conversation, Terminal},
    protocol::{ConversationAction, ConversationUpdate},
};

use anyhow::Context;
use matou_native_runtime::{
    conversation::{EventMeta, history::HistoryPage},
    host::{Command as HostCommand, Event},
    owner::ConversationMode,
    protocol::{ClientMessage, ServerMessage, VERSION, read_messages, write_message},
};
use std::{
    io::Write,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

struct Runtime {
    process: Child,
    input: ChildStdin,
    events: mpsc::Receiver<serde_json::Result<ServerMessage>>,
    card: String,
    _root: tempfile::TempDir,
}

impl Runtime {
    fn new() -> Result<Self> {
        let root = tempfile::Builder::new()
            .prefix(".switch-")
            .tempdir()?;
        let home = root.path().join("home");
        std::fs::create_dir(&home)?;
        let mut process = Command::new(env!("CARGO_BIN_EXE_matou-native-runtime"))
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("CLAUDE_CONFIG_DIR", home.join("absent"))
            .env("MATOU_DISABLE_LIVE_EGRESS", "1")
            .env("MATOU_CONVERSATION_FIXTURES", "1")
            .args(["--shell", "/bin/zsh", "--data-root"])
            .arg(root.path().join("d"))
            .arg("--workspace")
            .arg(root.path().join("workspace"))
            .arg("--shell-home")
            .arg(&home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = process.stdin.take().context("runtime input")?;
        let output = process.stdout.take().context("runtime output")?;
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for event in read_messages::<ServerMessage>(output) {
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        write_message(
            &mut input,
            &ClientMessage::Hello {
                version: VERSION,
                features: Default::default(),
            },
        )?;
        let mut runtime = Self {
            process,
            input,
            events,
            card: String::new(),
            _root: root,
        };
        runtime.card = runtime.event(|event| match event {
            Event::Ready { hierarchy, .. } => hierarchy.session.map(|s| s.id),
            _ => None,
        })?;
        Ok(runtime)
    }

    fn event<T>(&self, mut select: impl FnMut(Event) -> Option<T>) -> Result<T> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let ServerMessage::Event(event) = self
                .events
                .recv_timeout(until.saturating_duration_since(Instant::now()))??
                && let Some(value) = select(event)
            {
                return Ok(value);
            }
        }
    }

    fn action(&mut self, action: ConversationAction) -> Result<()> {
        write_message(
            &mut self.input,
            &ClientMessage::Command(HostCommand::Conversation {
                card_id: self.card.clone(),
                action,
            }),
        )
    }

    fn update<T>(&self, mut select: impl FnMut(ConversationUpdate) -> Option<T>) -> Result<T> {
        self.event(|event| select_update(&self.card, event, &mut select))?
    }

    fn confirmation(&self) -> Result<String> {
        self.update(|update| match update {
            ConversationUpdate::SwitchConfirmation {
                nonce,
                reason: SwitchError::NeedsConfirmation { pending: true, .. },
                ..
            } => Some(nonce),
            _ => None,
        })
    }

    fn confirmation_or_mode(&self, expected: ConversationMode) -> Result<Option<String>> {
        self.update(|update| match update {
            ConversationUpdate::SwitchConfirmation { nonce, .. } => Some(Some(nonce)),
            ConversationUpdate::Mode(mode) if mode == expected => Some(None),
            _ => None,
        })
    }

    fn switch(&mut self, mode: ConversationMode) -> Result<()> {
        self.action(ConversationAction::SetMode { mode })?;
        if let Some(nonce) = self.confirmation_or_mode(mode)? {
            self.action(ConversationAction::ConfirmSwitch { nonce })?;
            self.wait_mode(mode)?;
        }
        Ok(())
    }

    fn ready(&self) -> Result<EventMeta> {
        self.update(|update| match update {
            ConversationUpdate::Envelope(e) if e.event == ConversationEvent::Ready => Some(e.meta),
            _ => None,
        })
    }

    fn wait_for_answer(&self) -> Result<()> {
        self.update(|update| match update {
            ConversationUpdate::State(EngineState::Ready { waiting: true, .. }) => Some(()),
            _ => None,
        })
    }

    fn wait_mode(&self, expected: ConversationMode) -> Result<()> {
        self.update(|update| match update {
            ConversationUpdate::Mode(mode) if mode == expected => Some(()),
            _ => None,
        })
    }

    fn history(&mut self) -> Result<HistoryPage> {
        self.action(ConversationAction::ReadHistory {
            from: None,
            through: None,
            request: None,
        })?;
        self.update(|update| match update {
            ConversationUpdate::History { page, .. } => Some(page),
            _ => None,
        })
    }
}

fn select_update<T>(
    card: &str,
    event: Event,
    mut select: impl FnMut(ConversationUpdate) -> Option<T>,
) -> Option<Result<T>> {
    let Event::Conversation { card_id, update } = event else {
        return None;
    };
    if card_id != card {
        return None;
    }
    match update {
        ConversationUpdate::Error { .. } => Some(Err(anyhow::anyhow!("REQUEST_FAILED"))),
        ConversationUpdate::SwitchFailed(_) => Some(Err(anyhow::anyhow!("SWITCH_FAILED"))),
        _ => select(update).map(Ok),
    }
}

#[test]
fn switch_selection_fails_on_current_card_errors() {
    for (update, category) in [
        (
            ConversationUpdate::Error {
                code: "private-code".into(),
                message: "private-detail".into(),
            },
            "REQUEST_FAILED",
        ),
        (
            ConversationUpdate::SwitchFailed(SwitchError::Unavailable("private-detail".into())),
            "SWITCH_FAILED",
        ),
    ] {
        let event = Event::Conversation {
            card_id: "current".into(),
            update,
        };
        let result = select_update("current", event, |_| None::<()>);
        assert_eq!(result.unwrap().unwrap_err().to_string(), category);
    }
}

#[test]
fn switch_selection_ignores_other_cards_and_unrelated_updates() {
    let pick = |id: &str, update| {
        select_update(
            "current",
            Event::Conversation {
                card_id: id.into(),
                update,
            },
            |update| matches!(update, ConversationUpdate::Mode(Terminal)).then_some(()),
        )
    };
    let error = ConversationUpdate::Error {
        code: String::new(),
        message: String::new(),
    };
    let failed = ConversationUpdate::SwitchFailed(SwitchError::StopUnconfirmed);
    assert!(pick("other", error).is_none());
    assert!(pick("other", failed).is_none());
    assert!(pick("current", ConversationUpdate::Mode(Conversation)).is_none());
    let target = pick("current", ConversationUpdate::Mode(Terminal));
    assert!(matches!(target, Some(Ok(()))));
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = write_message(
            &mut self.input,
            &ClientMessage::Command(HostCommand::Shutdown),
        );
        let _ = self.input.flush();
        let until = Instant::now() + Duration::from_secs(2);
        while matches!(self.process.try_wait(), Ok(None)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[test]
fn waiting_requires_confirmation_cancel_keeps_the_worker_and_history_readable() -> Result<()> {
    let mut runtime = Runtime::new()?;
    runtime.switch(Conversation)?;
    let ready = runtime.update(|update| match update {
        ConversationUpdate::Envelope(e) if e.event == ConversationEvent::Ready => Some(e.meta),
        _ => None,
    })?;
    runtime.update(|update| match update {
        ConversationUpdate::State(EngineState::Ready { waiting: true, .. }) => Some(()),
        _ => None,
    })?;

    runtime.action(ConversationAction::SetMode { mode: Terminal })?;
    let nonce = runtime.confirmation()?;
    runtime.action(ConversationAction::CancelSwitch { nonce })?;
    runtime.action(ConversationAction::Inspect)?;
    runtime.wait_mode(Conversation)?;
    runtime.update(|update| match update {
        ConversationUpdate::State(EngineState::Ready { waiting: true, .. }) => Some(()),
        ConversationUpdate::State(other) => panic!("cancel changed engine state: {other:?}"),
        ConversationUpdate::Envelope(e) if e.event == ConversationEvent::Ready => {
            panic!(
                "cancel started another generation after {ready:?}: {:?}",
                e.meta
            )
        }
        _ => None,
    })?;
    assert!(!runtime.history()?.items.is_empty());
    Ok(())
}

#[test]
fn confirmed_switch_is_single_and_reopens_the_same_fake_session() -> Result<()> {
    let mut runtime = Runtime::new()?;
    runtime.switch(Conversation)?;
    let identity = runtime.ready()?;
    runtime.wait_for_answer()?;

    for _ in 0..3 {
        runtime.action(ConversationAction::SetMode { mode: Terminal })?;
        if let Some(nonce) = runtime.confirmation_or_mode(Terminal)? {
            runtime.action(ConversationAction::ConfirmSwitch {
                nonce: nonce.clone(),
            })?;
            runtime.action(ConversationAction::ConfirmSwitch { nonce })?;
            runtime.wait_mode(Terminal)?;
        }
        runtime.switch(Conversation)?;
        let new = runtime.ready()?;
        assert_eq!(identity.session_id, new.session_id);
        assert_ne!(identity.generation, new.generation);
    }
    Ok(())
}

use matou_native_runtime::{
    conversation::{
        ProviderId,
        fake::FakeAdapter,
        switching::{BackfillStatus, SwitchError},
    },
    owner::switch_fixture::SwitchFixture,
};

fn fixture_failure(fixture: &mut SwitchFixture) -> Result<SwitchError> {
    fixture.next(|update| match update {
        ConversationUpdate::SwitchFailed(error) => Some(error),
        _ => None,
    })
}

fn fixture_approval(fixture: &mut SwitchFixture) -> Result<String> {
    fixture.next(|update| match update {
        ConversationUpdate::SwitchConfirmation { nonce, .. } => Some(nonce),
        _ => None,
    })
}

#[test]
fn background_only_requires_confirmation_and_old_timeout_blocks_target() -> Result<()> {
    use matou_native_runtime::conversation::EventEnvelope;
    let mut fixture = SwitchFixture::new()?;
    let adapter =
        FakeAdapter::scripted(vec![]).switch_fault(false, Duration::from_millis(5200), false);
    let inject = adapter.event_sender();
    fixture.inject_start(adapter);
    fixture.switch(Conversation)?;
    let mut meta = fixture.identity().clone();
    meta.sequence = 90;
    inject.send(EventEnvelope {
        meta,
        event: ConversationEvent::BackgroundTaskStarted {
            task_id: "late-child".into(),
            parent_turn_id: "completed-turn".into(),
        },
    })?;
    fixture.next(|update| match update {
        ConversationUpdate::State(EngineState::Ready {
            root_running: false,
            waiting: false,
            background_tasks: 1,
            ..
        }) => Some(()),
        _ => None,
    })?;

    fixture.action(ConversationAction::SetMode { mode: Terminal });
    let nonce = fixture.next(|update| match update {
        ConversationUpdate::SwitchConfirmation {
            nonce,
            reason:
                SwitchError::NeedsConfirmation {
                    pending: false,
                    running: true,
                },
            ..
        } => Some(nonce),
        _ => None,
    })?;
    fixture.action(ConversationAction::ConfirmSwitch { nonce });
    assert_eq!(fixture_failure(&mut fixture)?, SwitchError::StopUnconfirmed);
    fixture.action(ConversationAction::SetMode { mode: Terminal });
    let _ = fixture.history()?;
    assert_eq!(fixture.terminal_starts(), 0);
    assert_eq!(fixture.active_writers(), (false, true));
    std::thread::sleep(Duration::from_millis(240));
    fixture.action(ConversationAction::RetrySwitchCleanup);
    assert!(matches!(
        fixture_failure(&mut fixture)?,
        SwitchError::RolledBack { stopped_tasks: true, .. }
    ));
    assert_eq!(fixture.terminal_starts(), 0);
    assert_eq!(fixture.active_writers(), (false, true));
    Ok(())
}

#[test]
fn recovery_history_and_inspect_prefer_the_newer_live_draft_in_the_same_generation() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.switch(Conversation)?;
    fixture.action(ConversationAction::Inspect);
    let saved = fixture.next(|update| match update {
        ConversationUpdate::Draft(draft) => Some(draft),
        _ => None,
    })?;
    fixture.action(ConversationAction::EditDraft {
        view: Default::default(),
        request_id: None,
        edits: None,
        generation: saved.generation.clone(),
        version: saved.version,
        text: "latest typing".into(),
        composing: false,
    });
    let live = fixture.next(|update| match update {
        ConversationUpdate::DraftEdited {
            accepted: true,
            draft,
            ..
        } => Some(draft),
        _ => None,
    })?;
    let path = fixture
        .history_path()
        .with_extension("")
        .with_extension("json");
    let mut record: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
    record["switch_failure"] = serde_json::to_value(SwitchError::StopUnconfirmed)?;
    record["draft"] = serde_json::to_value(saved)?;
    std::fs::write(path, serde_json::to_vec(&record)?)?;
    for action in [
        ConversationAction::ReadHistory {
            from: None,
            through: None,
            request: None,
        },
        ConversationAction::Inspect,
    ] {
        fixture.action(action);
        let received = fixture.next(|update| match update {
            ConversationUpdate::Draft(draft) => Some(draft),
            _ => None,
        })?;
        assert_eq!(received.version, live.version);
        assert_eq!(received.text, live.text);
    }
    Ok(())
}

#[test]
fn wrong_target_identity_and_failed_cleanup_never_reopen_the_pty() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.switch(Conversation)?;
    let identity = fixture.identity().session_id.clone();
    fixture.switch(Terminal)?;
    fixture.terminal_write(b"sleep 20\r".to_vec())?;
    fixture.inject_start(
        FakeAdapter::bound(ProviderId::Codex, fixture.card().into(), identity).switch_fault(
            true,
            Duration::ZERO,
            true,
        ),
    );
    fixture.action(ConversationAction::SetMode { mode: Conversation });
    let nonce = fixture_approval(&mut fixture)?;
    fixture.action(ConversationAction::ConfirmSwitch { nonce });
    assert_eq!(fixture_failure(&mut fixture)?, SwitchError::StopUnconfirmed);
    assert!(!fixture.history()?.is_empty());
    assert_eq!(fixture.terminal_starts(), 1);
    assert_eq!(fixture.active_writers(), (false, true));
    fixture.action(ConversationAction::RetrySwitchCleanup);
    assert_eq!(fixture_failure(&mut fixture)?, SwitchError::StopUnconfirmed);
    assert_eq!(fixture.terminal_starts(), 1);
    Ok(())
}

#[test]
fn wrong_target_identity_with_clean_exit_and_failed_rollback_leaves_read_only_history() -> Result<()>
{
    let mut fixture = SwitchFixture::new()?;
    fixture.switch(Conversation)?;
    let identity = fixture.identity().session_id.clone();
    fixture.action(ConversationAction::Inspect);
    let draft = fixture.next(|update| match update {
        ConversationUpdate::Draft(draft) => Some(draft),
        _ => None,
    })?;
    fixture.action(ConversationAction::EditDraft {
        view: Default::default(),
        request_id: None,
        edits: None,
        generation: draft.generation,
        version: draft.version,
        text: "still unsent".into(),
        composing: false,
    });
    fixture.next(|update| match update {
        ConversationUpdate::DraftEdited { accepted: true, .. } => Some(()),
        _ => None,
    })?;
    fixture.switch(Terminal)?;
    fixture.terminal_write(b"sleep 20\r".to_vec())?;
    fixture.inject_start(
        FakeAdapter::bound(ProviderId::Codex, fixture.card().into(), identity).switch_fault(
            true,
            Duration::ZERO,
            false,
        ),
    );
    fixture.fail_terminal_start();
    fixture.action(ConversationAction::SetMode { mode: Conversation });
    let nonce = fixture_approval(&mut fixture)?;
    fixture.action(ConversationAction::ConfirmSwitch { nonce });
    assert!(matches!(
        fixture_failure(&mut fixture)?,
        SwitchError::RecoveryFailed { old_engine, new_engine }
            if old_engine.contains("terminal launch failure") && new_engine.contains("different card or session")
    ));
    assert!(!fixture.history()?.is_empty());
    let draft = fixture.next(|update| match update {
        ConversationUpdate::Draft(draft) => Some(draft),
        _ => None,
    })?;
    assert_eq!(draft.text, "still unsent");
    fixture.action(ConversationAction::Inspect);
    assert!(matches!(
        fixture_failure(&mut fixture)?,
        SwitchError::RecoveryFailed { .. }
    ));
    assert_eq!(fixture.active_writers(), (false, false));
    assert_eq!(fixture.terminal_starts(), 1);
    Ok(())
}

#[test]
fn incomplete_save_blocks_launch_but_backfill_failure_keeps_the_target_live() -> Result<()> {
    let mut broken = SwitchFixture::new()?;
    broken.switch(Conversation)?;
    use std::fs::OpenOptions;
    OpenOptions::new()
        .append(true)
        .open(broken.history_path())?
        .write_all(b"{")?;
    broken.action(ConversationAction::SetMode { mode: Terminal });
    let nonce = fixture_approval(&mut broken)?;
    broken.action(ConversationAction::ConfirmSwitch { nonce });
    assert!(matches!(
        fixture_failure(&mut broken)?,
        SwitchError::RecoveryFailed { new_engine, .. } if new_engine.contains("incomplete record")
    ));
    assert_eq!(broken.active_writers(), (false, false));
    assert!(!broken.history()?.is_empty());

    let mut fixture = SwitchFixture::new()?;
    fixture.switch(Conversation)?;
    OpenOptions::new()
        .append(true)
        .open(fixture.history_path())?
        .write_all(b"{bad json}\n")?;
    let outcome = fixture.switch(Terminal)?;
    println!("partial backfill: {outcome:?}");
    assert_eq!(outcome.backfill, BackfillStatus::HistoryAvailable);
    assert_eq!(fixture.active_writers(), (true, false));
    fixture.action(ConversationAction::ReadHistory {
        from: None,
        through: None,
        request: None,
    });
    fixture.next(|update| match update {
        ConversationUpdate::History { page, .. } => {
            assert!(!page.items.is_empty());
            assert!(!page.gaps.is_empty());
            Some(())
        }
        _ => None,
    })?;
    assert_eq!(fixture.active_writers(), (true, false));
    Ok(())
}

#[test]
fn unsupported_provider_is_refused_before_the_existing_terminal_stops() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.switch(Conversation)?;
    fixture.switch(Terminal)?;
    let terminal = fixture.terminal_pid().context("missing terminal")?;
    fixture.change_kind("dsh")?;
    fixture.action(ConversationAction::SetMode { mode: Conversation });
    assert!(matches!(
        fixture_failure(&mut fixture)?,
        SwitchError::Unavailable(_)
    ));
    assert_eq!(fixture.active_writers(), (true, false));
    assert_eq!(fixture.terminal_pid(), Some(terminal));
    Ok(())
}

#[test]
fn provider_cards_select_their_fixture_and_round_trip_with_the_same_identity() -> Result<()> {
    for (kind, provider) in [
        ("claude-code", ProviderId::Claude),
        ("codex", ProviderId::Codex),
        ("antigravity", ProviderId::Antigravity),
        ("dsh", ProviderId::Dsh),
    ] {
        let mut fixture = SwitchFixture::new()?;
        fixture.change_kind(kind)?;
        fixture.switch(Conversation)?;
        let identity = fixture.identity().clone();
        assert_eq!(identity.provider, provider);
        assert_eq!(identity.card_id, fixture.card());
        assert!(!identity.session_id.is_empty());
        fixture.switch(Terminal)?;
        assert_eq!(fixture.active_writers(), (true, false));
        fixture.switch(Conversation)?;
        let resumed = fixture.identity();
        assert_eq!(resumed.provider, provider);
        assert_eq!(resumed.session_id, identity.session_id);
        assert_ne!(resumed.generation, identity.generation);
    }
    Ok(())
}

#[test]
fn switch_back_without_a_saved_identity_starts_a_terminal() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.change_kind("claude-code")?;
    fixture.force_conversation_mode()?;

    let outcome = fixture.switch(Terminal)?;
    assert_eq!(outcome.mode, Terminal);
    assert_eq!(outcome.backfill, BackfillStatus::NotNeeded);
    assert_eq!(fixture.active_writers(), (true, false));
    println!("no saved identity: {outcome:?}, one terminal writer");
    Ok(())
}

#[test]
fn switch_back_with_no_new_history_resumes_twice_without_a_warning() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.inject_start(FakeAdapter::scripted(Vec::new()));
    fixture.switch(Conversation)?;
    let identity = fixture.identity().session_id.clone();
    fixture.accept_terminal_identity(identity.clone());

    for visit in 1..=2 {
        let outcome = fixture.switch(Terminal)?;
        println!("resumed visit {visit}: {outcome:?}");
        assert_eq!(outcome.backfill, BackfillStatus::NotNeeded);
        assert_eq!(fixture.active_writers(), (true, false));
        fixture.action(ConversationAction::Inspect);
        assert!(!fixture.take_updates()?.iter().any(|update| matches!(
            update,
            ConversationUpdate::SwitchFinished(outcome)
                if outcome.backfill == BackfillStatus::HistoryAvailable
        )));
        fixture.switch(Conversation)?;
        assert_eq!(fixture.identity().session_id, identity);
    }
    Ok(())
}

#[test]
fn provider_mismatch_is_refused_and_real_terminal_restore_keeps_history_in_conversation_view()
-> Result<()> {
    let mut production = SwitchFixture::new()?;
    production.disable_conversation_fixtures();
    production.change_kind("codex")?;
    let error = production.start_plain_terminal().unwrap_err();
    assert!(error.to_string().contains("launch profile differs"));
    assert_eq!(production.active_writers(), (false, false));

    let mut fixture = SwitchFixture::new()?;
    fixture.change_kind("codex")?;
    fixture.switch(Conversation)?;
    let original = fixture.identity().clone();
    fixture.accept_terminal_identity(original.session_id.clone());
    fixture.insert_resumable_binding("codex", &original.session_id)?;
    fixture.disable_conversation_fixtures();
    std::fs::remove_file(fixture.history_path())?;
    let outcome = fixture.switch(Terminal)?;
    assert_eq!(outcome.mode, Terminal);
    println!("resumed provider without terminal backfill: {outcome:?}");
    assert_eq!(outcome.backfill, BackfillStatus::NotNeeded);
    assert_eq!(fixture.active_writers(), (true, false));

    let mut fixture = SwitchFixture::new()?;
    fixture.change_kind("codex")?;
    fixture.switch(Conversation)?;
    fixture.switch(Terminal)?;
    fixture.change_kind("antigravity")?;
    fixture.action(ConversationAction::SetMode { mode: Conversation });
    assert!(matches!(
        fixture_failure(&mut fixture)?,
        SwitchError::Unavailable(reason) if reason.contains("does not match")
    ));
    assert_eq!(fixture.active_writers(), (true, false));
    assert_eq!(fixture.identity().provider, original.provider);
    Ok(())
}

#[test]
fn an_already_stopped_source_can_reopen_without_a_new_confirmation() -> Result<()> {
    use matou_native_runtime::conversation::WorkerCommand;
    let mut fixture = SwitchFixture::new()?;
    fixture.inject_start(FakeAdapter::scripted(Vec::new()));
    fixture.switch(Conversation)?;
    let id = fixture.identity().session_id.clone();
    fixture.action(ConversationAction::Worker(WorkerCommand::Stop));
    fixture.next(|update| match update {
        ConversationUpdate::State(EngineState::Stopped) => Some(()),
        _ => None,
    })?;
    let switched = fixture.switch(Terminal)?;
    assert!(!switched.stopped_tasks);
    assert_eq!(fixture.active_writers(), (true, false));
    fixture.switch(Conversation)?;
    assert_eq!(fixture.identity().session_id, id);
    Ok(())
}

#[test]
fn three_round_trips_each_append_one_turn_on_both_sides() -> Result<()> {
    use matou_native_runtime::conversation::{SendInput, SendIntent, TurnEndReason, WorkerCommand};
    use serde_json::json;
    let mut fixture = SwitchFixture::new()?;
    fixture.inject_start(FakeAdapter::scripted(Vec::new()));
    fixture.switch(Conversation)?;
    let id = fixture.identity().session_id.clone();
    for index in 0..3 {
        let text = format!("conversation continuation {index}");
        fixture.worker_command(WorkerCommand::Send(SendInput {
            text,
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        }))?;
        fixture.next(|update| match update {
            ConversationUpdate::Envelope(e)
                if matches!(
                    e.event,
                    ConversationEvent::TurnEnded {
                        reason: TurnEndReason::Completed,
                        ..
                    }
                ) =>
            {
                Some(())
            }
            _ => None,
        })?;
        let outcome = fixture.switch(Terminal)?;
        println!(
            "complete history writeback on visit {}: {outcome:?}",
            index + 1
        );
        assert_eq!(outcome.backfill, BackfillStatus::Applied);
        let terminal_text = format!("terminal continuation {index}");
        let record = json!({
            "type": "assistant",
            "message": { "content": terminal_text },
        });
        let quoted = |value: &str| format!("'{}'", value.replace(char::from(39), "'\\''"));
        let command = format!(
            "test \"$MATOU_FAKE_SESSION_ID\" = {} && printf '%s\\n' {} >> {}\r",
            quoted(&id),
            quoted(&record.to_string()),
            quoted(&fixture.history_path().to_string_lossy()),
        );
        fixture.terminal_write(command.into_bytes())?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while !std::fs::read_to_string(fixture.history_path())?.contains(&terminal_text) {
            anyhow::ensure!(
                Instant::now() < deadline,
                "Terminal did not use the saved identity"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        fixture.wait_for_terminal_idle()?;
        fixture.switch(Conversation)?;
        assert_eq!(fixture.identity().session_id, id);
    }
    assert_eq!(fixture.terminal_starts(), 3);
    let items = fixture.history()?;
    for index in 0..3 {
        for mode in ["conversation", "terminal"] {
            let text = format!("{mode} continuation {index}");
            assert_eq!(items.iter().filter(|item| item.payload == text).count(), 1);
        }
    }
    println!("switch trace: 3 round trips, 6 exactly-once turns, one bound session");
    Ok(())
}

#[test]
fn a_question_without_a_root_turn_still_requires_approval_to_stop() -> Result<()> {
    use matou_native_runtime::conversation::Question;
    let mut fixture = SwitchFixture::new()?;
    fixture.inject_start(FakeAdapter::scripted(vec![
        ConversationEvent::QuestionRequested {
            tool_id: None,
            cancel_supported: true,
            request_id: "which-report".into(),
            questions: vec![Question {
                header: None,
                id: "scope".into(),
                prompt: "Which section?".into(),
                options: vec![],
                multiple: false,
                allow_free_text: true,
                required: true,
            }],
        },
    ]));
    fixture.switch(Conversation)?;
    fixture.action(ConversationAction::SetMode { mode: Terminal });
    let nonce = fixture.next(|update| match update {
        ConversationUpdate::SwitchConfirmation {
            nonce,
            reason:
                SwitchError::NeedsConfirmation {
                    pending: true,
                    running: false,
                },
            ..
        } => Some(nonce),
        _ => None,
    })?;
    fixture.action(ConversationAction::CancelSwitch { nonce });
    assert_eq!(fixture.active_writers(), (false, true));
    assert_eq!(fixture.terminal_starts(), 0);
    Ok(())
}

#[test]
fn changed_tail_after_target_start_rejects_the_handoff_and_keeps_history() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.switch(Conversation)?;
    fixture.change_tail_on_terminal_start();
    fixture.action(ConversationAction::SetMode { mode: Terminal });
    let nonce = fixture_approval(&mut fixture)?;
    fixture.action(ConversationAction::ConfirmSwitch { nonce });
    assert!(matches!(
        fixture_failure(&mut fixture)?,
        SwitchError::RecoveryFailed { old_engine, new_engine }
            if old_engine.contains("saved transcript tail") && new_engine.contains("saved transcript tail")
    ));
    assert_eq!(fixture.active_writers(), (false, false));
    assert!(
        fixture
            .history()?
            .iter()
            .any(|item| item.payload == "changed tail")
    );
    Ok(())
}

#[test]
fn fake_provider_cli_round_trips_echo_one_continuation_with_the_same_id() -> Result<()> {
    let fixture_root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/terminal_relaunch");
    for (provider, script, args, session_id) in [
        (
            "claude",
            "claude.sh",
            vec!["--resume", "claude-session"],
            "claude-session",
        ),
        (
            "codex",
            "codex.sh",
            vec!["resume", "01a1ddc1-88fd-7fc1-8c66-ab8d38719da8"],
            "01a1ddc1-88fd-7fc1-8c66-ab8d38719da8",
        ),
        (
            "antigravity",
            "agy.sh",
            vec!["--conversation", "agy-session"],
            "agy-session",
        ),
    ] {
        let mut observed = Vec::new();
        for index in 0..3 {
            let mut child = Command::new(fixture_root.join(script))
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()?;
            writeln!(
                child.stdin.take().context("fixture stdin")?,
                "continuation-{index}"
            )?;
            let output = child.wait_with_output()?;
            anyhow::ensure!(output.status.success(), "{provider} fake CLI failed");
            let text = String::from_utf8(output.stdout)?;
            anyhow::ensure!(
                text.matches(&format!(
                    "MATOU_FAKE_RELAUNCH provider={provider} session_id={session_id}"
                ))
                .count()
                    == 1,
                "{provider} fake CLI did not echo its resume identity"
            );
            anyhow::ensure!(
                text.contains(&format!("MATOU_FAKE_INPUT continuation-{index}")),
                "{provider} fake CLI missed continuation {index}"
            );
            observed.push(text);
        }
        assert_eq!(
            observed.len(),
            3,
            "{provider} did not complete three round trips"
        );
    }
    Ok(())
}

#[test]
fn restart_with_interrupted_switching_record_relaunches_terminal_ready_for_input() -> Result<()>
{
    let root = tempfile::Builder::new()
        .prefix(".switch-restart-")
        .tempdir()?;
    let home = root.path().join("home");
    std::fs::create_dir(&home)?;
    let data_root = root.path().join("d");
    let workspace = root.path().join("workspace");

    let spawn_runtime = || -> Result<(Child, ChildStdin, mpsc::Receiver<serde_json::Result<ServerMessage>>, String)> {
        let mut process = Command::new(env!("CARGO_BIN_EXE_matou-native-runtime"))
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("CLAUDE_CONFIG_DIR", home.join("absent"))
            .env("MATOU_DISABLE_LIVE_EGRESS", "1")
            .env("MATOU_CONVERSATION_FIXTURES", "1")
            .args(["--shell", "/bin/zsh", "--data-root"])
            .arg(&data_root)
            .arg("--workspace")
            .arg(&workspace)
            .arg("--shell-home")
            .arg(&home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut input = process.stdin.take().context("runtime input")?;
        let output = process.stdout.take().context("runtime output")?;
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for event in read_messages::<ServerMessage>(output) {
                if tx.send(event).is_err() {
                    break;
                }
            }
        });
        write_message(
            &mut input,
            &ClientMessage::Hello {
                version: VERSION,
                features: Default::default(),
            },
        )?;
        let deadline = Instant::now() + Duration::from_secs(10);
        let card = loop {
            if let ServerMessage::Event(Event::Ready { hierarchy, .. }) =
                events.recv_timeout(deadline.saturating_duration_since(Instant::now()))??
                && let Some(session) = hierarchy.session
            {
                break session.id;
            }
        };
        Ok((process, input, events, card))
    };

    let stop_runtime = |mut process: Child, mut input: ChildStdin| {
        let _ = write_message(&mut input, &ClientMessage::Command(HostCommand::Shutdown));
        let _ = input.flush();
        let until = Instant::now() + Duration::from_secs(3);
        while matches!(process.try_wait(), Ok(None)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = process.kill();
        let _ = process.wait();
    };

    // First run bootstraps the workspace and gives us the card ID.
    let (process, input, _events, card) = spawn_runtime()?;
    stop_runtime(process, input);

    // Simulate a process exit/crash that left switching=true on disk.
    let encoded: String = card.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
    let mode_dir = data_root.join("conversation-modes");
    std::fs::create_dir_all(&mode_dir)?;
    std::fs::write(
        mode_dir.join(format!("{encoded}.json")),
        r#"{"conversation_mode":"terminal","switching":true}"#,
    )?;

    // Second run must recover the stale switching=true record and relaunch the terminal.
    let (process, mut input, events, restarted_card) = spawn_runtime()?;
    assert_eq!(restarted_card, card);
    let mut saw_frame = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while !saw_frame {
        if let ServerMessage::Event(Event::Frame { session_id, .. }) =
            events.recv_timeout(deadline.saturating_duration_since(Instant::now()))??
            && session_id == card
        {
            saw_frame = true;
        }
    }
    assert!(
        saw_frame,
        "recovered terminal must produce frames instead of hanging"
    );

    write_message(
        &mut input,
        &ClientMessage::Command(HostCommand::Conversation {
            card_id: card.clone(),
            action: ConversationAction::Inspect,
        }),
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_terminal_mode = false;
    let mut saw_terminal_switch_failed = false;
    while !saw_terminal_mode {
        if let ServerMessage::Event(Event::Conversation { card_id, update }) =
            events.recv_timeout(deadline.saturating_duration_since(Instant::now()))??
            && card_id == card
        {
            match update {
                ConversationUpdate::Mode(Terminal) => saw_terminal_mode = true,
                ConversationUpdate::SwitchFailed(_) => saw_terminal_switch_failed = true,
                _ => {}
            }
        }
    }
    let drain_deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < drain_deadline {
        match events.recv_timeout(drain_deadline.saturating_duration_since(Instant::now())) {
            Ok(message) => {
                if let ServerMessage::Event(Event::Conversation { card_id, update }) = message?
                    && card_id == card
                    && matches!(update, ConversationUpdate::SwitchFailed(_))
                {
                    saw_terminal_switch_failed = true;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => break,
            Err(error) => return Err(error.into()),
        }
    }
    assert!(saw_terminal_mode);
    assert!(
        !saw_terminal_switch_failed,
        "terminal recovery must not emit SwitchFailed"
    );

    let persisted: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(
        mode_dir.join(format!("{encoded}.json")),
    )?)?;
    assert!(
        persisted.get("switch_failure").is_none(),
        "terminal recovery must clear switch_failure"
    );
    assert_ne!(
        persisted.get("switching").and_then(serde_json::Value::as_bool),
        Some(true),
        "terminal recovery must clear switching"
    );
    stop_runtime(process, input);

    // Also verify Conversation-mode interrupted switching record recovers to an
    // actionable SwitchStopUnconfirmed state and resumes on RetrySwitchCleanup.
    std::fs::write(
        mode_dir.join(format!("{encoded}.json")),
        r#"{"conversation_mode":"conversation","switching":true,"draft":{"generation":"g","version":1,"text":"kept draft"}}"#,
    )?;
    let (process, mut input, events, restarted_card) = spawn_runtime()?;
    assert_eq!(restarted_card, card);
    write_message(
        &mut input,
        &ClientMessage::Command(HostCommand::Conversation {
            card_id: card.clone(),
            action: ConversationAction::Inspect,
        }),
    )?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_conv_mode = false;
    let mut saw_conv_unconfirmed = false;
    while !(saw_conv_mode && saw_conv_unconfirmed) {
        if let ServerMessage::Event(Event::Conversation { card_id, update }) =
            events.recv_timeout(deadline.saturating_duration_since(Instant::now()))??
            && card_id == card
        {
            match update {
                ConversationUpdate::Mode(Conversation) => saw_conv_mode = true,
                ConversationUpdate::SwitchFailed(SwitchError::StopUnconfirmed) => {
                    saw_conv_unconfirmed = true;
                }
                _ => {}
            }
        }
    }

    write_message(
        &mut input,
        &ClientMessage::Command(HostCommand::Conversation {
            card_id: card.clone(),
            action: ConversationAction::RetrySwitchCleanup,
        }),
    )?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_conv_finished = false;
    let mut saw_conv_ready = false;
    while !(saw_conv_finished && saw_conv_ready) {
        if let ServerMessage::Event(Event::Conversation { card_id, update }) =
            events.recv_timeout(deadline.saturating_duration_since(Instant::now()))??
            && card_id == card
        {
            match update {
                ConversationUpdate::SwitchFinished(outcome) if outcome.mode == Conversation => {
                    saw_conv_finished = true;
                }
                ConversationUpdate::Envelope(e) if e.event == ConversationEvent::Ready => {
                    saw_conv_ready = true;
                }
                _ => {}
            }
        }
    }
    stop_runtime(process, input);
    Ok(())
}

#[test]
fn dsh_switch_to_terminal_uses_resumable_binding_over_stale_record_identity() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.change_kind("dsh")?;
    fixture.force_conversation_mode_with_identity("stale")?;
    fixture.insert_resumable_binding("dsh", "current")?;
    fixture.accept_terminal_identity("current");

    let outcome = fixture.switch(Terminal)?;
    assert_eq!(outcome.mode, Terminal);
    assert_eq!(fixture.active_writers(), (true, false));
    Ok(())
}

#[test]
fn dsh_switch_to_terminal_identity_timeout_stops_terminal_and_rolls_back_cleanly() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.change_kind("dsh")?;
    fixture.force_conversation_mode_with_identity("stale")?;
    fixture.insert_resumable_binding("dsh", "current")?;
    fixture.accept_terminal_identity("different");

    fixture.action(ConversationAction::SetMode { mode: Terminal });
    let error = fixture_failure(&mut fixture)?;
    assert!(
        matches!(
            &error,
            SwitchError::RolledBack { new_engine, stopped_tasks: false }
                if new_engine.contains("confirm the saved session identity")
        ),
        "expected RolledBack with identity timeout reason, got {error:?}"
    );
    assert_eq!(fixture.active_writers(), (false, true));
    assert_eq!(fixture.terminal_pid(), None);

    fixture.action(ConversationAction::Inspect);
    let updates = fixture.take_updates()?;
    assert!(
        updates
            .iter()
            .any(|update| matches!(update, ConversationUpdate::State(EngineState::Ready { .. }))),
        "expected rolled-back conversation card to remain ready, got {updates:?}"
    );
    assert!(
        !updates
            .iter()
            .any(|update| matches!(update, ConversationUpdate::SwitchFailed(_))),
        "expected no persisted SwitchFailed after rollback, got {updates:?}"
    );
    Ok(())
}
