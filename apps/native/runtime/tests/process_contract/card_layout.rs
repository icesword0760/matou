use super::*;
use matou_native_core::{
    hierarchy::{
        HierarchyIds,
        canvas::{CanvasIds, CanvasMessages, CreateShellSiblingInput, create_shell_sibling},
        workspaces::{CreateWorkspaceInput, create_workspace},
    },
    session_graph::{RecordInteractionInput, record_interaction},
    storage::{CommandMetadata, configure_connection},
};
use serde_json::Value;
use std::collections::BTreeSet;

fn card_ids(graph: &Value) -> Vec<&str> {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["sessionId"].as_str().unwrap())
        .collect()
}

fn graph_after(child: &mut RuntimeChild, accept: impl Fn(&Value) -> bool) -> Result<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.event(deadline, true)? {
            Event::Graph(graph) if accept(&graph) => return Ok(graph),
            Event::Diagnostic(error) => bail!("card layout: {error}"),
            Event::Closed => bail!("host closed while waiting for card layout"),
            _ => {}
        }
    }
}

fn shutdown(child: &mut RuntimeChild) -> Result<()> {
    child.send(Command::Shutdown)?;
    let diagnostics = child.closed()?;
    let (status, stderr) = child.wait()?;
    ensure!(
        status.success() && diagnostics.is_empty(),
        "{diagnostics:?}: {stderr}"
    );
    Ok(())
}

fn interaction_sequences(db: &Connection, session: &str) -> Result<(i64, i64)> {
    Ok(db.query_row(
        "SELECT last_user_interaction_seq, pending_user_interaction_seq
         FROM session_canvas_memberships WHERE session_id = ?",
        [session],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

fn queue_shell_interaction(child: &mut RuntimeChild, db: &Connection) -> Result<i64> {
    child.input_bytes(b"printf '%s\\n' SETTLE_ON_EXIT")?;
    child.input_bytes(b"\r")?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.event(deadline, true)? {
            Event::Frame {
                session_id, screen, ..
            } if session_id == child.session && screen_has_line(&screen, "SETTLE_ON_EXIT") => break,
            Event::Diagnostic(error) => bail!("terminal input: {error}"),
            Event::Closed => bail!("host closed while waiting for terminal input"),
            _ => {}
        }
    }
    let (last, pending) = interaction_sequences(db, &child.session)?;
    assert_eq!(last, 0);
    assert!(pending > 0);
    Ok(pending)
}

fn navigation_graph(child: &mut RuntimeChild) -> Result<(String, Value)> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.event(deadline, true)? {
            Event::Navigation {
                hierarchy, graph, ..
            } => {
                return Ok((hierarchy.scene.context("navigation scene")?.id, graph));
            }
            Event::NavigationFailed { message, .. } | Event::Diagnostic(message) => {
                bail!("{message}")
            }
            Event::Closed => bail!("host closed while waiting for navigation"),
            _ => {}
        }
    }
}

#[test]
fn returning_to_a_canvas_shows_order_from_terminal_input_without_another_click() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    let original_scene = child.scene.clone();
    let first_session = child.session.clone();
    child.send(Command::CreateCanvas {
        task_id: child.task.clone(),
    })?;
    let (other_scene, other_graph) = navigation_graph(&mut child)?;
    assert_ne!(other_scene, original_scene);
    child.send(Command::SelectScene {
        scene_id: original_scene.clone(),
    })?;
    assert_eq!(navigation_graph(&mut child)?.0, original_scene);
    child.send(Command::CreateShellSibling {
        scene_id: original_scene.clone(),
        source_session_id: first_session.clone(),
        parent_session_id: None,
    })?;
    let (_, before) = navigation_graph(&mut child)?;
    child.session = before["focusedSessionId"]
        .as_str()
        .context("focused sibling")?
        .into();
    assert_eq!(
        card_ids(&before),
        [first_session.as_str(), child.session.as_str()]
    );

    let db = startup::open_read_only(&child.data.join("matou.sqlite"))?;
    let pending = queue_shell_interaction(&mut child, &db)?;
    child.send(Command::SelectScene {
        scene_id: other_scene.clone(),
    })?;
    let (entered, after) = navigation_graph(&mut child)?;
    assert_eq!(entered, other_scene);
    assert_eq!(card_ids(&after), card_ids(&other_graph));
    assert_eq!(interaction_sequences(&db, &child.session)?, (pending, 0));

    child.send(Command::SelectScene {
        scene_id: original_scene.clone(),
    })?;
    let (returned, graph) = navigation_graph(&mut child)?;
    assert_eq!(returned, original_scene);
    assert_eq!(
        card_ids(&graph),
        [child.session.as_str(), first_session.as_str()]
    );
    shutdown(&mut child)
}

#[test]
fn clean_exit_settles_pending_across_windows_before_backup_and_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    let database = child.data.join("matou.sqlite");
    let mut db = Connection::open(&database)?;
    configure_connection(&db)?;
    let main_session = child.session.clone();
    let main_pending = queue_shell_interaction(&mut child, &db)?;

    let other_directory = root.path().join("other-workspace");
    fs::create_dir(&other_directory)?;
    let other = HierarchyIds {
        workspace_id: "other-workspace".into(),
        execution_context_id: "other-context".into(),
        task_id: "other-task".into(),
        scene_id: "other-scene".into(),
        root_node_id: "other-root".into(),
        session_id: "other-session".into(),
        mount_id: "other-mount".into(),
    };
    let command = |kind: &str| CommandMetadata {
        command_id: kind.into(),
        command_type: kind.into(),
        request_hash: kind.into(),
        causation_id: None,
        correlation_id: None,
    };
    create_workspace(
        &mut db,
        &command("test.other-workspace"),
        &CreateWorkspaceInput {
            window_id: "other-window".into(),
            root_directory: other_directory.to_string_lossy().into_owned(),
            name: "Other workspace".into(),
            navigation: None,
            now: 1,
        },
        &other,
        "Task",
        1,
    )?;
    let interaction = record_interaction(
        &mut db,
        &command("test.other-interaction"),
        &RecordInteractionInput {
            session_id: other.session_id.clone(),
            interaction_kind: "submit".into(),
            defer_ordering: None,
            now: 2,
        },
        "Invalid interaction",
        2,
    )?;
    let other_pending = interaction["sequence"].as_i64().context("other sequence")?;
    assert_eq!(
        interaction_sequences(&db, &other.session_id)?,
        (0, other_pending)
    );
    drop(db);

    shutdown(&mut child)?;
    let backup = BackupService::new(&child.data)?
        .list_valid()?
        .into_iter()
        .find(|backup| backup.reason == BackupReason::CleanExit)
        .context("clean exit backup")?;
    for path in [database, backup.path] {
        let db = startup::open_read_only(&path)?;
        assert_eq!(
            interaction_sequences(&db, &main_session)?,
            (main_pending, 0)
        );
        assert_eq!(
            interaction_sequences(&db, &other.session_id)?,
            (other_pending, 0)
        );
        let count: i64 = db.query_row(
            "SELECT count(*) FROM session_canvas_memberships WHERE pending_user_interaction_seq > 0",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(count, 0);
    }

    let mut child = RuntimeChild::spawn(root.path())?;
    let restored = child.connect_graph()?;
    assert_eq!(restored["nodes"][0]["sessionId"], main_session);
    assert_eq!(restored["nodes"][0]["lastUserInteractionSeq"], main_pending);
    shutdown(&mut child)
}

#[test]
fn shutdown_logs_a_failed_settlement_and_still_exits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    let db = Connection::open(child.data.join("matou.sqlite"))?;
    let pending = queue_shell_interaction(&mut child, &db)?;
    db.execute_batch(
        "CREATE TRIGGER reject_exit_settlement BEFORE UPDATE OF pending_user_interaction_seq
         ON session_canvas_memberships WHEN OLD.pending_user_interaction_seq > 0
         BEGIN SELECT RAISE(ABORT, 'test settlement write failed'); END;",
    )?;
    child.send(Command::Shutdown)?;
    let diagnostics = child.closed()?;
    let (status, stderr) = child.wait()?;
    assert!(
        status.success() && diagnostics.is_empty(),
        "{diagnostics:?}: {stderr}"
    );
    assert!(
        stderr.contains(
            "Could not settle pending interactions at shutdown: test settlement write failed"
        ),
        "{stderr}"
    );
    assert_eq!(interaction_sequences(&db, &child.session)?, (0, pending));
    Ok(())
}

fn startup_recovery_sets(
    child: &mut RuntimeChild,
    automatic_count: usize,
    deferred_count: usize,
) -> Result<(BTreeSet<String>, BTreeSet<String>)> {
    use matou_native_runtime::host::RecoveryState;

    let mut automatic = BTreeSet::new();
    let mut deferred = BTreeSet::new();
    let deadline = Instant::now() + TIMEOUT;
    while automatic.len() < automatic_count || deferred.len() < deferred_count {
        match child.event(deadline, true)? {
            Event::Frame {
                session_id, screen, ..
            } if screen_has_line(&screen, PROMPT) => {
                automatic.insert(session_id);
            }
            Event::Recovery {
                session_id,
                state: RecoveryState::Deferred,
                ..
            } => {
                deferred.insert(session_id);
            }
            Event::Diagnostic(error) => bail!("startup recovery: {error}"),
            Event::Closed => bail!("host closed during startup recovery"),
            _ => {}
        }
    }
    Ok((automatic, deferred))
}

#[test]
fn startup_recovers_the_sixteen_most_recently_active_sessions() -> Result<()> {
    let root = tempfile::tempdir()?;
    let no_shell = root.path().join("missing-shell");
    let mut seed = RuntimeChild::spawn_configured(root.path(), "", &no_shell, None)?;
    seed.ready()?;
    seed.expect_diagnostic("missing-shell")?;
    let database = seed.data.join("matou.sqlite");
    let mut db = Connection::open(&database)?;
    configure_connection(&db)?;
    let mut session_ids = Vec::new();
    for index in 1..=20 {
        let card = if index == 1 {
            seed.session.clone()
        } else {
            format!("recovery-sort-{index:02}")
        };
        if index != 1 {
            create_shell_sibling(
                &mut db,
                &CommandMetadata {
                    command_id: card.clone(),
                    command_type: "test.create-recovery-card".into(),
                    request_hash: card.clone(),
                    causation_id: None,
                    correlation_id: None,
                },
                &CreateShellSiblingInput {
                    window_id: "main-window-1".into(),
                    scene_id: seed.scene.clone(),
                    source_session_id: seed.session.clone(),
                    parent_session_id: None,
                    execution_context_id: None,
                    title: None,
                    navigation: Some("preserve".into()),
                    now: 1,
                },
                &CanvasIds {
                    scene_id: seed.scene.clone(),
                    session_id: card.clone(),
                    root_node_id: format!("root-{index}"),
                    secondary_node_id: format!("node-{index}"),
                    mount_id: format!("mount-{index}"),
                    relation_id: format!("relation-{index}"),
                },
                &CanvasMessages {
                    new_canvas: "Canvas",
                    duplicate_scene_name: "Duplicate",
                    workspace_path_invalid: "Unavailable",
                    detached_session_must_return: "Detached card",
                },
                1,
            )?;
        }
        db.execute(
            "UPDATE sessions SET created_at = 1, last_activity_at = ?1, work_status = 'interrupted' WHERE id = ?2",
            (100 + index, &card),
        )?;
        db.execute(
            "INSERT INTO session_runs (id, session_id, ordinal, runtime_generation, profile, status, cols, rows, started_at, ended_at)
             VALUES (?1, ?2, 1, 'older-runtime', 'shell', 'interrupted', 80, 24, 1, 1)",
            (format!("saved-run-{index}"), &card),
        )?;
        db.execute(
            "UPDATE session_canvas_memberships SET pending_user_interaction_seq = ?1, updated_at = ?2 WHERE session_id = ?3",
            (index, 41 - index, &card),
        )?;
        session_ids.push(card);
    }
    db.execute(
        "UPDATE sessions SET cwd = ? WHERE id = ?",
        (
            root.path().join("old-directory").to_string_lossy(),
            &session_ids[19],
        ),
    )?;
    let membership_times = |db: &Connection| -> Result<Vec<(i64, i64, i64)>> {
        let mut query = db.prepare(
            "SELECT updated_at, last_user_interaction_seq, pending_user_interaction_seq
             FROM session_canvas_memberships ORDER BY sibling_created_seq",
        )?;
        Ok(query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let expected_memberships: Vec<_> = membership_times(&db)?
        .into_iter()
        .map(|(updated_at, last, pending)| {
            (updated_at, if pending > 0 { pending } else { last }, 0)
        })
        .collect();
    let recent_ids = |db: &Connection| -> Result<BTreeSet<String>> {
        let mut query =
            db.prepare("SELECT id FROM sessions ORDER BY last_activity_at DESC, id LIMIT 16")?;
        Ok(query
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let activity_times = |db: &Connection| -> Result<Vec<i64>> {
        let mut query = db.prepare("SELECT last_activity_at FROM sessions WHERE id = ?")?;
        Ok(session_ids
            .iter()
            .map(|id| query.query_row([id], |row| row.get(0)))
            .collect::<rusqlite::Result<_>>()?)
    };
    let expected = recent_ids(&db)?;
    let activity_before = activity_times(&db)?;
    let all: BTreeSet<_> = session_ids.iter().cloned().collect();
    let labels = |set: &BTreeSet<String>| {
        session_ids
            .iter()
            .enumerate()
            .filter_map(|(index, id)| set.contains(id).then_some(index + 1))
            .collect::<Vec<_>>()
    };
    shutdown(&mut seed)?;
    let memberships_after_exit = membership_times(&db)?;
    println!(
        "matching membership timestamps after exit: {}/20",
        memberships_after_exit
            .iter()
            .zip(&expected_memberships)
            .filter(|(actual, expected)| actual.0 == expected.0)
            .count()
    );

    assert_eq!(memberships_after_exit, expected_memberships);
    let mut child = RuntimeChild::spawn(root.path())?;
    for boot in 1..=2 {
        child.connect()?;
        let (automatic, deferred) = startup_recovery_sets(&mut child, 16, 4)?;
        let activity_after = activity_times(&db)?;
        println!(
            "automatic boot {boot}: expected {:?}; started {:?}; deferred {:?}",
            labels(&expected),
            labels(&automatic),
            labels(&deferred)
        );
        println!("last_activity_at before boot {boot}: {activity_before:?}");
        println!("last_activity_at after boot {boot}:  {activity_after:?}");
        assert_eq!(automatic, expected);
        assert_eq!(deferred, all.difference(&expected).cloned().collect());
        assert_eq!(activity_after, activity_before);
        if boot == 1 {
            let cwd: String = db.query_row(
                "SELECT cwd FROM sessions WHERE id = ?",
                [&session_ids[19]],
                |row| row.get(0),
            )?;
            assert_eq!(
                Path::new(&cwd).canonicalize()?,
                seed.workspace.canonicalize()?
            );
            shutdown(&mut child)?;
            child = RuntimeChild::spawn(root.path())?;
        }
    }

    let manual_session = &session_ids[0];
    let activity = |db: &Connection| -> Result<i64> {
        Ok(db.query_row(
            "SELECT last_activity_at FROM sessions WHERE id = ?",
            [manual_session],
            |row| row.get(0),
        )?)
    };
    let old_activity = activity(&db)?;
    child.send(Command::RetryRecovery {
        session_id: manual_session.clone(),
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.event(deadline, true)? {
            Event::Frame {
                session_id, screen, ..
            } if &session_id == manual_session && screen_has_line(&screen, PROMPT) => break,
            Event::Diagnostic(error) => bail!("manual recovery: {error}"),
            Event::Closed => bail!("host closed during manual recovery"),
            _ => {}
        }
    }
    let manual_activity = activity(&db)?;
    assert!(manual_activity > old_activity);
    let expected_after_manual = recent_ids(&db)?;
    assert!(expected_after_manual.contains(manual_session));
    shutdown(&mut child)?;
    let after_quit = activity(&db)?;
    let mut restarted = RuntimeChild::spawn(root.path())?;
    restarted.connect()?;
    let (automatic, deferred) = startup_recovery_sets(&mut restarted, 16, 4)?;
    println!(
        "after manual recovery: expected {:?}, actual {:?}; deferred {:?}; activity advanced={}, changed again on exit={}",
        labels(&expected_after_manual),
        labels(&automatic),
        labels(&deferred),
        manual_activity > old_activity,
        after_quit != manual_activity
    );
    assert_eq!(
        after_quit, manual_activity,
        "app exit must preserve the manual recovery time"
    );
    let mut activity_after_manual = activity_before;
    activity_after_manual[0] = manual_activity;
    assert_eq!(activity_times(&db)?, activity_after_manual);
    assert!(automatic.contains(manual_session));
    assert_eq!(automatic, expected_after_manual);
    assert_eq!(
        deferred,
        all.difference(&expected_after_manual).cloned().collect()
    );
    shutdown(&mut restarted)
}

#[test]
fn card_sort_reorder_and_width_survive_runtime_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    let scene_id = child.scene.clone();
    let session_id = child.session.clone();
    child.send(Command::CreateShellSibling {
        scene_id: scene_id.clone(),
        source_session_id: session_id.clone(),
        parent_session_id: None,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    let before = loop {
        match child.event(deadline, true)? {
            Event::Navigation { graph, .. } if card_ids(&graph).len() == 2 => break graph,
            Event::NavigationFailed { message, .. } | Event::Diagnostic(message) => {
                bail!("{message}")
            }
            _ => {}
        }
    };
    assert_eq!(before["dynamicCardSort"], true);
    let mut reordered: Vec<String> = card_ids(&before).into_iter().map(str::to_owned).collect();
    reordered.reverse();

    child.send(Command::SetCardDynamicSort {
        request_id: 1,
        enabled: false,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::CardDynamicSortResult {
            request_id,
            enabled,
            error,
        } = child.event(deadline, true)?
        {
            assert_eq!((request_id, enabled, error), (1, false, None));
            break;
        }
    }
    let frozen = graph_after(&mut child, |graph| graph["dynamicCardSort"] == false)?;
    assert_eq!(card_ids(&frozen), card_ids(&before));
    child.send(Command::ReorderSessionCards {
        scene_id: scene_id.clone(),
        parent_session_id: None,
        ordered_session_ids: reordered.clone(),
    })?;
    graph_after(&mut child, |graph| card_ids(graph) == reordered)?;
    child.send(Command::SetSessionCardWidth {
        scene_id: scene_id.clone(),
        session_id: session_id.clone(),
        custom_width: Some(780.0),
    })?;
    graph_after(&mut child, |graph| {
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|node| node["sessionId"] == session_id && node["customWidth"] == 780.0)
    })?;
    shutdown(&mut child)?;

    let mut child = RuntimeChild::spawn(root.path())?;
    let restored = child.connect_graph()?;
    assert_eq!(restored["dynamicCardSort"], false);
    assert_eq!(card_ids(&restored), reordered);
    let position = reordered.iter().position(|id| id == &session_id).unwrap();
    assert_eq!(restored["nodes"][position]["customWidth"], 780.0);
    child.send(Command::SetSessionCardWidth {
        scene_id,
        session_id,
        custom_width: None,
    })?;
    graph_after(&mut child, |graph| {
        graph["nodes"][position].get("customWidth").is_none()
    })?;
    shutdown(&mut child)?;

    let mut child = RuntimeChild::spawn(root.path())?;
    let restored = child.connect_graph()?;
    assert_eq!(card_ids(&restored), reordered);
    assert!(restored["nodes"][position].get("customWidth").is_none());
    shutdown(&mut child)
}

#[test]
fn third_card_sort_mode_acknowledges_and_survives_runtime_restart() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    use matou_native_core::session_graph::CardSortMode;
    child.send(Command::SetCardSortMode {
        request_id: 27,
        mode: CardSortMode::KeepInteractionPosition,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::CardSortModeResult {
            request_id,
            mode,
            error,
        } = child.event(deadline, true)?
        {
            assert_eq!(
                (request_id, mode, error),
                (27, CardSortMode::KeepInteractionPosition, None)
            );
            break;
        }
    }
    let graph = graph_after(&mut child, |graph| {
        graph["cardSortMode"] == "keep-interaction-position"
    })?;
    assert_eq!(graph["dynamicCardSort"], true);
    shutdown(&mut child)?;

    let mut child = RuntimeChild::spawn(root.path())?;
    let restored = child.connect_graph()?;
    assert_eq!(restored["cardSortMode"], "keep-interaction-position");
    assert_eq!(restored["dynamicCardSort"], true);
    shutdown(&mut child)
}

#[test]
fn protected_card_focus_echoes_each_request_and_identifies_a_failed_focus() -> Result<()> {
    let root = tempfile::tempdir()?;
    let mut child = RuntimeChild::spawn(root.path())?;
    child.hello()?;
    let scene_id = child.scene.clone();
    let a = child.session.clone();
    child.send(Command::CreateShellSibling {
        scene_id: scene_id.clone(),
        source_session_id: a.clone(),
        parent_session_id: None,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    let b = loop {
        if let Event::Navigation { graph, .. } = child.event(deadline, true)?
            && card_ids(&graph).len() == 2
        {
            break card_ids(&graph)
                .into_iter()
                .find(|id| *id != a)
                .unwrap()
                .to_owned();
        }
    };
    for (request_id, session_id) in [
        (31, a.clone()),
        (32, b.clone()),
        (33, a.clone()),
        (34, "missing-card".into()),
    ] {
        child.send(Command::FocusSessionCard {
            scene_id: scene_id.clone(),
            session_id,
            request_id,
        })?;
    }
    let deadline = Instant::now() + TIMEOUT;
    let mut replies = Vec::new();
    let mut missing = false;
    while replies.len() < 3 || !missing {
        match child.event(deadline, true)? {
            Event::Navigation { graph, .. } => {
                if let Some(request_id) = graph["cardFocusRequestId"].as_u64() {
                    replies.push((
                        request_id,
                        graph["focusedSessionId"].as_str().unwrap().to_owned(),
                    ));
                }
            }
            Event::CardFocusFailed {
                request_id,
                message,
            } => {
                assert_eq!(request_id, 34);
                assert!(!message.is_empty());
                missing = true;
            }
            Event::Diagnostic(message) => bail!("{message}"),
            _ => {}
        }
    }
    assert_eq!(replies, [(31, a.clone()), (32, b), (33, a)]);
    shutdown(&mut child)
}
