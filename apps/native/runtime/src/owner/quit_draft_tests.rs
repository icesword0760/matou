use super::interrupted_switch_recovery_tests::open_owner_with_card;
use super::*;

const ID: &str = "test-card";
// The process-wide card id outlives the worker handle. Join workers before
// releasing the shared fixture lock, just as the host does on normal exit.
#[cfg(feature = "conversation-fake")]
static LIVE_CARD: Mutex<()> = Mutex::new(());

fn assert_read_only(owner: &mut ShellOwner, root: &Path) -> Result<()> {
    let initial = std::fs::read(conversation_mode_path(root, ID))?;
    let saved = ConversationModeRecord::load(root, ID)?.draft.unwrap();
    let runs = owner.runs(ID)?.len();
    let updates = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
    assert!(
        updates
            .iter()
            .any(|u| matches!(u,ConversationUpdate::Draft(d) if d.text==saved.text))
    );
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, ConversationUpdate::State(EngineState::RecoveryFailed)))
    );
    for action in [
        ConversationAction::Retry,
        ConversationAction::EditDraft {
            view: Default::default(),
            generation: saved.generation.clone(),
            version: saved.version,
            request_id: Some(3),
            text: "change".into(),
            edits: None,
            composing: false,
        },
        ConversationAction::SubmitDraft {
            generation: saved.generation,
            version: saved.version,
            operation: None,
        },
    ] {
        let Err(e) = owner.apply_conversation_action(root, ID, action) else {
            anyhow::bail!("unexpected admission")
        };
        assert!(e.to_string().contains("已阻止自动恢复"));
        assert!(!owner.conversation_cards.contains_key(ID));
        assert_eq!(owner.runs(ID)?.len(), runs);
        assert!(std::fs::read(conversation_mode_path(root, ID))? == initial);
    }
    Ok(())
}

fn setup(root: &Path) -> Result<ShellOwner> {
    let mut owner = open_owner_with_card(root, ID)?;
    owner.composer_v1 = true;
    owner.conversation_fixtures = false;
    owner
        .connection
        .execute("UPDATE sessions SET kind='codex' WHERE id=?", [ID])?;
    Ok(owner)
}

#[test]
fn unbound_old_text_including_spaces_is_read_only() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut owner = setup(dir.path())?;
    let mut record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    };
    assert!(!record.requires_verified_restore());
    record.draft = Some(Default::default());
    assert!(!record.requires_verified_restore());
    for value in [" ", "old"] {
        record.draft.as_mut().unwrap().text = value.into();
        record.save(dir.path(), ID)?;
        assert_read_only(&mut owner, dir.path())?;
    }
    Ok(())
}

#[cfg(feature = "conversation-fake")]
fn live(root: &Path) -> Result<ShellOwner> {
    let mut owner = setup(root)?;
    let record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    };
    record.save(root, ID)?;
    // Substitute the adapter alone. Feed Ready into the real binding writer.
    let card = ConversationCard::local_fixture(
        owner.session(ID)?.unwrap(),
        fake_conversation_history_path(root, ID),
        &record,
        None,
    )?;
    owner.conversation_cards.insert(ID.into(), card);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !owner.conversation_cards[ID].binding_recorded {
        owner.poll_conversations();
        ensure!(std::time::Instant::now() < deadline, "missing live binding");
        std::thread::sleep(std::time::Duration::from_millis(3));
    }
    let card = &owner.conversation_cards[ID];
    ensure!(
        owner
            .codex_binding(ID)?
            .is_some_and(|b| b.resumable && Some(b.provider_session_id) == card.identity)
    );
    let updates = owner.apply_conversation_action(
        root,
        ID,
        ConversationAction::EditDraft {
            view: Default::default(),
            generation: card.draft.generation.clone(),
            version: card.draft.version,
            request_id: Some(1),
            text: "/project/src".into(),
            edits: None,
            composing: false,
        },
    )?;
    ensure!(matches!(
        updates.as_slice(),
        [ConversationUpdate::DraftEdited { accepted: true, .. }]
    ));
    Ok(owner)
}

#[cfg(feature = "conversation-fake")]
#[test]
fn real_binding_without_record_identity_and_loss_after_quit() -> Result<()> {
    let _guard = LIVE_CARD.lock().unwrap();
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = live(root)?;
    owner.save_quit_drafts(root)?;
    let mut record = ConversationModeRecord::load(root, ID)?;
    ensure!(
        record.identity.is_none()
            && record
                .draft
                .as_ref()
                .is_some_and(|d| d.text == "/project/src")
    );
    let card = owner.conversation_cards.remove(ID).unwrap();
    let identity = card.identity.clone();
    card.worker.shutdown()?;
    owner.finish_conversation_run(ID, &card)?;
    owner.shutdown()?;
    drop(owner);
    let matou_native_core::startup::BootstrapResult::Writable {
        connection,
        ownership,
        ..
    } = matou_native_core::startup::open(root, &Uuid::new_v4().to_string())?
    else {
        anyhow::bail!("private database")
    };
    let mut owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
    owner.conversation_fixtures = false;
    owner.composer_v1 = true;
    assert_read_only(&mut owner, root)?;
    record.identity = identity;
    record.save(root, ID)?;
    assert_read_only(&mut owner, root)?;
    record.identity = None;
    record.save(root, ID)?;
    owner
        .connection
        .execute("DELETE FROM provider_bindings WHERE session_id=?", [ID])?;
    assert_read_only(&mut owner, root)?;
    let restored = ConversationCard::local_fixture(
        owner.session(ID)?.unwrap(),
        fake_conversation_history_path(root, ID),
        &record,
        None,
    )?;
    ensure!(
        restored
            .check_text(
                &restored.draft.text,
                false,
                &[],
                &restored.history.uncertain
            )
            .is_err()
    );
    restored.worker.shutdown()?;
    Ok(())
}

#[cfg(feature = "conversation-fake")]
#[test]
fn rich_quit_preserves_text_without_image_or_plain_send_on_restore() -> Result<()> {
    use crate::conversation::composer::materials::{Context, Grant, Limits, Target};
    use crate::protocol::{MaterialEdit, MaterialPick};

    let _guard = LIVE_CARD.lock().unwrap();
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = live(root)?;
    let card = owner.conversation_cards.get_mut(ID).unwrap();
    let session = card.identity.clone().unwrap();
    let path = root.join("synthetic-picker.png");
    image::RgbImage::new(2, 2).save(&path)?;
    card.materials.authorize_fixture(Context {
        target: Target {
            card: ID.into(), session: session.clone(), provider: ProviderId::Codex,
            user: "test".into(), workspace: "w".into(), account: "account".into(),
            route: "r".into(), label: "fixture".into(),
        },
        limits: Limits { mime: vec!["image/png".into()], bytes: 4096, count: 1, literal: true },
        files: vec![Grant {
            root: root.into(), path: path.clone(), selected: None, attach: true, reference: false,
        }],
    }, vec![]);
    let view = card.materials.edit(MaterialEdit::Preview(vec![MaterialPick::Original(path)]),
        1, &mut card.draft, ID, &session);
    ensure!(view.preview && !view.blocked);
    let view = card.materials.edit(MaterialEdit::Confirm(view.rows[0].id.clone()),
        1, &mut card.draft, ID, &session);
    ensure!(!view.blocked && card.materials.ready());
    owner.save_quit_drafts(root)?;
    let record = ConversationModeRecord::load(root, ID)?;
    ensure!(record.reattach_materials);
    ensure!(record.draft.as_ref().unwrap().text == "/project/src");
    let saved = std::fs::read_to_string(conversation_mode_path(root, ID))?;
    ensure!(!saved.contains("iVBOR") && !saved.contains("synthetic-picker.png"));
    let card = owner.conversation_cards.get_mut(ID).unwrap();
    card.materials = materials::Tray::restored(record.reattach_materials);
    ensure!(card.materials.occupied() && !card.materials.ready());
    let restored = card.materials.redacted(1, &card.draft);
    ensure!(restored.blocked && restored.rows[0].kind == "reattach");
    let view = card.materials.edit(MaterialEdit::Remove(restored.rows[0].id.clone()),
        1, &mut card.draft, ID, &session);
    ensure!(!view.blocked && !card.materials.occupied());
    owner.save_quit_drafts(root)?;
    let saved = ConversationModeRecord::load(root, ID)?;
    ensure!(!saved.reattach_materials && saved.draft.unwrap().text == "/project/src");
    owner.shutdown_conversations(false)
}

#[cfg(feature = "conversation-fake")]
#[test]
fn skip_unsafe_changes() -> Result<()> {
    let _guard = LIVE_CARD.lock().unwrap();
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = live(root)?;
    let path = conversation_mode_path(root, ID);
    let unchanged = |owner: &ShellOwner| -> Result<()> {
        let before = std::fs::read(&path)?;
        owner.save_quit_drafts(root)?;
        ensure!(std::fs::read(&path)? == before);
        Ok(())
    };
    let mut record = ConversationModeRecord::load(root, ID)?;
    record.draft = Some(ConversationDraft {
        view: Default::default(),
        text: "previous".into(),
        version: 0,
        generation: "old".into(),
    });
    record.switching = true;
    record.save(root, ID)?;
    unchanged(&owner)?;
    record.switching = false;
    record.identity = Some("different".into());
    record.save(root, ID)?;
    unchanged(&owner)?;
    record.identity = None;
    record.save(root, ID)?;
    let card = owner.conversation_cards.get_mut(ID).unwrap();
    card.composing = true;
    unchanged(&owner)?;
    let card = owner.conversation_cards.get_mut(ID).unwrap();
    card.composing = false;
    card.materials.anchors.push(0);
    ensure!(card.materials.occupied());
    unchanged(&owner)?;
    let card = owner.conversation_cards.get_mut(ID).unwrap();
    card.materials.anchors.clear();
    let (tx, reply) = mpsc::channel();
    card.pending = Some(PendingConversationSend {
        control_id: None,
        key: None,
        draft_to_clear: Some((card.draft.generation.clone(), card.draft.version)),
        reply,
    });
    unchanged(&owner)?;
    drop(tx);
    owner.poll_conversations();
    ensure!(owner.conversation_cards[ID].pending.is_none());
    unchanged(&owner)?;
    let card = owner.conversation_cards.get_mut(ID).unwrap();
    card.set_draft(String::new());
    card.materials.anchors.push(0);
    owner.save_quit_drafts(root)?;
    ensure!(ConversationModeRecord::load(root, ID)?.draft.is_none());
    owner.shutdown_conversations(false)
}

#[cfg(feature = "conversation-fake")]
#[test]
fn mismatched_or_missing_runtime_binding() -> Result<()> {
    let _guard = LIVE_CARD.lock().unwrap();
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = live(root)?;
    for sql in [
        "UPDATE provider_bindings SET provider_session_id='other' WHERE session_id=?",
        "DELETE FROM provider_bindings WHERE session_id=?",
    ] {
        owner.connection.execute(sql, [ID])?;
        owner.save_quit_drafts(root)?;
        ensure!(ConversationModeRecord::load(root, ID)?.draft.is_none());
    }
    owner.shutdown_conversations(false)
}

#[cfg(feature = "conversation-fake")]
#[test]
fn parked_terminal_returns_to_same_mock_card_after_quit() -> Result<()> {
    let _guard = LIVE_CARD.lock().unwrap();
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = live(root)?;
    owner.save_quit_drafts(root)?;
    let old = owner.conversation_cards.remove(ID).unwrap();
    old.worker.shutdown()?;
    owner.finish_conversation_run(ID, &old)?;
    // Model a parked terminal. No PTY is launched or treated as stopped.
    let mut record = ConversationModeRecord::load(root, ID)?;
    record.conversation_mode = ConversationMode::Terminal;
    record.identity = old.identity.clone();
    record.fixture_kind = Some("codex".into());
    record.save(root, ID)?;
    owner.conversation_fixtures = true;
    owner.switch_action(
        root,
        ID,
        ConversationAction::SetMode {
            mode: ConversationMode::Conversation,
        },
    )?;
    ensure!(owner.mode_switches.contains_key(ID));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while owner.mode_switches.contains_key(ID) {
        ensure!(std::time::Instant::now() < until);
        owner.advance_conversation_switches(root, |_, _, _| anyhow::bail!("unexpected terminal"));
        owner.poll(std::time::Duration::from_millis(5))?;
    }
    let resumed = owner
        .conversation_cards
        .get(ID)
        .context("missing conversation")?;
    ensure!(resumed.identity == old.identity && resumed.draft.text == old.draft.text);
    ensure!(resumed.demo_calls.lock().unwrap().sent.is_empty());
    ensure!(!owner.has_shell_worker(ID));
    owner.shutdown_conversations(false)
}

#[test]
fn restart_cannot_treat_a_hidden_binding_or_prior_run_as_a_new_card() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = setup(root)?;
    let record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    };
    record.save(root, ID)?;
    let initial = std::fs::read(conversation_mode_path(root, ID))?;
    // Looking up just the current kind misses a previous provider's binding.
    owner.connection.execute(
        "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
         resume_state, metadata_json, created_at, updated_at, validated_at)
         VALUES ('old', ?, 'dsh', 'original', 'available', '{}', 2, 2, 2)",
        [ID],
    )?;
    for previous_run in [false, true] {
        if previous_run {
            owner
                .connection
                .execute("DELETE FROM provider_bindings WHERE session_id=?", [ID])?;
            owner.connection.execute(
                "INSERT INTO session_runs (id, session_id, ordinal, runtime_generation, profile,
                 status, cols, rows, started_at, ended_at, exit_code)
                 VALUES ('run', ?, 1, 'old', 'codex', 'exited', 80, 24, 1, 2, 0)",
                [ID],
            )?;
        }
        assert!(owner.codex_binding(ID)?.is_none());
        let updates = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ConversationUpdate::Error { code, message }
            if code == "CONVERSATION_RESTORE_FAILED" && message == UNVERIFIED_RESTORE_MESSAGE))
        );
        let err = owner
            .apply_conversation_action(root, ID, ConversationAction::Retry)
            .unwrap_err();
        assert_eq!(conversation_failure_kind(&err), "identity_unverified");
        assert!(!owner.conversation_cards.contains_key(ID));
        assert_eq!(owner.runs(ID)?.len(), usize::from(previous_run));
        assert_eq!(std::fs::read(conversation_mode_path(root, ID))?, initial);
    }
    Ok(())
}

#[test]
fn matching_launch_hints_never_authorize_resume_or_empty_history_fallback() -> Result<()> {
    for kind in ["claude-code", "codex", "dsh", "antigravity"] {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let mut owner = setup(root)?;
        owner
            .connection
            .execute("UPDATE sessions SET kind=? WHERE id=?", [kind, ID])?;
        let cwd = owner.session(ID)?.unwrap().cwd;
        let hints = json!({"cwd":cwd,"provider":kind,"model":"example","effort":"high",
            "permissionMode":"default","account":"example","route":"example"});
        owner.connection.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
             resume_state, metadata_json, created_at, updated_at, validated_at)
             VALUES ('old', ?, ?, 'original', 'available', ?, 2, 2, 2)",
            rusqlite::params![ID, kind, hints.to_string()],
        )?;
        ConversationModeRecord {
            conversation_mode: ConversationMode::Conversation,
            identity: Some("original".into()),
            draft: Some(ConversationDraft {
                text: "未发".into(),
                ..Default::default()
            }),
            ..Default::default()
        }
        .save(root, ID)?;
        assert_read_only(&mut owner, root)?;
        let binding = owner.environment_provider_binding(ID, kind)?.unwrap();
        assert!(binding.resumable);
        assert_eq!(binding.provider_session_id, "original");
        assert_eq!(binding.metadata, hints);
        // A stored hint can change independently of the card and mode file.
        // None of these values is an authenticated reply from a live session.
        for field in [
            "account",
            "route",
            "permissionMode",
            "model",
            "effort",
            "cwd",
        ] {
            let mut changed = hints.clone();
            changed[field] = json!("different");
            owner.connection.execute(
                "UPDATE provider_bindings SET metadata_json=? WHERE session_id=?",
                rusqlite::params![changed.to_string(), ID],
            )?;
            assert_read_only(&mut owner, root)?;
            assert_eq!(
                owner
                    .environment_provider_binding(ID, kind)?
                    .unwrap()
                    .metadata,
                changed
            );
        }
    }
    Ok(())
}

#[test]
fn refused_dsh_restart_still_pages_original_history_and_keeps_draft() -> Result<()> {
    use crate::conversation::history::ReplayPosition;
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = setup(root)?;
    owner
        .connection
        .execute("UPDATE sessions SET kind='dsh' WHERE id=?", [ID])?;
    let cwd = owner.session(ID)?.unwrap().cwd;
    let sessions = root.join("private-history");
    let path = sessions
        .join(dsh_catalog::encode_project_path(&cwd))
        .join("saved");
    std::fs::create_dir_all(&path)?;
    let header = json!({"type":"session","version":4,"id":"saved","createdAt":0,"cwd":cwd});
    let row =
        json!({"type":"user/message","seq":1,"surfaceOp":"append","data":{"content":"prior"}});
    std::fs::write(path.join("session.v4.jsonl"), format!("{header}\n{row}\n"))?;
    owner.dsh_session_root = Some(sessions);
    let record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        identity: Some("saved".into()),
        draft: Some(ConversationDraft {
            text: "unsent".into(),
            ..Default::default()
        }),
        ..Default::default()
    };
    record.save(root, ID)?;
    assert_read_only(&mut owner, root)?;
    let request = ReplayRequest {
        id: 1,
        scope: ReplayScope::Panel,
        position: ReplayPosition::Latest,
    };
    owner.apply_conversation_action(
        root,
        ID,
        ConversationAction::ReadHistory {
            from: None,
            through: None,
            request: Some(request.clone()),
        },
    )?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        if let Some(reply) = owner.conversation_replay.replies().pop() {
            assert_eq!(reply.request, request);
            let HistoryResult::Page(page) = reply.result else {
                anyhow::bail!("missing history")
            };
            assert_eq!(page.rows[0].payload, "prior");
            break;
        }
        ensure!(std::time::Instant::now() < deadline, "history timeout");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(owner.conversation_cards.is_empty());
    assert!(owner.runs(ID)?.is_empty());
    assert_eq!(
        ConversationModeRecord::load(root, ID)?.draft.unwrap().text,
        "unsent"
    );
    Ok(())
}

#[test]
fn terminal_inspect_and_first_provider_launch_are_distinct_from_unverified_restart() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let mut owner = open_owner_with_card(root, ID)?;
    owner.composer_v1 = true;
    owner.conversation_fixtures = false;
    assert_eq!(owner.session(ID)?.unwrap().kind, "shell");
    owner.connection.execute(
        "INSERT INTO session_runs (id, session_id, ordinal, runtime_generation, profile,
         status, cols, rows, started_at, ended_at, exit_code)
         VALUES ('terminal', ?, 1, 'previous', 'shell', 'exited', 80, 24, 1, 2, 0)",
        [ID],
    )?;
    let updates = owner.apply_conversation_action(root, ID, ConversationAction::Inspect)?;
    assert!(matches!(
        updates.as_slice(),
        [ConversationUpdate::Mode(ConversationMode::Terminal)]
    ));
    owner.promote_shell_to_agent(ID, LaunchProfile::Codex)?;
    assert!(!owner.fresh_control_session(ID)?);
    let record = ConversationModeRecord {
        conversation_mode: ConversationMode::Conversation,
        ..Default::default()
    };
    record.save(root, ID)?;
    let error = owner
        .apply_conversation_action(root, ID, ConversationAction::Retry)
        .unwrap_err();
    assert_eq!(conversation_failure_kind(&error), "identity_unverified");
    assert!(owner.conversation_cards.is_empty());

    // Only the explicit live shell path gets a first launch. A saved view by
    // itself must keep failing the verification above.
    owner.connection.execute(
        "UPDATE sessions SET cwd=? WHERE id=?",
        rusqlite::params![root.join("missing").to_str().unwrap(), ID],
    )?;
    owner.open_promoted_agent_in_conversation(root, ID, "default")?;
    let error = owner
        .apply_conversation_action(root, ID, ConversationAction::Retry)
        .unwrap_err();
    assert_eq!(conversation_failure_kind(&error), "cwd_unavailable");
    owner.retire_sessions(&[ID.to_owned()]);
    let error = owner
        .apply_conversation_action(root, ID, ConversationAction::Retry)
        .unwrap_err();
    assert_eq!(conversation_failure_kind(&error), "identity_unverified");

    // A different card without runs or a binding reaches launch validation.
    // Stop at an unavailable cwd, before any provider process or config read.
    let fresh = tempfile::tempdir()?;
    let mut first = setup(fresh.path())?;
    record.save(fresh.path(), ID)?;
    first.connection.execute(
        "UPDATE sessions SET cwd=? WHERE id=?",
        rusqlite::params![fresh.path().join("missing").to_str().unwrap(), ID],
    )?;
    let error = first
        .apply_conversation_action(fresh.path(), ID, ConversationAction::Retry)
        .unwrap_err();
    assert_eq!(conversation_failure_kind(&error), "cwd_unavailable");
    assert!(first.runs(ID)?.is_empty());
    Ok(())
}

#[cfg(feature = "conversation-fake")]
#[test]
fn orderly_quit_closes_the_bound_run_without_marking_new_activity() -> Result<()> {
    let _guard = LIVE_CARD.lock().unwrap();
    let dir = tempfile::tempdir()?;
    let mut owner = live(dir.path())?;
    let run = owner.conversation_cards[ID].conversation_run_id.clone().unwrap();
    let previous = owner.session(ID)?.unwrap().last_activity_at;
    owner.save_quit_drafts(dir.path())?;
    owner.shutdown_conversations(true)?;
    let finished = owner.runs(ID)?.into_iter().find(|r| r.id == run).unwrap();
    assert_eq!(finished.status, "exited");
    assert_eq!(finished.exit_code, Some(0));
    assert_eq!(owner.session(ID)?.unwrap().last_activity_at, previous);
    assert_eq!(ConversationModeRecord::load(dir.path(), ID)?.draft.unwrap().text, "/project/src");
    Ok(())
}

#[cfg(feature = "conversation-fake")]
#[test]
fn quit_workers_stop_in_parallel_even_if_one_fails() -> Result<()> {
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir()?;
    let mut owner = setup(dir.path())?;
    owner.composer_v1 = false;
    for i in 0..4 {
        let id = format!("parallel-quit-{i}");
        let mut stored = owner.session(ID)?.unwrap();
        stored.kind = "shell".into();
        stored.id = id.clone();
        let adapter = conversation::fake::FakeAdapter::scripted(vec![])
            .switch_fault(false, Duration::from_millis(500), i == 1);
        let card = ConversationCard::local_fixture(
            stored,
            fake_conversation_history_path(dir.path(), &id),
            &ConversationModeRecord::default(),
            Some(adapter),
        )?;
        owner.conversation_cards.insert(id, card);
    }
    let start = Instant::now();
    let error = owner.shutdown_conversations(true).unwrap_err();
    assert!(error.to_string().contains("parallel-quit-1"));
    assert!(start.elapsed() < Duration::from_millis(1600));
    for card in owner.conversation_cards.values() {
        assert!(card.worker.send_command(conversation::WorkerCommand::Poll).is_err());
    }
    assert_eq!(
        owner.shutdown_conversations(true).unwrap_err().to_string(),
        error.to_string()
    );
    Ok(())
}

#[cfg(feature = "conversation-fake")]
#[test]
fn quit_workers_include_asynchronously_retired_card() -> Result<()> {
    let _guard = LIVE_CARD.lock().unwrap();
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir()?;
    let mut owner = setup(dir.path())?;
    let mut stored = owner.session(ID)?.unwrap();
    stored.kind = "shell".into();
    let adapter = conversation::fake::FakeAdapter::scripted(vec![]).switch_fault(
        false,
        Duration::from_millis(800),
        true,
    );
    let card = ConversationCard::local_fixture(
        stored,
        fake_conversation_history_path(dir.path(), ID),
        &ConversationModeRecord::default(),
        Some(adapter),
    )?;
    owner.conversation_cards.insert(ID.into(), card);
    let start = Instant::now();
    owner.retire_sessions(&[ID.to_owned()]);
    assert!(start.elapsed() < Duration::from_millis(400));
    assert!(owner.conversation_cards.is_empty());
    let error = owner.shutdown_conversations(true).unwrap_err();
    assert!(error.to_string().contains(ID));
    assert!(start.elapsed() >= Duration::from_millis(800));
    assert_eq!(
        owner.shutdown_conversations(true).unwrap_err().to_string(),
        error.to_string()
    );
    Ok(())
}
