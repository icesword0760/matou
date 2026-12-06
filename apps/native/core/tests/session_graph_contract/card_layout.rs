use super::*;
use matou_native_core::{
    hierarchy::{
        BootstrapWindowInput, HierarchyIds, bootstrap_window,
        canvas::{CreateCanvasInput, CreateShellSiblingInput, create_canvas, create_shell_sibling},
        cards::{RemoveScope, RemoveSessionBranchInput, remove_branch},
        focus_session, select_scene,
        tasks::{CreateTaskInput, SelectTaskInput, create_task, select_task},
        workspaces::{
            CreateWorkspaceInput, SelectWorkspaceInput, create_workspace, select_workspace,
        },
    },
    session_graph::{
        CardSortMode, DYNAMIC_CARD_SORT_PREFERENCE_KEY, RecordInteractionInput,
        ReorderSessionCardsInput, SetSessionCardWidthInput, read_card_sort_mode,
        read_dynamic_card_sort, record_interaction, reorder_session_cards, set_card_sort_mode,
        set_dynamic_card_sort, set_session_card_width,
    },
    storage::migrate,
};
use rusqlite::params;

fn command(id: &str) -> CommandMetadata {
    CommandMetadata {
        command_id: id.into(),
        command_type: id.into(),
        request_hash: id.into(),
        causation_id: None,
        correlation_id: None,
    }
}

fn layout_db() -> Result<Connection> {
    let mut db = Connection::open_in_memory()?;
    configure_connection(&db)?;
    migrate(&mut db, 1)?;
    Ok(db)
}

fn seed_scene(db: &mut Connection, scene: &str) -> Result<()> {
    let ids = HierarchyIds {
        workspace_id: format!("workspace-{scene}"),
        execution_context_id: format!("context-{scene}"),
        task_id: format!("task-{scene}"),
        scene_id: scene.into(),
        root_node_id: format!("root-{scene}"),
        session_id: format!("{scene}-first"),
        mount_id: format!("mount-{scene}"),
    };
    let window_id = format!("window-{scene}");
    let root_directory = format!("/tmp/workspace-{scene}");
    if scene == "a" {
        bootstrap_window(
            db,
            &command(scene),
            &BootstrapWindowInput {
                window_id,
                default_root_directory: root_directory,
                default_name: scene.into(),
                now: 2,
            },
            &ids,
            "Default task",
            2,
        )?;
    } else {
        create_workspace(
            db,
            &command(scene),
            &CreateWorkspaceInput {
                window_id,
                root_directory,
                name: scene.into(),
                navigation: None,
                now: 2,
            },
            &ids,
            "Default task",
            2,
        )?;
    }
    Ok(())
}

fn add_card(db: &mut Connection, scene: &str, id: &str, parent: Option<&str>) -> Result<()> {
    create_shell_sibling(
        db,
        &command(id),
        &CreateShellSiblingInput {
            window_id: format!("window-{scene}"),
            scene_id: scene.into(),
            source_session_id: format!("{scene}-first"),
            parent_session_id: parent.map(str::to_owned),
            execution_context_id: None,
            title: Some(id.into()),
            navigation: Some("preserve".into()),
            now: 3,
        },
        &CanvasIds {
            scene_id: scene.into(),
            root_node_id: format!("root-{id}"),
            secondary_node_id: format!("node-{id}"),
            session_id: id.into(),
            mount_id: format!("mount-{id}"),
            relation_id: format!("relation-{id}"),
        },
        &CanvasMessages {
            new_canvas: "Shell",
            duplicate_scene_name: "Duplicate canvas",
            workspace_path_invalid: "Unavailable workspace",
            detached_session_must_return: "Detached session must return",
        },
        3,
    )?;
    Ok(())
}

fn ids(graph: &Value) -> Vec<&str> {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["sessionId"].as_str().unwrap())
        .collect()
}

fn create_second_canvas(db: &mut Connection) -> Result<()> {
    create_canvas(
        db,
        &command("create-canvas-b"),
        &CreateCanvasInput {
            window_id: "window-a".into(),
            task_id: "task-a".into(),
            title: None,
            navigation: Some("preserve".into()),
            now: 4,
        },
        &CanvasIds {
            scene_id: "b".into(),
            root_node_id: "root-b".into(),
            secondary_node_id: "node-b".into(),
            session_id: "b-first".into(),
            mount_id: "mount-b".into(),
            relation_id: "relation-b".into(),
        },
        &CanvasMessages {
            new_canvas: "Shell",
            duplicate_scene_name: "Duplicate canvas",
            workspace_path_invalid: "Unavailable workspace",
            detached_session_must_return: "Detached session must return",
        },
        4,
    )?;
    Ok(())
}

fn record_submit(db: &mut Connection, session: &str, now: i64) -> Result<i64> {
    let result = record_interaction(
        db,
        &command(&format!("submit-{session}-{now}")),
        &RecordInteractionInput {
            session_id: session.into(),
            interaction_kind: "submit".into(),
            defer_ordering: None,
            now,
        },
        "Invalid interaction",
        now,
    )?;
    Ok(result["sequence"].as_i64().unwrap())
}

fn interaction_sequences(db: &Connection, session: &str) -> Result<(i64, i64)> {
    Ok(db.query_row(
        "SELECT last_user_interaction_seq, pending_user_interaction_seq
         FROM session_canvas_memberships WHERE session_id = ?",
        [session],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

#[test]
fn switching_canvas_settles_only_the_departing_windows_focused_card() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    add_card(&mut db, "a", "a-recent", None)?;
    add_card(&mut db, "a", "a-other-window", None)?;
    focus_session(&mut db, "window-a", "a", "a-recent", 4, "wrong canvas")?;
    let departing = record_submit(&mut db, "a-recent", 4)?;
    create_second_canvas(&mut db)?;
    assert_eq!(interaction_sequences(&db, "a-recent")?, (0, departing));

    select_scene(&mut db, "window-b", "b", 5)?;
    add_card(&mut db, "b", "b-recent", None)?;
    focus_session(&mut db, "window-b", "b", "b-recent", 5, "wrong canvas")?;
    let entering = record_submit(&mut db, "b-recent", 5)?;
    focus_session(
        &mut db,
        "window-c",
        "a",
        "a-other-window",
        5,
        "wrong canvas",
    )?;
    let other_window = record_submit(&mut db, "a-other-window", 5)?;
    let before = project_scene_graph(&db, "b", Some("window-b"))?;
    assert_eq!(ids(&before), ["b-first", "b-recent"]);
    let before = project_scene_graph(&db, "a", Some("window-a"))?;
    assert_eq!(ids(&before), ["a-first", "a-recent", "a-other-window"]);

    select_scene(&mut db, "window-a", "a", 6)?;
    assert_eq!(interaction_sequences(&db, "a-recent")?, (0, departing));
    select_scene(&mut db, "window-a", "b", 7)?;
    assert_eq!(interaction_sequences(&db, "a-recent")?, (departing, 0));
    let updated_at: i64 = db.query_row(
        "SELECT updated_at FROM session_canvas_memberships WHERE session_id = 'a-recent'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(updated_at, 4);
    assert_eq!(
        interaction_sequences(&db, "a-other-window")?,
        (0, other_window)
    );
    assert_eq!(interaction_sequences(&db, "b-recent")?, (0, entering));
    let entered = project_scene_graph(&db, "b", Some("window-a"))?;
    assert_eq!(ids(&entered), ["b-first", "b-recent"]);

    let returned = select_scene(&mut db, "window-a", "a", 8)?;
    assert_eq!(returned.session.unwrap().id, "a-recent");
    let graph = project_scene_graph(&db, "a", Some("window-a"))?;
    assert_eq!(ids(&graph), ["a-recent", "a-first", "a-other-window"]);
    assert_eq!(interaction_sequences(&db, "a-recent")?, (departing, 0));
    Ok(())
}

#[test]
fn switching_task_settles_the_departing_canvas() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    create_task(
        &mut db,
        &command("create-task-b"),
        &CreateTaskInput {
            window_id: "window-a".into(),
            workspace_id: "workspace-a".into(),
            title: Some("Other task".into()),
            navigation: Some("preserve".into()),
            now: 4,
        },
        &HierarchyIds {
            workspace_id: "workspace-a".into(),
            execution_context_id: "context-b".into(),
            task_id: "task-b".into(),
            scene_id: "b".into(),
            root_node_id: "root-b".into(),
            session_id: "b-first".into(),
            mount_id: "mount-b".into(),
        },
        "Task",
        "Unavailable workspace",
        4,
    )?;
    let pending = record_submit(&mut db, "a-first", 5)?;
    assert_eq!(interaction_sequences(&db, "a-first")?, (0, pending));
    let mut selection = SelectTaskInput {
        window_id: "window-a".into(),
        task_id: "task-a".into(),
        now: 6,
    };
    select_task(&mut db, &selection)?;
    assert_eq!(interaction_sequences(&db, "a-first")?, (0, pending));
    selection.task_id = "task-b".into();
    selection.now = 7;
    assert_eq!(select_task(&mut db, &selection)?.scene.unwrap().id, "b");
    assert_eq!(interaction_sequences(&db, "a-first")?, (pending, 0));
    assert_eq!(interaction_sequences(&db, "b-first")?, (0, 0));
    Ok(())
}

#[test]
fn switching_workspace_settles_the_departing_canvas() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    seed_scene(&mut db, "b")?;
    let departing = record_submit(&mut db, "a-first", 5)?;
    let entering = record_submit(&mut db, "b-first", 5)?;
    let mut selection = SelectWorkspaceInput {
        window_id: "window-a".into(),
        workspace_id: "workspace-a".into(),
        now: 6,
    };
    select_workspace(&mut db, &selection)?;
    assert_eq!(interaction_sequences(&db, "a-first")?, (0, departing));
    selection.workspace_id = "workspace-b".into();
    selection.now = 7;
    assert_eq!(
        select_workspace(&mut db, &selection)?.scene.unwrap().id,
        "b"
    );
    assert_eq!(interaction_sequences(&db, "a-first")?, (departing, 0));
    assert_eq!(interaction_sequences(&db, "b-first")?, (0, entering));
    Ok(())
}

#[test]
fn switching_card_settles_pending_and_clicks_alone_do_not_reorder() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    add_card(&mut db, "a", "a-recent", None)?;
    let graph = focus_session(&mut db, "window-a", "a", "a-recent", 4, "wrong canvas")?;
    assert_eq!(ids(&graph), ["a-first", "a-recent"]);
    assert_eq!(interaction_sequences(&db, "a-recent")?, (0, 0));
    let pending = record_submit(&mut db, "a-recent", 5)?;
    assert_eq!(interaction_sequences(&db, "a-recent")?, (0, pending));
    let graph = focus_session(&mut db, "window-a", "a", "a-first", 6, "wrong canvas")?;
    assert_eq!(ids(&graph), ["a-recent", "a-first"]);
    assert_eq!(interaction_sequences(&db, "a-recent")?, (pending, 0));
    assert_eq!(interaction_sequences(&db, "a-first")?, (0, 0));
    Ok(())
}

#[test]
fn failed_canvas_switch_does_not_commit_departing_interaction() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    create_second_canvas(&mut db)?;
    let pending = record_submit(&mut db, "a-first", 5)?;
    db.execute_batch(
        "CREATE TEMP TRIGGER reject_switch BEFORE UPDATE ON window_task_focus
         WHEN NEW.active_scene_id = 'b'
         BEGIN SELECT RAISE(ABORT, 'switch failed'); END;",
    )?;
    let error = select_scene(&mut db, "window-a", "b", 6).unwrap_err();
    assert_eq!(error.to_string(), "switch failed");
    assert_eq!(interaction_sequences(&db, "a-first")?, (0, pending));
    assert_eq!(
        matou_native_core::hierarchy::read_hierarchy(&db, "window-a")?
            .scene
            .unwrap()
            .id,
        "a"
    );
    Ok(())
}

#[test]
fn migration_v37_upgrades_v36_and_enforces_minimum_width() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    let catalog: Vec<Value> = serde_json::from_str(include_str!("../../schema/migrations.json"))?;
    db.execute_batch(
        "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL,
             checksum TEXT NOT NULL, applied_at INTEGER NOT NULL) STRICT;",
    )?;
    for migration in &catalog[..36] {
        db.execute_batch(migration["sql"].as_str().unwrap())?;
        db.execute(
            "INSERT INTO schema_migrations VALUES (?, ?, ?, 1)",
            params![
                migration["version"].as_i64().unwrap(),
                migration["name"].as_str().unwrap(),
                migration["checksum"].as_str().unwrap(),
            ],
        )?;
    }
    configure_connection(&db)?;
    seed_scene(&mut db, "a")?;
    db.execute(
        "INSERT INTO preferences VALUES (?, '{\"enabled\":false}', 2)",
        [DYNAMIC_CARD_SORT_PREFERENCE_KEY],
    )?;
    let old_graph = project_scene_graph(&db, "a", None)?;
    assert!(read_dynamic_card_sort(&db)?);
    assert_eq!(old_graph["dynamicCardSort"], true);
    assert!(old_graph["nodes"][0].get("customWidth").is_none());
    assert_eq!(migrate(&mut db, 3)?.applied_versions, [37]);
    let graph = project_scene_graph(&db, "a", None)?;
    assert!(!read_dynamic_card_sort(&db)?);
    assert_eq!(graph["dynamicCardSort"], false);
    assert!(graph["nodes"][0].get("fixedOrderSeq").is_none());

    for width in [None, Some(260.0), Some(780.0)] {
        db.execute(
            "UPDATE session_canvas_memberships SET custom_width = ?",
            [width],
        )?;
    }
    assert!(
        db.execute(
            "UPDATE session_canvas_memberships SET custom_width = 259.0",
            []
        )
        .is_err()
    );
    db.execute("UPDATE preferences SET value_json = 'invalid json'", [])?;
    assert!(read_dynamic_card_sort(&db)?);
    db.execute("DROP TABLE preferences", [])?;
    assert!(read_dynamic_card_sort(&db)?);
    Ok(())
}

#[test]
fn card_sort_mode_projects_legacy_and_explicit_preferences() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    for (preference, mode, enabled) in [
        (None, "recent-activity", true),
        (Some(r#"{"enabled":true}"#), "recent-activity", true),
        (Some(r#"{"enabled":false}"#), "manual", false),
        (
            Some(r#"{"enabled":false,"mode":"unrecognized"}"#),
            "manual",
            false,
        ),
        (
            Some(r#"{"enabled":false,"mode":"keep-interaction-position"}"#),
            "keep-interaction-position",
            true,
        ),
    ] {
        if let Some(preference) = preference {
            db.execute(
                "INSERT OR REPLACE INTO preferences VALUES (?, ?, 2)",
                params![DYNAMIC_CARD_SORT_PREFERENCE_KEY, preference],
            )?;
        }
        let graph = project_scene_graph(&db, "a", None)?;
        assert_eq!(graph["cardSortMode"], mode);
        assert_eq!(graph["dynamicCardSort"], enabled);
        assert_eq!(read_dynamic_card_sort(&db)?, enabled);
    }
    Ok(())
}

#[test]
fn disabling_dynamic_sort_freezes_all_scenes_levels_and_archived_cards_without_flushing_pending()
-> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    seed_scene(&mut db, "b")?;
    add_card(&mut db, "a", "stopped", None)?;
    add_card(&mut db, "a", "detached", None)?;
    add_card(&mut db, "a", "child-first", Some("a-first"))?;
    add_card(&mut db, "a", "child-recent", Some("a-first"))?;
    add_card(&mut db, "b", "b-recent", None)?;
    db.execute_batch(
        "UPDATE sessions SET status = 'archived', archived_at = 4 WHERE id = 'stopped';
         INSERT INTO scene_windows (id, scene_id, native_window_key, state, created_at, updated_at)
           VALUES ('detached-scene-window', 'a', 'detached-window', 'detached', 4, 4);
         UPDATE session_mounts SET scene_window_id = 'detached-scene-window'
           WHERE session_id = 'detached';
         UPDATE session_canvas_memberships SET last_user_interaction_seq = 10
           WHERE session_id IN ('stopped', 'child-recent', 'b-recent');
         UPDATE session_canvas_memberships SET pending_user_interaction_seq = 100
           WHERE session_id = 'a-first';
         UPDATE runtime_sequences SET value = 100 WHERE name = 'session-user-interaction';",
    )?;
    let before = project_scene_graph(&db, "a", Some("window-a"))?;
    assert_eq!(before["focusedSessionId"], "a-first");
    assert_eq!(
        ids(&before),
        [
            "stopped",
            "a-first",
            "detached",
            "child-recent",
            "child-first"
        ]
    );
    assert_eq!(before["nodes"][0]["archivedAt"], 4);
    assert_eq!(before["nodes"][2]["detachedWindowId"], "detached-window");
    let other = project_scene_graph(&db, "b", None)?;
    assert_eq!(ids(&other), ["b-recent", "b-first"]);

    assert_eq!(
        set_card_sort_mode(
            &mut db,
            &command("keep-position"),
            CardSortMode::KeepInteractionPosition,
            5,
            5
        )?,
        CardSortMode::KeepInteractionPosition,
    );
    assert_eq!(
        read_card_sort_mode(&db)?,
        CardSortMode::KeepInteractionPosition
    );
    let protected = project_scene_graph(&db, "a", Some("window-a"))?;
    let other_protected = project_scene_graph(&db, "b", None)?;
    assert_eq!(ids(&protected), ids(&before));
    assert_eq!(ids(&other_protected), ids(&other));
    assert_eq!(protected["cardSortMode"], "keep-interaction-position");
    assert_eq!(protected["dynamicCardSort"], true);

    db.execute_batch(
        "CREATE TEMP TRIGGER fail_freeze_preference BEFORE INSERT ON preferences
         BEGIN SELECT RAISE(ABORT, 'preference write failed'); END;",
    )?;
    let failure = set_dynamic_card_sort(&mut db, &command("failed-freeze"), false, 5, 5);
    assert_eq!(failure.unwrap_err().to_string(), "preference write failed");
    assert_eq!(project_scene_graph(&db, "a", Some("window-a"))?, protected);
    assert_eq!(project_scene_graph(&db, "b", None)?, other_protected);
    db.execute_batch("DROP TRIGGER fail_freeze_preference;")?;

    assert!(!set_dynamic_card_sort(
        &mut db,
        &command("freeze"),
        false,
        5,
        5
    )?);
    let frozen = project_scene_graph(&db, "a", None)?;
    assert_eq!(frozen["dynamicCardSort"], false);
    assert_eq!(frozen["cardSortMode"], "manual");
    assert_eq!(ids(&frozen), ids(&before));
    let ranks: Vec<_> = frozen["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["fixedOrderSeq"].as_i64().unwrap())
        .collect();
    assert_eq!(ranks, [1, 2, 3, 1, 2]);
    assert_eq!(ids(&project_scene_graph(&db, "b", None)?), ids(&other));
    let seqs = db.query_row(
        "SELECT last_user_interaction_seq, pending_user_interaction_seq
         FROM session_canvas_memberships WHERE session_id = 'a-first'",
        [],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    )?;
    assert_eq!(seqs, (0, 100));

    add_card(&mut db, "a", "new-card", None)?;
    let interaction = record_interaction(
        &mut db,
        &command("interact-new-card"),
        &RecordInteractionInput {
            session_id: "new-card".into(),
            interaction_kind: "submit".into(),
            defer_ordering: Some(false),
            now: 5,
        },
        "Invalid interaction",
        5,
    )?;
    assert_eq!(interaction["sequence"], 101);
    let graph = project_scene_graph(&db, "a", None)?;
    assert_eq!(
        ids(&graph),
        [
            "stopped",
            "a-first",
            "detached",
            "new-card",
            "child-recent",
            "child-first"
        ]
    );
    assert!(graph["nodes"][3].get("fixedOrderSeq").is_none());

    assert!(set_dynamic_card_sort(
        &mut db,
        &command("resume"),
        true,
        6,
        6
    )?);
    let dynamic = project_scene_graph(&db, "a", None)?;
    assert_eq!(ids(&dynamic)[0], "new-card");
    assert!(!set_dynamic_card_sort(
        &mut db,
        &command("refreeze"),
        false,
        7,
        7
    )?);
    assert_eq!(ids(&project_scene_graph(&db, "a", None)?), ids(&dynamic));
    Ok(())
}

#[test]
fn reorder_persists_order_appends_omitted_siblings_and_rejects_wrong_level() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    seed_scene(&mut db, "b")?;
    add_card(&mut db, "a", "second", None)?;
    add_card(&mut db, "a", "child", Some("a-first"))?;
    let mut input = ReorderSessionCardsInput {
        scene_id: "a".into(),
        parent_session_id: None,
        ordered_session_ids: vec!["second".into(), "a-first".into()],
        now: 5,
    };
    let before = project_scene_graph(&db, "a", None)?;
    assert!(reorder_session_cards(&mut db, &command("dynamic"), &input, None, 5).is_err());
    assert_eq!(project_scene_graph(&db, "a", None)?, before);

    set_dynamic_card_sort(&mut db, &command("freeze"), false, 4, 4)?;
    add_card(&mut db, "a", "new-first", None)?;
    add_card(&mut db, "a", "new-second", None)?;
    let expected = ["second", "a-first", "new-first", "new-second", "child"];
    let graph = reorder_session_cards(&mut db, &command("drag"), &input, None, 5)?;
    assert_eq!(ids(&graph), expected);
    assert_eq!(graph["nodes"][2]["fixedOrderSeq"], 3);
    assert_eq!(graph["nodes"][3]["fixedOrderSeq"], 4);

    for invalid in ["second", "child", "b-first", "missing"] {
        input.ordered_session_ids = vec!["second".into(), invalid.into()];
        assert!(
            reorder_session_cards(
                &mut db,
                &command(&format!("invalid-{invalid}")),
                &input,
                None,
                5
            )
            .is_err()
        );
        assert_eq!(project_scene_graph(&db, "a", None)?, graph);
    }
    set_dynamic_card_sort(&mut db, &command("stay-fixed"), false, 6, 6)?;
    assert_eq!(ids(&project_scene_graph(&db, "a", None)?), expected);
    Ok(())
}

#[test]
fn width_persists_clears_and_survives_node_only_promotion() -> Result<()> {
    let mut db = layout_db()?;
    seed_scene(&mut db, "a")?;
    add_card(&mut db, "a", "parent", Some("a-first"))?;
    add_card(&mut db, "a", "child", Some("parent"))?;
    add_card(&mut db, "a", "other-root", None)?;
    set_dynamic_card_sort(&mut db, &command("freeze"), false, 4, 4)?;

    let mut input = SetSessionCardWidthInput {
        scene_id: "a".into(),
        session_id: "child".into(),
        custom_width: Some(780.0),
        now: 5,
    };
    let graph = set_session_card_width(&mut db, &command("width"), &input, None, 5)?;
    assert_eq!(graph["nodes"][3]["customWidth"], 780.0);
    for width in [250.0, f64::NAN, f64::INFINITY] {
        input.custom_width = Some(width);
        assert!(
            set_session_card_width(&mut db, &command("invalid-width"), &input, None, 5).is_err()
        );
        assert_eq!(project_scene_graph(&db, "a", None)?, graph);
    }
    input.scene_id = "wrong-scene".into();
    input.custom_width = Some(900.0);
    assert!(
        set_session_card_width(&mut db, &command("wrong-width-scene"), &input, None, 5).is_err()
    );
    input.scene_id = "a".into();

    for (removed, parent) in [("parent", Some("a-first")), ("a-first", None)] {
        let result = remove_branch(
            &mut db,
            &command(&format!("remove-{removed}")),
            &RemoveSessionBranchInput {
                window_id: "window-a".into(),
                scene_id: "a".into(),
                session_id: removed.into(),
                scope: RemoveScope::NodeOnly,
                now: 6,
            },
            6,
        )?;
        let node = &result["graph"]["nodes"].as_array().unwrap().last().unwrap();
        assert_eq!(node["sessionId"], "child");
        assert_eq!(node["parentSessionId"].as_str(), parent);
        assert_eq!(node["customWidth"], 780.0);
        assert!(node.get("fixedOrderSeq").is_none());
        if parent.is_some() {
            reorder_session_cards(
                &mut db,
                &command("rank-promoted-child"),
                &ReorderSessionCardsInput {
                    scene_id: "a".into(),
                    parent_session_id: parent.map(str::to_owned),
                    ordered_session_ids: vec!["child".into()],
                    now: 6,
                },
                None,
                6,
            )?;
        }
    }
    input.custom_width = None;
    let cleared = set_session_card_width(&mut db, &command("clear"), &input, None, 7)?;
    assert_eq!(ids(&cleared), ["other-root", "child"]);
    assert!(cleared["nodes"][1].get("customWidth").is_none());
    Ok(())
}
