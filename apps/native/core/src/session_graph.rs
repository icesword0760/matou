use crate::fork_source;
use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::storage::{CommandMetadata, DomainCommit, DomainEventInput, execute};

pub const DYNAMIC_CARD_SORT_PREFERENCE_KEY: &str = "canvas.dynamicCardSort";
pub const DB_CUSTOM_WIDTH_MIN: f64 = 260.0;

const STRUCTURAL_PARENT_JOIN: &str = "LEFT JOIN session_relations_current AS structural
         ON structural.from_session_id = membership.session_id
        AND structural.relation_kind IN ('derived-from', 'forked-from')";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CardSortMode {
    Manual,
    #[default]
    RecentActivity,
    KeepInteractionPosition,
}

impl CardSortMode {
    pub fn is_dynamic(self) -> bool {
        self != Self::Manual
    }

    pub fn from_dynamic(enabled: bool) -> Self {
        if enabled {
            Self::RecentActivity
        } else {
            Self::Manual
        }
    }

    pub fn from_json(value: &Value) -> Option<Self> {
        Self::deserialize(value).ok()
    }
}

/// Ordering within a sibling group. Queries must alias the card rows as `membership`.
pub fn card_order_sql(dynamic: bool) -> &'static str {
    if dynamic {
        "membership.last_user_interaction_seq DESC,
         membership.sibling_created_seq ASC, membership.session_id ASC"
    } else {
        "CASE WHEN membership.fixed_order_seq IS NULL THEN 1 ELSE 0 END ASC,
         membership.fixed_order_seq ASC,
         membership.sibling_created_seq ASC, membership.session_id ASC"
    }
}

pub fn read_dynamic_card_sort(connection: &Connection) -> Result<bool> {
    Ok(read_card_sort_mode(connection)?.is_dynamic())
}

pub fn read_card_sort_mode(connection: &Connection) -> Result<CardSortMode> {
    if !has_card_layout(connection)? {
        return Ok(CardSortMode::default());
    }
    read_card_sort_preference(connection)
}

fn read_card_sort_preference(connection: &Connection) -> Result<CardSortMode> {
    if !has_table(connection, "preferences")? {
        return Ok(CardSortMode::default());
    }
    let preference: Option<String> = connection
        .query_row(
            "SELECT value_json FROM preferences WHERE key = ?",
            [DYNAMIC_CARD_SORT_PREFERENCE_KEY],
            |row| row.get(0),
        )
        .optional()?;
    let preference = preference
        .and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .unwrap_or_default();
    Ok(CardSortMode::from_json(&preference["mode"])
        .or_else(|| {
            preference["enabled"]
                .as_bool()
                .map(CardSortMode::from_dynamic)
        })
        .unwrap_or_default())
}

pub fn set_dynamic_card_sort(
    connection: &mut Connection,
    command: &CommandMetadata,
    enabled: bool,
    now: i64,
    committed_at: i64,
) -> Result<bool> {
    let mode = CardSortMode::from_dynamic(enabled);
    let result =
        write_card_sort_mode(connection, command, mode, now, committed_at, json!(enabled))?;
    Ok(serde_json::from_value(result)?)
}

pub fn set_card_sort_mode(
    connection: &mut Connection,
    command: &CommandMetadata,
    mode: CardSortMode,
    now: i64,
    committed_at: i64,
) -> Result<CardSortMode> {
    let result = write_card_sort_mode(connection, command, mode, now, committed_at, json!(mode))?;
    Ok(serde_json::from_value(result)?)
}

fn write_card_sort_mode(
    connection: &mut Connection,
    command: &CommandMetadata,
    mode: CardSortMode,
    now: i64,
    committed_at: i64,
    receipt: Value,
) -> Result<Value> {
    let result = execute(connection, command, committed_at, |tx, _| {
        if mode == CardSortMode::Manual && read_dynamic_card_sort(tx)? {
            let order = card_order_sql(true);
            // Snapshot the displayed interaction order, leaving pending input alone.
            tx.execute(
                &format!(
                    "WITH ranked AS (
                       SELECT membership.session_id, ROW_NUMBER() OVER (
                         PARTITION BY membership.scene_id, COALESCE(structural.to_session_id, '')
                         ORDER BY {order}
                       ) AS position
                       FROM session_canvas_memberships AS membership
                       {STRUCTURAL_PARENT_JOIN}
                     )
                     UPDATE session_canvas_memberships
                     SET fixed_order_seq = ranked.position
                     FROM ranked WHERE ranked.session_id = session_canvas_memberships.session_id"
                ),
                [],
            )?;
        }
        tx.execute(
            "INSERT INTO preferences (key, value_json, updated_at) VALUES (?, ?, ?)
             ON CONFLICT (key) DO UPDATE SET value_json = excluded.value_json,
               updated_at = excluded.updated_at",
            params![
                DYNAMIC_CARD_SORT_PREFERENCE_KEY,
                json!({"enabled": mode.is_dynamic(), "mode": mode}).to_string(),
                now
            ],
        )?;
        Ok(receipt)
    })?;
    Ok(result.result)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReorderSessionCardsInput {
    pub scene_id: String,
    pub parent_session_id: Option<String>,
    pub ordered_session_ids: Vec<String>,
    pub now: i64,
}

pub fn reorder_session_cards(
    connection: &mut Connection,
    command: &CommandMetadata,
    input: &ReorderSessionCardsInput,
    window_id: Option<&str>,
    committed_at: i64,
) -> Result<Value> {
    let commit = execute(connection, command, committed_at, |tx, _| {
        ensure!(
            !read_dynamic_card_sort(tx)?,
            "Disable dynamic card sorting before reordering"
        );
        let order = card_order_sql(false);
        let siblings = tx
            .prepare(&format!(
                "SELECT membership.session_id FROM session_canvas_memberships AS membership
                 {STRUCTURAL_PARENT_JOIN}
                 WHERE membership.scene_id = ? AND structural.to_session_id IS ?
                 ORDER BY {order}"
            ))?
            .query_map(params![input.scene_id, input.parent_session_id], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut remaining: HashSet<&str> = siblings.iter().map(String::as_str).collect();
        let mut seen = HashSet::new();
        for id in &input.ordered_session_ids {
            ensure!(seen.insert(id), "Duplicate session card {id}");
            ensure!(
                remaining.remove(id.as_str()),
                "Session card {id} is not in this canvas level"
            );
        }
        let omitted = siblings.iter().filter(|id| remaining.contains(id.as_str()));
        let mut update = tx.prepare(
            "UPDATE session_canvas_memberships SET fixed_order_seq = ?, updated_at = ?
             WHERE session_id = ?",
        )?;
        for (index, id) in input.ordered_session_ids.iter().chain(omitted).enumerate() {
            update.execute(params![index as i64 + 1, input.now, id])?;
        }
        project_scene_graph(tx, &input.scene_id, window_id)
    })?;
    Ok(commit.result)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSessionCardWidthInput {
    pub scene_id: String,
    pub session_id: String,
    pub custom_width: Option<f64>,
    pub now: i64,
}

pub fn set_session_card_width(
    connection: &mut Connection,
    command: &CommandMetadata,
    input: &SetSessionCardWidthInput,
    window_id: Option<&str>,
    committed_at: i64,
) -> Result<Value> {
    if let Some(width) = input.custom_width {
        ensure!(
            width.is_finite() && width >= DB_CUSTOM_WIDTH_MIN,
            "Custom card width must be finite and at least {DB_CUSTOM_WIDTH_MIN}"
        );
    }
    let commit = execute(connection, command, committed_at, |tx, _| {
        let updated = tx.execute(
            "UPDATE session_canvas_memberships SET custom_width = ?, updated_at = ?
             WHERE scene_id = ? AND session_id = ?",
            params![
                input.custom_width,
                input.now,
                input.scene_id,
                input.session_id
            ],
        )?;
        ensure!(
            updated == 1,
            "Session card {} is not in canvas {}",
            input.session_id,
            input.scene_id
        );
        project_scene_graph(tx, &input.scene_id, window_id)
    })?;
    Ok(commit.result)
}

pub(crate) fn has_card_layout(connection: &Connection) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT COUNT(*) = 2 FROM pragma_table_info('session_canvas_memberships')
         WHERE name IN ('fixed_order_seq', 'custom_width')",
        [],
        |row| row.get(0),
    )
}

const ENVIRONMENT_PROJECTION: &str = r#"environment.active_target AS environment_active_target,
         environment.state AS environment_state,
         environment.error_message AS environment_error,
         environment.local_execution_context_id,
         local_environment.cwd AS local_environment_path,
         environment.managed_worktree_id,
         managed_worktree.execution_context_id AS managed_worktree_execution_context_id,
         managed_worktree.worktree_path AS managed_worktree_path,
         managed_worktree.branch_name AS managed_worktree_branch,
         managed_worktree.state AS managed_worktree_state,"#;

const NO_ENVIRONMENT_PROJECTION: &str = r#"NULL AS environment_active_target,
         NULL AS environment_state,
         NULL AS environment_error,
         NULL AS local_execution_context_id,
         NULL AS local_environment_path,
         NULL AS managed_worktree_id,
         NULL AS managed_worktree_execution_context_id,
         NULL AS managed_worktree_path,
         NULL AS managed_worktree_branch,
         NULL AS managed_worktree_state,"#;

const ENVIRONMENT_JOINS: &str = r#"LEFT JOIN session_environment_bindings AS environment
         ON environment.session_id = sessions.id
       LEFT JOIN execution_contexts AS local_environment
         ON local_environment.id = environment.local_execution_context_id
       LEFT JOIN worktrees AS managed_worktree
         ON managed_worktree.id = environment.managed_worktree_id"#;

const GIT_PROJECTION: &str = r#"context_git.state AS context_git_state,
         context_git.repository_root AS context_git_repository_root,
         context_git.branch AS context_git_branch,
         context_git.detached_head AS context_git_detached_head,
         context_git.dirty AS context_git_dirty,"#;

const NO_GIT_PROJECTION: &str = r#"NULL AS context_git_state,
         NULL AS context_git_repository_root,
         NULL AS context_git_branch,
         NULL AS context_git_detached_head,
         NULL AS context_git_dirty,"#;

const GIT_JOIN: &str = r#"LEFT JOIN execution_context_git_states AS context_git
         ON context_git.execution_context_id = sessions.execution_context_id"#;

const FORK_PROGRESS_PROJECTION: &str = r#"fork.operation_id AS fork_operation_id,
         fork.submission_key AS fork_submission_key,
         fork.stage AS fork_stage,
         fork.completed_steps AS fork_completed_steps,
         fork.total_steps AS fork_total_steps,
         fork.attempt AS fork_operation_attempt,"#;

const NO_FORK_PROGRESS_PROJECTION: &str = r#"NULL AS fork_operation_id,
         NULL AS fork_submission_key,
         NULL AS fork_stage,
         NULL AS fork_completed_steps,
         NULL AS fork_total_steps,
         NULL AS fork_operation_attempt,"#;

const CHILD_COUNTS_SQL: &str = r#"SELECT
           relation.to_session_id AS parent_session_id,
           SUM(CASE WHEN child.archived_at IS NULL THEN 1 ELSE 0 END) AS active_count,
           SUM(CASE WHEN child.archived_at IS NOT NULL THEN 1 ELSE 0 END) AS stopped_count,
           SUM(CASE WHEN child.archived_at IS NULL AND child.kind = 'shell' THEN 1 ELSE 0 END) AS shell_count,
           SUM(CASE WHEN child.archived_at IS NULL
                     AND child.kind IN ('claude-code', 'agent-team-member')
                    THEN 1 ELSE 0 END) AS claude_count
         FROM session_relations_current AS relation
         JOIN sessions AS child ON child.id = relation.from_session_id
         JOIN session_canvas_memberships AS membership ON membership.session_id = child.id
         WHERE relation.relation_kind IN ('derived-from', 'forked-from')
           AND membership.scene_id = ?
         GROUP BY relation.to_session_id"#;

const DIRECTORY_COUNTS_SQL: &str = r#"SELECT sessions.cwd, COUNT(*) AS count
         FROM sessions
         JOIN tasks ON tasks.id = sessions.task_id
         WHERE tasks.workspace_id = (
           SELECT task.workspace_id
           FROM scenes JOIN tasks AS task ON task.id = scenes.task_id
           WHERE scenes.id = ?
         ) AND sessions.archived_at IS NULL
         GROUP BY sessions.cwd"#;

const EDGES_SQL: &str = r#"SELECT
         relation.to_session_id AS parent_session_id,
         relation.from_session_id AS child_session_id,
         relation.relation_kind,
         relation.created_at
       FROM session_relations_current AS relation
       JOIN session_canvas_memberships AS membership
         ON membership.session_id = relation.from_session_id
       WHERE membership.scene_id = ?
         AND relation.relation_kind IN ('derived-from', 'forked-from')
       ORDER BY relation.created_at, relation.relation_id"#;

fn node_query(
    environment: bool,
    git: bool,
    fork: bool,
    card_layout: bool,
    dynamic_sort: bool,
) -> String {
    let environment_projection = if environment {
        ENVIRONMENT_PROJECTION
    } else {
        NO_ENVIRONMENT_PROJECTION
    };
    let environment_joins = if environment { ENVIRONMENT_JOINS } else { "" };
    let git_projection = if git {
        GIT_PROJECTION
    } else {
        NO_GIT_PROJECTION
    };
    let git_join = if git { GIT_JOIN } else { "" };
    let fork_progress = if fork {
        FORK_PROGRESS_PROJECTION
    } else {
        NO_FORK_PROGRESS_PROJECTION
    };
    let card_layout_projection = if card_layout {
        "membership.fixed_order_seq, membership.custom_width"
    } else {
        "NULL AS fixed_order_seq, NULL AS custom_width"
    };
    let order = card_order_sql(dynamic_sort);
    let current_binding = fork_source::CURRENT_BINDING;
    let binding_columns = fork_source::BINDING_COLUMNS;
    format!(
        r#"SELECT
         membership.session_id,
         membership.scene_id,
         membership.sibling_created_seq,
         membership.last_user_interaction_seq,
         {card_layout_projection},
         sessions.task_id,
         sessions.execution_context_id,
         sessions.kind,
         sessions.status,
         sessions.work_status,
         sessions.title,
         sessions.title_source,
         sessions.cwd,
         sessions.created_at AS session_created_at,
         sessions.updated_at AS session_updated_at,
         sessions.last_activity_at,
         sessions.archived_at,
         structural.to_session_id AS parent_session_id,
         structural.relation_kind,
         structural.created_at AS relation_created_at,
         {binding_columns},
         EXISTS (SELECT 1 FROM session_mounts AS mount
                 WHERE mount.scene_id = membership.scene_id AND mount.session_id = sessions.id
                   AND mount.scene_node_id IS NOT NULL AND mount.scene_window_id IS NULL) AS fork_mounted,
         (SELECT binding.metadata_json FROM provider_bindings AS binding
          WHERE binding.session_id = sessions.id
            AND binding.invalidated_at IS NULL AND binding.user_exited_at IS NULL
            AND binding.resume_state NOT IN ('failed', 'expired')
            AND binding.restore_state <> 'failed'
            AND binding.provider_session_id <> ''
          ORDER BY binding.updated_at DESC, binding.id DESC LIMIT 1) AS active_provider_metadata_json,
         fork.state AS fork_state,
         fork.error_message AS fork_error,
         fork.attempt_count AS fork_attempt,
         {fork_progress}
         worktrees.worktree_path,
         worktrees.branch_name,
         worktrees.base_revision AS actual_worktree_base_revision,
         worktrees.state AS actual_worktree_state,
         {environment_projection}
         {git_projection}
         detached.native_window_key AS detached_window_id
         , summary.latest_lines_json
       FROM session_canvas_memberships AS membership
       JOIN sessions ON sessions.id = membership.session_id
       {STRUCTURAL_PARENT_JOIN}
       LEFT JOIN provider_bindings AS provider
         ON provider.id = ({current_binding})
       LEFT JOIN session_fork_intents AS fork ON fork.session_id = sessions.id
       LEFT JOIN worktrees ON worktrees.execution_context_id = sessions.execution_context_id
       {environment_joins}
       {git_join}
       LEFT JOIN scene_windows AS detached
         ON detached.scene_id = membership.scene_id
        AND detached.state = 'detached'
        AND EXISTS (
          SELECT 1 FROM session_mounts
          WHERE session_mounts.scene_window_id = detached.id
            AND session_mounts.session_id = sessions.id
        )
       LEFT JOIN session_graph_summaries AS summary ON summary.session_id = sessions.id
       WHERE membership.scene_id = ?
       ORDER BY
         COALESCE(structural.to_session_id, ''),
         {order}"#
    )
}

/// Read the current scene graph, including stopped sessions and window focus.
pub fn project_scene_graph(
    connection: &Connection,
    scene_id: &str,
    window_id: Option<&str>,
) -> Result<Value> {
    let layout_revision = connection
        .query_row(
            "SELECT layout_revision FROM scenes WHERE id = ?",
            [scene_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .with_context(|| format!("Scene {scene_id} does not exist"))?;
    let has_environment = has_table(connection, "session_environment_bindings")?;
    let has_git = has_table(connection, "execution_context_git_states")?;
    let has_card_layout = has_card_layout(connection)?;
    let card_sort_mode = if has_card_layout {
        read_card_sort_preference(connection)?
    } else {
        CardSortMode::default()
    };
    let dynamic_sort = card_sort_mode.is_dynamic();
    let has_fork_progress: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('session_fork_intents') WHERE name = 'operation_id')",
        [],
        |row| row.get(0),
    )?;

    let mut statement = connection.prepare(CHILD_COUNTS_SQL)?;
    let children = statement
        .query_map([scene_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                ChildCount {
                    active: row.get(1)?,
                    stopped: row.get(2)?,
                    shell: row.get(3)?,
                    claude_code: row.get(4)?,
                },
            ))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let mut statement = connection.prepare(DIRECTORY_COUNTS_SQL)?;
    let directory_counts = statement
        .query_map([scene_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    let sql = node_query(
        has_environment,
        has_git,
        has_fork_progress,
        has_card_layout,
        dynamic_sort,
    );
    let mut statement = connection.prepare(&sql)?;
    let mut nodes = statement
        .query_map([scene_id], |row| {
            map_node(row, &children, &directory_counts)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for node in &mut nodes {
        if node["forkBindingId"].is_null()
            && let Some(previous) = fork_source::unbound_restore(
                connection,
                node["sessionId"].as_str().unwrap_or_default(),
                node["currentMode"].as_str().unwrap_or_default(),
                node["workStatus"].as_str().unwrap_or_default(),
            )?
        {
            node["providerRestoreState"] = previous["restoreState"].clone();
            node["providerRestoreError"] = previous["restoreError"].clone();
            node["providerSpawnRevision"] = previous["spawnRevision"].clone();
            if node["forkSourceMounted"] == true && node["archivedAt"].is_null() {
                node["forkDisabledReason"] = json!(fork_source::unbound_restore_reason(&previous));
            }
        }
    }
    let mut statement = connection.prepare(EDGES_SQL)?;
    let edges = statement
        .query_map([scene_id], |row| {
            Ok(json!({
                "parentSessionId": row.get::<_, String>(0)?,
                "childSessionId": row.get::<_, String>(1)?,
                "relationKind": row.get::<_, String>(2)?,
                "createdAt": row.get::<_, i64>(3)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut graph = json!({
        "sceneId": scene_id,
        "cardSortMode": card_sort_mode,
        "dynamicCardSort": dynamic_sort,
        "layoutRevision": layout_revision,
        "nodes": nodes,
        "edges": edges,
    });
    if let Some(window_id) = window_id {
        let focus = connection.query_row(
            "SELECT active_session_id FROM window_scene_focus WHERE window_id = ? AND scene_id = ?",
            params![window_id, scene_id],
            |row| row.get::<_, Option<String>>(0),
        ).optional()?.flatten();
        insert_optional(&mut graph, "focusedSessionId", focus);
    }
    Ok(graph)
}

fn has_table(connection: &Connection, table: &str) -> rusqlite::Result<bool> {
    connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)",
        [table],
        |row| row.get(0),
    )
}

#[derive(Default, Clone, Copy)]
struct ChildCount {
    active: i64,
    stopped: i64,
    shell: i64,
    claude_code: i64,
}

fn map_node(
    row: &Row<'_>,
    children: &HashMap<String, ChildCount>,
    directory_counts: &HashMap<String, i64>,
) -> rusqlite::Result<Value> {
    let session_id: String = row.get("session_id")?;
    let kind: String = row.get("kind")?;
    let status: String = row.get("work_status")?;
    let fork_stage: Option<String> = row.get("fork_stage")?;
    let fork_state: Option<String> = row.get("fork_state")?;
    let restore_state: Option<String> = row.get("restore_state")?;
    let work_status = if fork_stage.as_deref() == Some("failed")
        || fork_state.as_deref() == Some("failed")
        || restore_state.as_deref() == Some("failed")
    {
        "error"
    } else if fork_stage
        .as_deref()
        .is_some_and(|stage| stage != "succeeded")
        || matches!(fork_state.as_deref(), Some("pending" | "starting"))
    {
        "starting"
    } else {
        &status
    };
    let binding = fork_source::read_binding(row)?;
    let metadata = binding.as_ref().map(|binding| &binding.metadata);
    let mounted: bool = row.get("fork_mounted")?;
    let archived: Option<i64> = row.get("archived_at")?;
    let reason = if !mounted || archived.is_some() {
        Some(fork_source::ForkDisabledReason::SourceUnavailable)
    } else {
        fork_source::disabled_reason(&kind, work_status, binding.as_ref())
    };
    let cwd: String = row.get("cwd")?;
    let shared_session_count = directory_counts.get(&cwd).copied().unwrap_or(0).max(1);
    let shared = shared_session_count > 1;
    let counts = children.get(&session_id).copied().unwrap_or_default();

    let mut node = json!({"sessionId": session_id, "sceneId": row.get::<_, String>("scene_id")?});
    insert_optional(
        &mut node,
        "parentSessionId",
        row.get::<_, Option<String>>("parent_session_id")?,
    );
    insert_optional(
        &mut node,
        "relationKind",
        row.get::<_, Option<String>>("relation_kind")?,
    );
    node["currentMode"] = json!(kind);
    node["workStatus"] = json!(work_status);
    let active_metadata: Option<String> = row.get("active_provider_metadata_json")?;
    let active_metadata: Value = active_metadata
        .and_then(|serialized| serde_json::from_str(&serialized).ok())
        .unwrap_or(Value::Null);
    node["permissionMode"] = json!(
        active_metadata["permissionMode"]
            .as_str()
            .filter(|mode| !mode.trim().is_empty())
            .unwrap_or("default")
    );
    insert_optional(
        &mut node,
        "model",
        active_metadata["model"]
            .as_str()
            .filter(|model| !model.trim().is_empty()),
    );
    node["providerRestoreState"] = json!(restore_state.as_deref().unwrap_or("none"));
    insert_optional(
        &mut node,
        "providerRestoreError",
        row.get::<_, Option<String>>("restore_error")?,
    );
    if kind == "claude-code"
        && restore_state.as_deref() == Some("failed")
        && let Some(issue) = metadata
            .and_then(|fields| fields.get("restoreIssue"))
            .filter(|issue| issue.is_object())
    {
        node["providerRestoreIssue"] = issue.clone();
    }
    map_fork(&mut node, row, &session_id, fork_stage, fork_state)?;
    insert_optional(
        &mut node,
        "providerSpawnRevision",
        metadata
            .as_ref()
            .and_then(|value| value.get("spawnRevision"))
            .and_then(safe_integer),
    );
    node["canFork"] = json!(reason.is_none());
    node["forkSourceMounted"] = json!(mounted);
    insert_optional(
        &mut node,
        "forkDisabledReason",
        reason.map(|reason| json!(reason)),
    );
    insert_optional(
        &mut node,
        "forkBindingId",
        binding.as_ref().map(|binding| binding.id.as_str()),
    );
    node["title"] = json!(row.get::<_, String>("title")?);
    insert_optional(
        &mut node,
        "titleSource",
        row.get::<_, Option<String>>("title_source")?,
    );
    node["cwd"] = json!(cwd);
    insert_optional(&mut node, "environment", map_environment(row)?);
    node["hasOwnedWorktree"] = json!(
        row.get::<_, Option<String>>("managed_worktree_id")?
            .is_some()
    );
    insert_optional(&mut node, "git", map_git(row)?);
    node["sharedWorkingDirectory"] = json!(shared);
    node["sharedSessionCount"] = json!(shared_session_count);
    if let (Some(path), Some(branch)) = (
        row.get::<_, Option<String>>("worktree_path")?,
        row.get::<_, Option<String>>("branch_name")?,
    ) {
        node["worktree"] = json!({"branch": branch, "path": path, "shared": shared});
    }
    node["activeChildCount"] = json!(counts.active);
    node["stoppedChildCount"] = json!(counts.stopped);
    node["childModeCounts"] = json!({"shell": counts.shell, "claudeCode": counts.claude_code});
    node["latestLines"] = json!(latest_lines(
        row.get::<_, Option<String>>("latest_lines_json")?
    ));
    node["siblingCreatedSeq"] = json!(row.get::<_, i64>("sibling_created_seq")?);
    node["lastUserInteractionSeq"] = json!(row.get::<_, i64>("last_user_interaction_seq")?);
    insert_optional(
        &mut node,
        "customWidth",
        row.get::<_, Option<f64>>("custom_width")?,
    );
    insert_optional(
        &mut node,
        "fixedOrderSeq",
        row.get::<_, Option<i64>>("fixed_order_seq")?,
    );
    node["lastActivityAt"] = json!(row.get::<_, i64>("last_activity_at")?);
    insert_optional(
        &mut node,
        "archivedAt",
        row.get::<_, Option<i64>>("archived_at")?,
    );
    insert_optional(
        &mut node,
        "detachedWindowId",
        row.get::<_, Option<String>>("detached_window_id")?,
    );
    Ok(node)
}

fn map_fork(
    node: &mut Value,
    row: &Row<'_>,
    session_id: &str,
    stage: Option<String>,
    state: Option<String>,
) -> rusqlite::Result<()> {
    let operation: Option<String> = row.get("fork_operation_id")?;
    let submission: Option<String> = row.get("fork_submission_key")?;
    let completed: Option<i64> = row.get("fork_completed_steps")?;
    let total: Option<i64> = row.get("fork_total_steps")?;
    let attempt: Option<i64> = row.get("fork_operation_attempt")?;
    let mut error: Option<String> = row.get("fork_error")?;
    if let Some((reason, detail)) = error.as_deref().and_then(fork_source::read_stored_failure) {
        node["forkFailureReason"] = json!(reason);
        error = Some(detail.to_owned());
    }
    if let (
        Some(operation),
        Some(submission),
        Some(stage),
        Some(completed),
        Some(total),
        Some(attempt),
    ) = (
        operation.filter(|value| !value.is_empty()),
        submission.filter(|value| !value.is_empty()),
        stage.filter(|value| !value.is_empty()),
        completed,
        total,
        attempt,
    ) {
        let mut progress = json!({
            "operationId": operation, "sessionId": session_id, "submissionKey": submission,
            "stage": stage, "completedSteps": completed, "totalSteps": total, "attempt": attempt
        });
        insert_optional(&mut progress, "error", error);
        node["forkProgress"] = progress;
    } else {
        insert_optional(node, "forkState", state);
        insert_optional(node, "forkError", error);
        insert_optional(
            node,
            "forkAttempt",
            row.get::<_, Option<i64>>("fork_attempt")?,
        );
    }
    Ok(())
}

fn map_environment(row: &Row<'_>) -> rusqlite::Result<Option<Value>> {
    let (Some(target), Some(state), Some(local_id), Some(local_path)) = (
        row.get::<_, Option<String>>("environment_active_target")?,
        row.get::<_, Option<String>>("environment_state")?,
        row.get::<_, Option<String>>("local_execution_context_id")?,
        row.get::<_, Option<String>>("local_environment_path")?,
    ) else {
        return Ok(None);
    };
    let error: Option<String> = row.get("environment_error")?;
    if target == "local" {
        if state == "missing" {
            return Ok(None);
        }
        let mut environment = json!({
            "kind": "local", "state": state, "path": local_path, "localExecutionContextId": local_id,
        });
        if state == "failed" {
            environment["error"] = json!(error.as_deref().unwrap_or("Local environment failed"));
        } else if state != "ready" {
            insert_optional(&mut environment, "error", error);
        }
        return Ok(Some(environment));
    }

    let (Some(id), Some(context), Some(path)) = (
        row.get::<_, Option<String>>("managed_worktree_id")?,
        row.get::<_, Option<String>>("managed_worktree_execution_context_id")?,
        row.get::<_, Option<String>>("managed_worktree_path")?,
    ) else {
        return Ok(None);
    };
    let mut environment = json!({
        "kind": "worktree", "path": path, "localExecutionContextId": local_id,
        "worktreeId": id, "worktreeExecutionContextId": context, "state": state,
    });
    if matches!(state.as_str(), "missing" | "failed") {
        environment["error"] =
            json!(error.unwrap_or_else(|| format!("Worktree environment is {state}")));
    } else if state != "ready" {
        insert_optional(&mut environment, "error", error);
    }
    Ok(Some(environment))
}

fn map_git(row: &Row<'_>) -> rusqlite::Result<Option<Value>> {
    let target: Option<String> = row.get("environment_active_target")?;
    let environment_state: Option<String> = row.get("environment_state")?;
    let worktree_state: Option<String> = row.get("actual_worktree_state")?;
    let active_worktree = matches!(
        worktree_state.as_deref(),
        Some("ready" | "dirty" | "retained")
    );
    let context_state: Option<String> = row.get("context_git_state")?;
    let unavailable = || Some(json!({"state": "unavailable", "dirty": false}));
    if (target.as_deref() == Some("worktree") && environment_state.as_deref() != Some("ready"))
        || (worktree_state.is_some() && !active_worktree)
        || context_state.as_deref() == Some("unavailable")
    {
        return Ok(unavailable());
    }

    if context_state.as_deref() == Some("ready") {
        let dirty = row.get::<_, Option<i64>>("context_git_dirty")? == Some(1);
        if let Some(branch) = row.get::<_, Option<String>>("context_git_branch")? {
            return Ok(Some(
                json!({"state": "ready", "branch": branch, "dirty": dirty}),
            ));
        }
        if let Some(revision) = row.get::<_, Option<String>>("context_git_detached_head")? {
            return Ok(Some(
                json!({"state": "ready", "detachedHead": revision, "dirty": dirty}),
            ));
        }
        return Ok(unavailable());
    }

    if let Some(branch) = row.get::<_, Option<String>>("branch_name")?
        && active_worktree
    {
        let dirty = matches!(worktree_state.as_deref(), Some("dirty" | "retained"));
        if branch != "(detached)" {
            return Ok(Some(
                json!({"state": "ready", "branch": branch, "dirty": dirty}),
            ));
        }
        if let Some(revision) = row.get::<_, Option<String>>("actual_worktree_base_revision")? {
            return Ok(Some(
                json!({"state": "ready", "detachedHead": revision, "dirty": dirty}),
            ));
        }
        return Ok(unavailable());
    }
    Ok(None)
}

fn safe_integer(value: &Value) -> Option<i64> {
    const LIMIT: f64 = 9_007_199_254_740_991.0;
    let value = value.as_f64()?;
    (value.fract() == 0.0 && value.abs() <= LIMIT).then_some(value as i64)
}

fn latest_lines(value: Option<String>) -> Vec<String> {
    let Some(lines) = value
        .as_deref()
        .and_then(|value| serde_json::from_str::<Vec<Value>>(value).ok())
    else {
        return Vec::new();
    };
    let mut strings: Vec<_> = lines
        .into_iter()
        .filter_map(|line| {
            if let Value::String(line) = line {
                Some(line)
            } else {
                None
            }
        })
        .collect();
    strings.drain(..strings.len().saturating_sub(4));
    strings
}

fn insert_optional(object: &mut Value, field: &str, value: Option<impl Into<Value>>) {
    if let Some(value) = value {
        object[field] = value.into();
    }
}

/// Persist a work status and its graph event in the standard replayable command transaction.
pub fn set_work_status(
    connection: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    status: &str,
    now: i64,
    committed_at: i64,
) -> Result<DomainCommit> {
    execute(connection, command, committed_at, |tx, events| {
        let (scene_id, task_id, workspace_id, previous_status) = tx.query_row(
            "SELECT membership.scene_id, sessions.task_id, tasks.workspace_id, sessions.work_status
             FROM sessions
             JOIN session_canvas_memberships AS membership ON membership.session_id = sessions.id
             JOIN tasks ON tasks.id = sessions.task_id
             WHERE sessions.id = ?",
            [session_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                      row.get::<_, String>(2)?, row.get::<_, String>(3)?)),
        ).optional()?.with_context(|| format!("Session {session_id} does not exist in a canvas"))?;
        if previous_status != status {
            tx.execute(
                "UPDATE sessions SET work_status = ?, updated_at = ?, version = version + 1 WHERE id = ?",
                params![status, now, session_id],
            )?;
        }
        let graph = project_scene_graph(tx, &scene_id, None)?;
        let result = json!({
            "sessionId": session_id, "sceneId": scene_id, "previousStatus": previous_status,
            "workStatus": status, "graph": graph,
        });
        events.push(DomainEventInput {
            event_id: format!("{}:work-status", command.command_id),
            event_type: "session.graph-summary-changed".into(),
            aggregate_type: "session".into(),
            aggregate_id: session_id.into(),
            workspace_id: Some(workspace_id),
            task_id: Some(task_id),
            session_id: Some(session_id.into()),
            payload: result.clone(),
            occurred_at: now,
            schema_version: None,
            required_terminal_sequence: None,
        });
        Ok(result)
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordInteractionInput {
    pub session_id: String,
    pub interaction_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub defer_ordering: Option<bool>,
    pub now: i64,
}

/// Persist a terminal interaction and keep its ordering deferred while the card has focus.
pub fn record_interaction(
    connection: &mut Connection,
    command: &CommandMetadata,
    input: &RecordInteractionInput,
    invalid_kind_message: &str,
    committed_at: i64,
) -> Result<Value> {
    ensure!(
        matches!(
            input.interaction_kind.as_str(),
            "submit" | "control" | "provider-action"
        ),
        "{invalid_kind_message}"
    );
    let commit = execute(connection, command, committed_at, |tx, events| {
        let session_id = &input.session_id;
        let now = input.now;
        let (scene_id, task_id, workspace_id): (String, String, String) = tx
            .query_row(
                "SELECT membership.scene_id, sessions.task_id, tasks.workspace_id
                 FROM session_canvas_memberships AS membership
                 JOIN sessions ON sessions.id = membership.session_id
                 JOIN tasks ON tasks.id = sessions.task_id
                 WHERE membership.session_id = ?
                   AND sessions.archived_at IS NULL
                   AND tasks.archived_at IS NULL",
                [session_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?
            .with_context(|| format!("Session {session_id} does not exist in an active canvas"))?;
        tx.execute(
            "UPDATE runtime_sequences SET value = value + 1 WHERE name = 'session-user-interaction'",
            [],
        )?;
        let sequence: i64 = tx
            .query_row(
                "SELECT value FROM runtime_sequences WHERE name = 'session-user-interaction'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .context("session-user-interaction sequence does not exist")?;

        let active = input.defer_ordering == Some(true)
            || tx
                .prepare("SELECT 1 FROM window_scene_focus WHERE active_session_id = ? LIMIT 1")?
                .exists([session_id])?;
        if active {
            tx.execute(
                "UPDATE session_canvas_memberships
                 SET pending_user_interaction_seq = ?, updated_at = ?
                 WHERE session_id = ?",
                params![sequence, now, session_id],
            )?;
        } else {
            tx.execute(
                "UPDATE session_canvas_memberships
                 SET last_user_interaction_seq = ?, pending_user_interaction_seq = 0, updated_at = ?
                 WHERE session_id = ?",
                params![sequence, now, session_id],
            )?;
        }
        tx.execute(
            "UPDATE sessions
             SET last_activity_at = ?, updated_at = ?, version = version + 1
             WHERE id = ?",
            params![now, now, session_id],
        )?;
        tx.execute(
            "UPDATE tasks SET last_opened_at = ? WHERE id = ?",
            params![now, task_id],
        )?;
        tx.execute(
            "UPDATE workspaces SET last_opened_at = ? WHERE id = ?",
            params![now, workspace_id],
        )?;

        let focus_window: Option<String> = tx
            .query_row(
                "SELECT window_id FROM window_scene_focus
             WHERE scene_id = ?
             ORDER BY (active_session_id = ?) DESC, updated_at DESC
             LIMIT 1",
                params![scene_id, session_id],
                |row| row.get(0),
            )
            .optional()?;
        let graph = project_scene_graph(tx, &scene_id, focus_window.as_deref())?;
        let result = json!({
            "sessionId": session_id,
            "sceneId": scene_id,
            "taskId": task_id,
            "workspaceId": workspace_id,
            "interactionKind": input.interaction_kind,
            "sequence": sequence,
            "graph": graph
        });
        events.push(DomainEventInput {
            event_id: format!("{}:session-user-interacted", command.command_id),
            event_type: "session.user-interacted".into(),
            aggregate_type: "session".into(),
            aggregate_id: session_id.clone(),
            workspace_id: Some(workspace_id),
            task_id: Some(task_id),
            session_id: Some(session_id.clone()),
            payload: result.clone(),
            schema_version: None,
            required_terminal_sequence: None,
            occurred_at: now,
        });
        Ok(result)
    })?;
    Ok(commit.result)
}
