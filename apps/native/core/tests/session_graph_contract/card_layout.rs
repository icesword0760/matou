use super::*;
use matou_native_core::{
    hierarchy::{
        BootstrapWindowInput, HierarchyIds, bootstrap_window,
        canvas::{CreateShellSiblingInput, create_shell_sibling},
        cards::{RemoveScope, RemoveSessionBranchInput, remove_branch},
        workspaces::{CreateWorkspaceInput, create_workspace},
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
