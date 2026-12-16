#![cfg(all(unix, feature = "conversation-fake"))]

use std::{
    path::PathBuf,
    process::{Child, ChildStdin, Command as Process, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use matou_native_runtime::{
    conversation::{
        ApprovalDecision, ConversationEvent, EngineState, QuestionAnswer, WorkerCommand,
    },
    host::{Command, Event},
    owner::ConversationMode,
    protocol::{
        ClientMessage, ConversationAction, ConversationUpdate, ServerMessage, VERSION,
        read_messages, write_message,
    },
};
use serde_json::Value;

struct Fixture {
    child: Child,
    stdin: ChildStdin,
    events: mpsc::Receiver<serde_json::Result<ServerMessage>>,
    root: tempfile::TempDir,
    card: String,
}

impl Fixture {
    fn new() -> Result<Self> {
        // Keep the Unix control socket path within sockaddr_un's limit.
        let root = tempfile::Builder::new()
            .prefix(".ui-")
            .tempdir()?;
        let home = root.path().join("home");
        std::fs::create_dir_all(&home)?;
        let identity = root.path().join("identity");
        std::fs::write(
            home.join(".zshrc"),
            "printf '%s\\n%s\\n' \"$MATOU_CONTROL_ENDPOINT\" \"$MATOU_CONTROL_TOKEN\" > \"$MATOU_TEST_IDENTITY\"\n",
        )?;
        let mut child = Process::new(env!("CARGO_BIN_EXE_matou-native-runtime"))
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "en_US.UTF-8")
            .env("MATOU_TEST_IDENTITY", identity)
            .env("CLAUDE_CONFIG_DIR", home.join("absent"))
            .env("MATOU_DISABLE_LIVE_EGRESS", "1")
            .env("MATOU_CONVERSATION_FIXTURES", "1")
            .args(["--shell", "/bin/zsh"])
            .arg("--data-root")
            .arg(root.path().join("d"))
            .arg("--workspace")
            .arg(root.path().join("workspace"))
            .arg("--shell-home")
            .arg(home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().context("child stdin")?;
        let stdout = child.stdout.take().context("child stdout")?;
        let (send, events) = mpsc::channel();
        std::thread::spawn(move || {
            for message in read_messages::<ServerMessage>(stdout) {
                if send.send(message).is_err() {
                    break;
                }
            }
        });
        write_message(
            &mut stdin,
            &ClientMessage::Hello {
                version: VERSION,
                features: Default::default(),
            },
        )?;
        let mut fixture = Self {
            root,
            child,
            stdin,
            events,
            card: String::new(),
        };
        fixture.card = fixture.take(|event| match event {
            Event::Ready { hierarchy, .. } => hierarchy.session.map(|session| session.id),
            _ => None,
        })?;
        Ok(fixture)
    }

    fn send(&mut self, command: Command) -> Result<()> {
        write_message(&mut self.stdin, &ClientMessage::Command(command))
    }

    fn take<T>(&mut self, mut find: impl FnMut(Event) -> Option<T>) -> Result<T> {
        let end = Instant::now() + Duration::from_secs(8);
        loop {
            let message = self
                .events
                .recv_timeout(end.saturating_duration_since(Instant::now()))??;
            if let ServerMessage::Event(event) = message {
                if let Some(value) = find(event) {
                    return Ok(value);
                }
            }
        }
    }

    fn action(&mut self, card_id: &str, action: ConversationAction) -> Result<()> {
        self.send(Command::Conversation {
            card_id: card_id.into(),
            action,
        })
    }

    fn update<T>(
        &mut self,
        card: &str,
        mut find: impl FnMut(ConversationUpdate) -> Option<T>,
    ) -> Result<T> {
        self.take(|event| match event {
            Event::Conversation { card_id, update } if card_id == card => find(update),
            _ => None,
        })
    }

    fn identity(&self) -> Result<(PathBuf, String)> {
        let until = Instant::now() + Duration::from_secs(8);
        let path = self.root.path().join("identity");
        loop {
            if let Ok(identity) = std::fs::read_to_string(&path) {
                let mut lines = identity.lines();
                if let (Some(endpoint), Some(token)) = (lines.next(), lines.next()) {
                    ensure!(
                        !endpoint.is_empty() && !token.is_empty(),
                        "control identity was empty"
                    );
                    return Ok((PathBuf::from(endpoint), token.into()));
                }
            }
            ensure!(
                Instant::now() < until,
                "Shell did not publish its test identity"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.send(Command::Shutdown);
        let until = Instant::now() + Duration::from_secs(2);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn mt(identity: &(PathBuf, String), args: &[&str]) -> Result<(i32, Value)> {
    let output = Process::new(env!("CARGO_BIN_EXE_matou-native-runtime"))
        .arg("--mt")
        .args(args)
        .arg("--json")
        .env_clear()
        .env("MATOU_CONTROL_ENDPOINT", &identity.0)
        .env("MATOU_CONTROL_TOKEN", &identity.1)
        .output()?;
    let status = output.status.code().context("mt terminated")?;
    let body = if status == 0 {
        output.stdout
    } else {
        output.stderr
    };
    let json = serde_json::from_slice(&body)
        .with_context(|| format!("mt {status}: {}", String::from_utf8_lossy(&body)))?;
    Ok((status, json))
}

#[test]
fn mt_stages_the_runtime_editor_draft_and_submits_once_to_the_selected_card() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let caller = fixture.card.clone();
    let identity = fixture.identity()?;
    let (status, created) = mt(
        &identity,
        &[
            "create",
            "session",
            "--canvas",
            "current",
            "--title",
            "Recipient",
        ],
    )?;
    assert_eq!(status, 0, "{created}");
    let card = created["createdRef"]
        .as_str()
        .and_then(|reference| reference.strip_prefix("session:"))
        .with_context(|| format!("created recipient: {created}"))?
        .to_owned();
    ensure!(card != caller, "fixture needs two distinct cards");

    fixture.action(
        &card,
        ConversationAction::ReadHistory {
            from: Default::default(),
            through: None,
            request: None,
        },
    )?;
    fixture.update(&card, |update| match update {
        ConversationUpdate::History { page, .. } => {
            assert!(page.items.is_empty());
            Some(())
        }
        ConversationUpdate::State(_) => panic!("reading a new card's history started an engine"),
        _ => None,
    })?;

    fixture.action(
        &card,
        ConversationAction::SetMode {
            mode: ConversationMode::Conversation,
        },
    )?;
    let mut approval = None;
    let mut question = None;
    fixture.update(&card, |update| match update {
        ConversationUpdate::Envelope(envelope) => {
            match envelope.event {
                ConversationEvent::ApprovalRequested { request_id, .. } => {
                    approval = Some((envelope.meta, request_id))
                }
                ConversationEvent::QuestionRequested { request_id, .. } => {
                    question = Some((envelope.meta, request_id))
                }
                _ => {}
            }
            None
        }
        ConversationUpdate::State(EngineState::Ready { waiting: true, .. }) => Some(()),
        _ => None,
    })?;
    let (_, waiting) = mt(&identity, &["send", &card, "must stay out", "--enter"])?;
    assert_eq!(waiting["code"], "WAITING_FOR_ANSWER");
    let (meta, request_id) = approval.context("demo approval")?;
    fixture.action(
        &card,
        ConversationAction::Worker(WorkerCommand::AnswerApproval {
            meta,
            request_id,
            decision: ApprovalDecision::Allow {
                option_id: "once".into(),
                updated_input: None,
            },
        }),
    )?;
    let (meta, request_id) = question.context("demo question")?;
    fixture.action(
        &card,
        ConversationAction::Worker(WorkerCommand::AnswerQuestion {
            meta,
            request_id,
            answers: vec![
                QuestionAnswer {
                    question_id: "scope".into(),
                    selected_option_ids: vec!["team".into()],
                    free_text: None,
                },
                QuestionAnswer {
                    question_id: "sections".into(),
                    selected_option_ids: vec!["decision".into()],
                    free_text: None,
                },
            ],
        }),
    )?;
    fixture.update(&card, |update| match update {
        ConversationUpdate::State(EngineState::Ready { waiting: false, .. }) => Some(()),
        _ => None,
    })?;

    let (status, receipt) = mt(&identity, &["send", &card, "first"])?;
    assert_eq!(status, 0, "{receipt}");
    assert_eq!(receipt["status"], "Staged");
    let stage = fixture.update(&card, |update| match update {
        ConversationUpdate::Draft(draft) if draft.text == "first" => Some(draft),
        _ => None,
    })?;
    assert_eq!(receipt["draftVersion"], stage.version);

    let (_, conflict) = mt(&identity, &["send", &card, "must stay out", "--enter"])?;
    assert_eq!(conflict["code"], "DRAFT_CONFLICT");
    let (_, stale) = mt(
        &identity,
        &["send", &card, "must stay out", "--generation", "stale"],
    )?;
    assert_eq!(stale["code"], "STALE_GENERATION");
    let (_, wrong_version) = mt(
        &identity,
        &[
            "send",
            &card,
            "must stay out",
            "--replace",
            "--draft-version",
            "0",
        ],
    )?;
    assert_eq!(wrong_version["code"], "DRAFT_VERSION_MISMATCH");

    // A rejected submit must leave the staged version usable by the next append.
    let (_, rejected) = mt(
        &identity,
        &["send", &card, "more\n/compact/permission", "--append", "--enter"],
    )?;
    assert_eq!(rejected["code"], "COMPOSER_INPUT_REJECTED", "{rejected}");

    let version = stage.version.to_string();
    let (_, appended) = mt(
        &identity,
        &[
            "send",
            &card,
            "second",
            "--append",
            "--draft-version",
            &version,
            "--generation",
            &stage.generation,
        ],
    )?;
    assert_eq!(appended["status"], "Staged");
    fixture.update(&card, |update| match update {
        ConversationUpdate::Draft(draft)
            if draft.text.contains("first") && draft.text.contains("second") =>
        {
            Some(())
        }
        _ => None,
    })?;

    let results = std::thread::scope(|scope| {
        let send = || {
            mt(
                &identity,
                &[
                    "send",
                    &card,
                    "replace and submit",
                    "--replace",
                    "--enter",
                    "--delivery-id",
                    "same-operation",
                ],
            )
        };
        let first = scope.spawn(send);
        let second = scope.spawn(send);
        Ok::<_, anyhow::Error>((first.join().unwrap()?, second.join().unwrap()?))
    })?;
    assert_eq!(results.0, results.1);
    assert_eq!(results.0.1["status"], "Delivered");

    let mut cleared = false;
    let mut recorded = false;
    fixture.update(&card, |update| {
        match update {
            ConversationUpdate::Draft(draft) if draft.text.is_empty() => cleared = true,
            ConversationUpdate::Envelope(envelope)
                if matches!(envelope.event, ConversationEvent::MessageDone { ref text, .. }
                    if text == "replace and submit") =>
            {
                recorded = true
            }
            _ => {}
        }
        (cleared && recorded).then_some(())
    })?;
    for method in ["read", "history"] {
        let (status, history) = mt(&identity, &[method, &card])?;
        assert_eq!(status, 0, "{history}");
        let items = history["items"].as_array().context("message history")?;
        assert_eq!(
            items
                .iter()
                .filter(|item| item["payload"] == "replace and submit")
                .count(),
            1
        );
        assert!(items.iter().all(|item| item["payload"] != "must stay out"));
        assert!(items.iter().any(|item| item["kind"] == "approval"
            && item["payload"]["decision"]["Allow"]["option_id"] == "once"));
    }
    let (status, first_page) = mt(&identity, &["history", &card, "--lines", "1"])?;
    assert_eq!(status, 0, "{first_page}");
    let offset = |field: &str| {
        let cursor = &first_page[field];
        format!("{}:{}", cursor["byte"], cursor["block"])
    };
    let (status, next_page) = mt(
        &identity,
        &[
            "history",
            &card,
            "--cursor",
            &offset("nextOffset"),
            "--through",
            &offset("tailOffset"),
        ],
    )?;
    assert_eq!(status, 0, "{next_page}");
    assert_ne!(first_page["items"][0]["id"], next_page["items"][0]["id"]);
    assert_eq!(next_page["tailOffset"], first_page["tailOffset"]);

    fixture.update(&card, |update| {
        matches!(
            update,
            ConversationUpdate::State(EngineState::Ready { idle: true, .. })
        )
        .then_some(())
    })?;

    // Desktop and CLI both use the runtime revision, so committed local
    // editor text prevents a foreign append/replace at an old revision.
    let (status, receipt) = mt(&identity, &["send", &card, "draft after turn"])?;
    assert_eq!(status, 0, "{receipt}");
    let draft = fixture.update(&card, |update| match update {
        ConversationUpdate::Draft(draft) if draft.text == "draft after turn" => Some(draft),
        _ => None,
    })?;
    fixture.action(
        &card,
        ConversationAction::EditDraft {
            view: Default::default(),
            request_id: None,
            edits: None,
            generation: draft.generation.clone(),
            version: draft.version,
            text: "edited on desktop".into(),
            composing: false,
        },
    )?;
    fixture.update(&card, |update| match update {
        ConversationUpdate::DraftEdited {
            draft,
            accepted: true,
            ..
        } if draft.text == "edited on desktop" => Some(()),
        _ => None,
    })?;
    let (_, stale) = mt(
        &identity,
        &[
            "send",
            &card,
            "must stay out",
            "--replace",
            "--draft-version",
            &draft.version.to_string(),
        ],
    )?;
    assert_eq!(stale["code"], "DRAFT_VERSION_MISMATCH");

    fixture.action(
        &card,
        ConversationAction::SetMode {
            mode: ConversationMode::Terminal,
        },
    )?;
    fixture.update(&card, |update| {
        matches!(update, ConversationUpdate::Mode(ConversationMode::Terminal)).then_some(())
    })?;
    let (_, stale) = mt(
        &identity,
        &[
            "send",
            &card,
            "must stay out",
            "--enter",
            "--generation",
            &draft.generation,
        ],
    )?;
    assert_eq!(stale["code"], "STALE_GENERATION");

    fixture.action(
        &card,
        ConversationAction::ReadHistory {
            from: Default::default(),
            through: None,
            request: None,
        },
    )?;
    fixture.update(&card, |update| match update {
        ConversationUpdate::History { page, .. }
            if page
                .items
                .iter()
                .any(|item| item.payload == "replace and submit") =>
        {
            Some(())
        }
        ConversationUpdate::State(_) => panic!("reading history started the worker"),
        _ => None,
    })?;
    let (_, terminal) = mt(&identity, &["read", &caller])?;
    assert!(terminal["text"].is_string());
    assert!(terminal.get("items").is_none());
    Ok(())
}
