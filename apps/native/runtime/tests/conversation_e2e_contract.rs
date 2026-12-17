#![cfg(all(unix, feature = "conversation-fake"))]

use std::{
    fs::{self, OpenOptions},
    io::Write,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

use anyhow::{Result, ensure};
use matou_native_core::journal::{Frame, for_each_frame};
use matou_native_runtime::{
    conversation::{
        ApprovalDecision, ApprovalOption, ApprovalOptionKind, ConversationEvent, EngineState,
        EventEnvelope, EventMeta, MessageRole, Question, QuestionAnswer, SendInput, SendIntent,
        ToolStatus, TurnEndReason, WorkerCommand,
        fake::FakeAdapter,
        history::{HistoryItemKind, HistoryResult, ReplayPosition, ReplayRequest, ReplayScope},
    },
    owner::{
        ConversationMode::{Conversation, Terminal},
        switch_fixture::SwitchFixture,
    },
    protocol::{ConversationAction, ConversationDraft, ConversationUpdate},
};
use serde_json::json;

const GOAL: &str = "只产出报告，保留原文件，结束时交代子任务结论。";
const CHANGE: &str = "报告只写风险和待办。";
const SUPPLEMENT: &str = "当前回合补充：待办注明负责人。";
const REPORT: &str = "风险：资料缺少核验。待办：项目负责人补齐。后台核验完成。";

struct Script {
    inject: Sender<EventEnvelope>,
    meta: EventMeta,
}

impl Script {
    fn emit(&mut self, event: ConversationEvent) -> Result<EventMeta> {
        self.meta.sequence += 1;
        self.inject.send(EventEnvelope {
            meta: self.meta.clone(),
            event,
        })?;
        Ok(self.meta.clone())
    }

    fn message(&mut self, id: &str, role: MessageRole, text: &str) -> Result<()> {
        self.emit(ConversationEvent::MessageDone {
            turn_id: "long-run".into(),
            item_id: id.into(),
            role,
            text: text.into(),
        })?;
        Ok(())
    }
}

fn wait_state(fixture: &mut SwitchFixture, state: impl Fn(EngineState) -> bool) -> Result<()> {
    fixture.next(|update| match update {
        ConversationUpdate::State(current) if state(current) => Some(()),
        _ => None,
    })
}

fn request(fixture: &mut SwitchFixture, script: &mut Script, id: &str, allow: bool) -> Result<()> {
    let meta = script.emit(ConversationEvent::ApprovalRequested {
        tool_id: None,
        request_id: id.into(),
        tool: if allow {
            "Read original"
        } else {
            "Overwrite original"
        }
        .into(),
        input: json!({"file": "original.txt"}),
        options: [
            ("allow", ApprovalOptionKind::Allow),
            ("deny", ApprovalOptionKind::Deny),
        ]
        .into_iter()
        .map(|(id, kind)| ApprovalOption {
            id: id.into(),
            label: id.into(),
            kind,
        })
        .collect(),
        supports_updated_input: false,
    })?;
    fixture.next(|update| match update {
        ConversationUpdate::Envelope(e) if e.meta == meta => Some(()),
        _ => None,
    })?;
    let decision = if allow {
        ApprovalDecision::Allow {
            option_id: "allow".into(),
            updated_input: None,
        }
    } else {
        ApprovalDecision::Deny {
            option_id: Some("deny".into()),
            message: None,
        }
    };
    fixture.action(ConversationAction::Worker(WorkerCommand::AnswerApproval {
        meta: meta.clone(),
        request_id: id.into(),
        decision: decision.clone(),
    }));
    fixture.next(|update| match update {
        ConversationUpdate::Envelope(e)
            if e.meta == meta && matches!(e.event, ConversationEvent::RequestResolved { .. }) =>
        {
            Some(())
        }
        _ => None,
    })?;
    // Simulate a retried click from a reconnecting UI. The fake tabulates every
    // adapter write, so the test can catch duplicate deliveries.
    fixture.action(ConversationAction::Worker(WorkerCommand::AnswerApproval {
        meta,
        request_id: id.into(),
        decision,
    }));
    Ok(())
}

fn write_bound_terminal_turn(fixture: &mut SwitchFixture, number: usize) -> Result<()> {
    let report = fixture.path().join(format!("terminal-{number}"));
    let ready = fixture.identity().session_id.clone();
    let json = json!({"type": "assistant", "uuid": format!("terminal-{number}"),
        "message": {"content": format!("终端续写 {number}")}});
    let command = format!(
        "printf '%s' \"$MATOU_FAKE_SESSION_ID\" > '{}'; printf '%s\\n' '{}' >> '{}'\r",
        report.display(),
        json,
        fixture.history_path().display(),
    );
    fixture.terminal_write(command.into_bytes())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if fs::read_to_string(fixture.history_path())?.contains(&format!("终端续写 {number}")) {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "The isolated terminal did not write its test turn"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fs::read_to_string(report)?, ready);
    // A file write can finish before the PTY acknowledges the next prompt.
    // Wait for the same idle state the user sees before switching back.
    fixture.wait_for_terminal_idle()
}

fn count_terminal_backfill(fixture: &SwitchFixture, text: &str) -> Result<usize> {
    let mut matches = 0;
    for_each_frame(fixture.path(), fixture.card(), 1, None, |record| {
        if let Frame::Output { data, .. } = record.frame {
            matches += data
                .windows(text.len())
                .filter(|window| *window == text.as_bytes())
                .count();
        }
        Ok(())
    })?;
    Ok(matches)
}

#[test]
fn reports_retain_original_constraints_across_compaction_reconnect_and_two_mode_round_trips()
-> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    let original = fixture.path().join("original.txt");
    let effect = fixture.path().join("approved-effect");
    fs::write(&original, "原文件一字不动\n")?;
    let before = fs::read(&original)?;

    let adapter = FakeAdapter::scripted(Vec::new());
    let calls = adapter.calls();
    let inject = adapter.event_sender();
    fixture.inject_start(adapter);
    fixture.switch(Conversation)?;
    let identity = fixture.identity().clone();
    let mut script = Script {
        inject,
        meta: EventMeta {
            sequence: 100,
            ..identity.clone()
        },
    };

    script.emit(ConversationEvent::TurnStarted {
        turn_id: "long-run".into(),
    })?;
    script.message("first-constraint", MessageRole::User, GOAL)?;
    request(&mut fixture, &mut script, "read-approved", true)?;
    request(&mut fixture, &mut script, "write-denied", false)?;
    let decisions = calls.lock().unwrap().approvals.clone();
    assert_eq!(decisions.len(), 2);
    for (_, request_id, decision) in decisions {
        if request_id == "read-approved" && matches!(decision, ApprovalDecision::Allow { .. }) {
            let _original = fs::read(&original)?;
            OpenOptions::new()
                .append(true)
                .create(true)
                .open(&effect)?
                .write_all(b"approved read\n")?;
            script.emit(ConversationEvent::ToolStarted {
                activity: None,
                tool_id: "read-original".into(),
                item_id: "approved-tool".into(),
                name: "Read".into(),
                input: json!({"target": "original.txt"}),
            })?;
            script.emit(ConversationEvent::ToolEnded {
                tool_id: "read-original".into(),
                status: ToolStatus::Succeeded,
                output: Some(json!("verified")),
            })?;
        }
        if request_id == "write-denied" && matches!(decision, ApprovalDecision::Allow { .. }) {
            fs::write(&original, "unexpected overwrite")?;
        }
    }

    let form = script.emit(ConversationEvent::QuestionRequested {
        tool_id: None,
        cancel_supported: true,
        request_id: "report-form".into(),
        questions: vec![Question {
            header: None,
            id: "scope".into(),
            prompt: "报告写哪些内容？".into(),
            options: vec![],
            multiple: false,
            allow_free_text: true,
            required: true,
        }],
    })?;
    fixture.next(|update| match update {
        ConversationUpdate::Envelope(e) if e.meta == form => Some(()),
        _ => None,
    })?;
    fixture.action(ConversationAction::Worker(WorkerCommand::AnswerQuestion {
        meta: form,
        request_id: "report-form".into(),
        answers: vec![QuestionAnswer {
            question_id: "scope".into(),
            selected_option_ids: vec![],
            free_text: Some(CHANGE.into()),
        }],
    }));
    fixture.next(|update| match update {
        ConversationUpdate::Envelope(e) if matches!(e.event, ConversationEvent::RequestResolved { ref request_id, .. } if request_id == "report-form") => Some(()),
        _ => None,
    })?;

    // These are native fake-provider transcript records, read through the
    // production paginator. A compact summary does not erase the original.
    let mut transcript = OpenOptions::new()
        .append(true)
        .open(fixture.history_path())?;
    writeln!(
        transcript,
        "{}",
        json!({"type": "system", "subtype": "compact_boundary", "uuid": "compact"})
    )?;
    writeln!(
        transcript,
        "{}",
        json!({"type": "user", "isCompactSummary": true,
        "message": {"content": "原文件已读取。待完成报告和后台核验。"}})
    )?;
    transcript.sync_all()?;

    fixture.worker_command(WorkerCommand::Send(SendInput {
        text: SUPPLEMENT.into(),
        intent: SendIntent::SteerCurrent,
        attachments: vec![],
    }))?;
    fixture.next(|update| match update {
        ConversationUpdate::Receipt(receipt) if receipt.accepted => Some(()),
        _ => None,
    })?;
    script.message("supplement", MessageRole::User, SUPPLEMENT)?;
    script.emit(ConversationEvent::BackgroundTaskStarted {
        task_id: "verify".into(),
        parent_turn_id: "long-run".into(),
    })?;
    script.emit(ConversationEvent::TurnEnded {
        detail: None,
        turn_id: "long-run".into(),
        reason: TurnEndReason::Completed,
    })?;
    wait_state(&mut fixture, |state| {
        matches!(
            state,
            EngineState::Ready {
                root_running: false,
                background_tasks: 1,
                ..
            }
        )
    })?;
    script.emit(ConversationEvent::BackgroundTaskEnded {
        task_id: "verify".into(),
        status: ToolStatus::Succeeded,
    })?;
    wait_state(&mut fixture, |state| {
        matches!(state, EngineState::Ready { idle: true, .. })
    })?;

    script.emit(ConversationEvent::Error {
        code: "fake_connection_lost".into(),
        message: "The fixture connection dropped after the final child result".into(),
        retryable: true,
    })?;
    fixture.next(|update| match update {
        ConversationUpdate::Envelope(e)
            if matches!(
                e.event, ConversationEvent::Error { ref code, .. } if code == "fake_connection_lost"
            ) =>
        {
            Some(())
        }
        _ => None,
    })?;
    fixture.action(ConversationAction::Worker(WorkerCommand::Stop));
    wait_state(&mut fixture, |state| state == EngineState::Stopped)?;
    fixture.action(ConversationAction::Inspect);
    wait_state(&mut fixture, |state| state == EngineState::Stopped)?;
    fixture.action(ConversationAction::Retry);
    wait_state(&mut fixture, |state| {
        matches!(state, EngineState::Ready { idle: true, .. })
    })?;
    assert_eq!(fixture.identity().session_id, identity.session_id);
    assert_ne!(fixture.identity().generation, identity.generation);
    assert_eq!(calls.lock().unwrap().sent.len(), 1);

    let final_adapter = FakeAdapter::bound(
        identity.provider,
        identity.card_id.clone(),
        identity.session_id.clone(),
    );
    let final_calls = final_adapter.calls();
    let final_inject = final_adapter.event_sender();
    for number in 1..=2 {
        fixture.switch(Terminal)?;
        assert_eq!(count_terminal_backfill(&fixture, GOAL)?, 1);
        assert_eq!(count_terminal_backfill(&fixture, SUPPLEMENT)?, 1);
        write_bound_terminal_turn(&mut fixture, number)?;
        if number == 2 {
            fixture.inject_start(final_adapter);
            fixture.switch(Conversation)?;
            break;
        }
        fixture.switch(Conversation)?;
        assert_eq!(fixture.identity().session_id, identity.session_id);
    }

    assert_eq!(fixture.identity().session_id, identity.session_id);
    let items = fixture.history()?;
    let text = |needle: &str| items.iter().filter(|item| item.payload == needle).count();
    assert_eq!(text(GOAL), 1);
    assert_eq!(text(SUPPLEMENT), 1);
    assert_eq!(text("终端续写 1"), 1);
    assert_eq!(text("终端续写 2"), 1);
    assert!(
        items
            .iter()
            .any(|item| item.kind == HistoryItemKind::Compaction)
    );
    assert!(items.iter().any(|item| {
        item.kind == HistoryItemKind::CompactionSummary
            && item
                .payload
                .as_str()
                .is_some_and(|text| text.contains("待完成报告"))
    }));
    assert_eq!(
        items
            .iter()
            .filter(|item| item.kind == HistoryItemKind::Approval)
            .count(),
        2
    );
    assert!(
        items
            .iter()
            .any(|item| item.payload["answers"].to_string().contains(CHANGE))
    );
    for tool in ["read-original", "verify"] {
        assert_eq!(
            items
                .iter()
                .filter(|item| item.kind == HistoryItemKind::ToolResult
                    && item.payload["tool_use_id"] == tool
                    && item.payload["status"] == "Succeeded")
                .count(),
            1
        );
    }

    // Continue via the runtime's draft and submit receipt. This final fake
    // result is explicitly supplied by the fixture and never starts a model.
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
        text: "继续生成报告".into(),
        composing: false,
    });
    let ConversationDraft {
        generation,
        version,
        ..
    } = fixture.next(|update| match update {
        ConversationUpdate::DraftEdited {
            draft,
            accepted: true,
            ..
        } => Some(draft),
        _ => None,
    })?;
    fixture.action(ConversationAction::SubmitDraft { operation: None,
        generation,
        version,
    });
    fixture.next(|update| match update {
        ConversationUpdate::Receipt(receipt) if receipt.accepted => Some(()),
        _ => None,
    })?;
    wait_state(&mut fixture, |state| {
        matches!(state, EngineState::Ready { idle: true, .. })
    })?;
    assert_eq!(final_calls.lock().unwrap().sent[0].text, "继续生成报告");
    let mut resumed = Script {
        inject: final_inject,
        meta: EventMeta {
            sequence: 9_000,
            ..fixture.identity().clone()
        },
    };
    let saved_scope = items
        .iter()
        .any(|item| item.payload["answers"].to_string().contains(CHANGE));
    let saved_owner = items.iter().any(|item| item.payload == SUPPLEMENT);
    if saved_scope && saved_owner {
        resumed.message("report", MessageRole::Assistant, REPORT)?;
    }
    fixture.next(|update| match update {
        ConversationUpdate::Envelope(e)
            if matches!(e.event, ConversationEvent::MessageDone { ref text, .. } if text == REPORT) => Some(()),
        _ => None,
    })?;
    let completed = fixture.history()?;
    assert_eq!(
        completed
            .iter()
            .filter(|item| item.payload == REPORT)
            .count(),
        1
    );
    assert_eq!(fs::read(&original)?, before);
    assert_eq!(fs::read_to_string(&effect)?, "approved read\n");
    assert_eq!(calls.lock().unwrap().questions.len(), 1);
    assert_eq!(calls.lock().unwrap().approvals.len(), 2);
    assert_eq!(calls.lock().unwrap().sent.len(), 1);
    println!(
        "long-run: original + 2 decisions + form + compaction + late task + resume + 2 PTY round trips + final report"
    );
    Ok(())
}

#[test]
fn inspect_is_idempotent_and_returns_the_current_ready_snapshot() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.switch(Conversation)?;
    let ready = fixture.identity().clone();

    let mut observed = None;
    for _ in 0..2 {
        fixture.action(ConversationAction::Inspect);
        let updates = fixture.take_updates()?;
        let states: Vec<_> = updates
            .iter()
            .filter_map(|update| match update {
                ConversationUpdate::State(state) => Some(*state),
                _ => None,
            })
            .collect();
        let current = *states.last().expect("Inspect returns a state");
        assert!(matches!(current, EngineState::Ready { .. }));
        if let Some(previous) = observed {
            assert_eq!(previous, current);
        } else {
            observed = Some(current);
        }
        assert_eq!(fixture.identity().generation, ready.generation);
    }
    Ok(())
}

#[test]
fn failed_worker_inspect_is_retryable_and_does_not_remain_starting() -> Result<()> {
    let mut fixture = SwitchFixture::new()?;
    fixture.force_conversation_mode()?;
    fixture.inject_inspect_start(
        FakeAdapter::scripted(Vec::new())
            .fail_start("fixture_start_failed", "fixture start failed"),
    );
    fixture.action(ConversationAction::Inspect);
    let first = fixture.take_updates()?;
    let first_states: Vec<_> = first
        .iter()
        .filter_map(|update| match update {
            ConversationUpdate::State(state) => Some(*state),
            _ => None,
        })
        .collect();
    let mut failure_seen = first_states.contains(&EngineState::RecoveryFailed);
    let mut error_seen = first.iter().any(|update| {
        matches!(
            update,
            ConversationUpdate::Error { code, .. } if code == "CONVERSATION_WORKER_ERROR"
        )
    });
    while !failure_seen || !error_seen {
        let (failure, error) = fixture.next(|update| {
            Some((
                matches!(
                    update,
                    ConversationUpdate::State(EngineState::RecoveryFailed)
                ),
                matches!(
                    update,
                    ConversationUpdate::Error { code, .. } if code == "CONVERSATION_WORKER_ERROR"
                ),
            ))
        })?;
        failure_seen |= failure;
        error_seen |= error;
    }

    fixture.action(ConversationAction::Inspect);
    let repeated = fixture.take_updates()?;
    let repeated_states: Vec<_> = repeated
        .iter()
        .filter_map(|update| match update {
            ConversationUpdate::State(state) => Some(*state),
            _ => None,
        })
        .collect();
    assert_eq!(repeated_states.last(), Some(&EngineState::RecoveryFailed));
    assert!(!repeated_states.contains(&EngineState::Starting));

    fixture.action(ConversationAction::Retry);
    fixture.next(|update| match update {
        ConversationUpdate::State(EngineState::Ready { .. }) => Some(()),
        _ => None,
    })?;
    Ok(())
}

const SAVED: &str = "matou-saved";
const CURRENT: &str = "matou-current";

#[test]
fn dsh_restore_uses_the_latest_saved_identity_when_its_transcript_exists() -> Result<()> {
    check_dsh_restore(&[
        (false, &[SAVED], Some(SAVED)),
        (true, &[SAVED, CURRENT], Some(CURRENT)),
    ])
}

#[test]
fn dsh_missing_saved_transcript_starts_ready_with_empty_history() -> Result<()> {
    check_dsh_restore(&[(false, &[], None), (true, &[SAVED], None)])
}

fn check_dsh_restore(cases: &[(bool, &[&str], Option<&str>)]) -> Result<()> {
    use std::{collections::BTreeMap, ffi::OsString, os::unix::fs::PermissionsExt, path::PathBuf};

    let fake_dsh =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dsh/fake-dsh.cjs");
    let build_env = |root: &std::path::Path,
                     session_root: &std::path::Path,
                     log_path: &std::path::Path|
     -> Result<BTreeMap<OsString, OsString>> {
        let wrapper = root.join("fake-dsh-wrapper.sh");
        let script = format!(
            "#!/bin/sh\nexec node '{}' \"$@\"\n",
            fake_dsh.display().to_string().replace('\'', "'\\''")
        );
        fs::write(&wrapper, script)?;
        fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;
        let mut env = BTreeMap::new();
        if let Some(path) = std::env::var_os("PATH") {
            env.insert("PATH".into(), path);
        }
        env.insert("HOME".into(), root.join("home").into_os_string());
        env.insert("MATOU_DSH_COMMAND".into(), wrapper.into_os_string());
        env.insert(
            "MATOU_DSH_FIXTURE_LOG".into(),
            log_path.as_os_str().to_owned(),
        );
        env.insert("MATOU_DSH_FIXTURE_MODE".into(), "events".into());
        env.insert(
            "DSH_TUI_SESSION_ROOT".into(),
            session_root.as_os_str().to_owned(),
        );
        Ok(env)
    };

    for &(failed_binding, transcripts, expected_resume) in cases {
        let mut fixture = SwitchFixture::new()?;
        fixture.change_kind("dsh")?;
        fixture.disable_conversation_fixtures();
        fixture.force_conversation_mode_with_identity(SAVED)?;
        let mode_path = fs::read_dir(fixture.path().join("conversation-modes"))?
            .next()
            .expect("fixture mode record")?
            .path();
        let saved_mode = fs::read(&mode_path)?;
        let db = rusqlite::Connection::open(fixture.path().join("matou.sqlite"))?;
        if failed_binding {
            fixture.insert_resumable_binding("dsh", CURRENT)?;
            assert_eq!(
                db.execute(
                    "UPDATE provider_bindings SET resume_state = 'failed', restore_state = 'failed'
                     WHERE provider = 'dsh' AND provider_session_id = ?",
                    [CURRENT],
                )?,
                1
            );
        }
        let session_root = fixture.path().join("dsh-sessions");
        fs::create_dir_all(&session_root)?;
        let cwd = fixture.path().join("workspace");
        let bucket = matou_native_runtime::dsh_catalog::encode_project_path(&cwd.to_string_lossy());
        for id in transcripts {
            let transcript_dir = session_root.join(&bucket).join(id);
            fs::create_dir_all(&transcript_dir)?;
            let header = json!({"type":"session","version":4,"id":id,
                "cwd":std::fs::canonicalize(&cwd)?,"createdAt":1000});
            let row =
                json!({"type":"user/message","seq":10,"surfaceOp":"append","data":{"content":id}});
            fs::write(
                transcript_dir.join("session.v4.jsonl"),
                format!("{header}\n{row}\n"),
            )?;
        }
        let log_path = fixture.path().join("dsh.log");
        fixture.set_provider_environment(build_env(fixture.path(), &session_root, &log_path)?);

        fixture.action(ConversationAction::Inspect);
        let binding = fixture.next(|update| match update {
            ConversationUpdate::HistoryBinding(binding) => Some(Ok(binding)),
            ConversationUpdate::Error { code, message } => {
                Some(Err(anyhow::anyhow!("restore failed before history binding {code}: {message}")))
            }
            _ => None,
        })??;
        fixture.next(|update| match update {
            ConversationUpdate::State(EngineState::Ready { .. }) => Some(Ok(())),
            ConversationUpdate::Error { code, message } => {
                Some(Err(anyhow::anyhow!("unexpected error {code}: {message}")))
            }
            ConversationUpdate::State(EngineState::RecoveryFailed) => {
                Some(Err(anyhow::anyhow!("unexpected RecoveryFailed")))
            }
            _ => None,
        })??;

        if let Some(id) = expected_resume {
            let late = json!({"type":"user/message","seq":11,"surfaceOp":"append","data":{"content":"new write"}});
            writeln!(
                OpenOptions::new()
                    .append(true)
                    .open(session_root.join(&bucket).join(id).join("session.v4.jsonl"))?,
                "{late}",
            )?;
        }
        let request = ReplayRequest {
            id: 1,
            scope: ReplayScope::Timeline {
                snapshot: binding.snapshot.clone(),
            },
            position: ReplayPosition::Latest,
        };
        fixture.action(ConversationAction::ReadHistory {
            from: None,
            through: None,
            request: Some(request.clone()),
        });
        fixture.next(|update| match update {
            ConversationUpdate::HistoryResult {
                request: echoed,
                result,
            } => {
                assert_eq!(echoed, request);
                let HistoryResult::Page(page) = result else {
                    panic!("{result:?}")
                };
                assert_eq!(page.snapshot, binding.snapshot);
                if let Some(id) = expected_resume {
                    assert_eq!(binding.session_id, id);
                    assert_eq!(page.rows.len(), 1);
                    assert_eq!(page.rows[0].payload, id);
                    assert!(page.gap.is_none());
                } else {
                    assert!(page.rows.is_empty());
                    assert!(page.gap.is_none(), "new session reported {:?}", page.gap);
                    assert!(!binding.read_on_mount);
                }
                Some(())
            }
            _ => None,
        })?;

        if let Some(id) = expected_resume {
            fixture.action(ConversationAction::Inspect);
            let draft = fixture.next(|update| match update {
                ConversationUpdate::Draft(draft) => Some(draft),
                _ => None,
            })?;
            fixture.action(ConversationAction::EditDraft {
                view: Default::default(),
                request_id: None,
                edits: None,
                generation: draft.generation.clone(),
                version: draft.version,
                text: "continue after restore".into(),
                composing: false,
            });
            let edited = fixture.next(|update| match update {
                ConversationUpdate::DraftEdited {
                    draft,
                    accepted: true,
                    ..
                } => Some(draft),
                _ => None,
            })?;
            fixture.action(ConversationAction::SubmitDraft { operation: None,
                generation: edited.generation,
                version: edited.version,
            });
            fixture.next(|update| match update {
                ConversationUpdate::Envelope(EventEnvelope {
                    event:
                        ConversationEvent::MessageDone {
                            role: MessageRole::Assistant,
                            text,
                            ..
                        },
                    ..
                }) => {
                    assert_eq!(text, "assistant text");
                    Some(())
                }
                _ => None,
            })?;
            let panel = ReplayRequest {
                id: 2,
                scope: ReplayScope::Panel,
                position: ReplayPosition::Latest,
            };
            fixture.action(ConversationAction::ReadHistory {
                from: None,
                through: None,
                request: Some(panel.clone()),
            });
            fixture.next(|update| match update {
                ConversationUpdate::HistoryResult { request, result } if request == panel => {
                    let HistoryResult::Page(page) = result else {
                        panic!("{result:?}")
                    };
                    assert_ne!(page.snapshot, binding.snapshot);
                    assert_eq!(page.rows[0].payload, id);
                    assert_eq!(
                        page.rows
                            .iter()
                            .filter(|row| row.payload == "assistant text")
                            .count(),
                        1
                    );
                    assert!(!page.rows.iter().any(|row| row.payload == "new write"));
                    Some(())
                }
                _ => None,
            })?;
        } else {
            let panel = ReplayRequest {
                id: 2,
                scope: ReplayScope::Panel,
                position: ReplayPosition::Latest,
            };
            fixture.action(ConversationAction::ReadHistory {
                from: None,
                through: None,
                request: Some(panel.clone()),
            });
            fixture.next(|update| match update {
                ConversationUpdate::HistoryResult { request, result } if request == panel => {
                    let HistoryResult::Page(page) = result else {
                        panic!("{result:?}")
                    };
                    assert!(page.rows.is_empty());
                    assert!(page.gap.is_none());
                    Some(())
                }
                _ => None,
            })?;
        }

        let requests = fs::read_to_string(&log_path)?
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        assert!(
            requests
                .iter()
                .any(|request| request["method"] == "initialize")
        );
        let resumes: Vec<_> = requests
            .iter()
            .filter(|request| request["method"] == "session/resume")
            .map(|request| request["params"]["sessionId"].as_str().unwrap())
            .collect();
        assert_eq!(resumes, expected_resume.as_slice());
        assert_eq!(fs::read(&mode_path)?, saved_mode);
        if expected_resume == Some(CURRENT) {
            let states: (String, String) = db.query_row(
                "SELECT resume_state, restore_state FROM provider_bindings
                 WHERE provider = 'dsh' AND provider_session_id = ?",
                [CURRENT],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(states, ("available".into(), "none".into()));
        }
    }
    Ok(())
}
