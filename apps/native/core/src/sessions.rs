//! Persistent lifecycle of sessions and their process runs.
use crate::codex_access::CodexProfile;
use crate::fork_source::{self, ForkBinding, RestoreFailure};
use std::{collections::HashMap, fs, path::Path};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    hierarchy::Session,
    provider_launch::{
        ClaudeModelSelection, ClaudeRoleAssignment, ClaudeRoleAssignments, parse_claude_compaction,
        parse_claude_role_assignments, parse_claude_web_search,
    },
    pty::LaunchProfile,
    storage::{CommandMetadata, DomainCommit, DomainEventInput, execute},
};

const AGENT_MODEL_PREFERENCES: &str = "agent.modelPreferences";
const CLAUDE_TIME_ZONE: &str = "claude.timeZone";
pub const LOCALE_FILE: &str = "locale.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum LocalePreference {
    #[default]
    #[serde(rename = "system")]
    System,
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "en")]
    English,
}

impl LocalePreference {
    pub fn from_value(value: &str) -> Option<Self> {
        match value {
            "system" => Some(Self::System),
            "zh-CN" => Some(Self::Chinese),
            "en" => Some(Self::English),
            _ => None,
        }
    }

    pub fn value(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Chinese => "zh-CN",
            Self::English => "en",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InterfaceLocale {
    #[default]
    Chinese,
    English,
}

impl InterfaceLocale {
    pub fn text(self, chinese: &'static str, english: &'static str) -> &'static str {
        match self {
            Self::Chinese => chinese,
            Self::English => english,
        }
    }

    pub fn value(self) -> &'static str {
        self.text("zh-CN", "en")
    }
}

pub fn read_locale_preference(data_root: &Path) -> LocalePreference {
    fs::read(data_root.join(LOCALE_FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .and_then(|value| {
            value["preference"]
                .as_str()
                .and_then(LocalePreference::from_value)
        })
        .unwrap_or_default()
}

pub fn resolve_interface_locale(
    preference: LocalePreference,
    environment: Option<&str>,
    system: Option<&str>,
) -> InterfaceLocale {
    use InterfaceLocale::{Chinese, English};
    match environment {
        Some("en") => English,
        Some("zh-CN") => Chinese,
        _ => match preference {
            LocalePreference::English => English,
            LocalePreference::Chinese => Chinese,
            LocalePreference::System => match system.filter(|locale| !locale.is_empty()) {
                Some(locale) if !locale.to_ascii_lowercase().starts_with("zh") => English,
                _ => Chinese,
            },
        },
    }
}

pub fn current_interface_locale(preference: LocalePreference) -> InterfaceLocale {
    let environment = std::env::var("MATOU_LOCALE").ok();
    let system = (preference == LocalePreference::System
        && !matches!(environment.as_deref(), Some("zh-CN" | "en")))
    .then(system_locale)
    .flatten();
    resolve_interface_locale(preference, environment.as_deref(), system.as_deref())
}

#[cfg(target_os = "macos")]
fn system_locale() -> Option<String> {
    use std::ffi::{CStr, c_char, c_void};

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFLocaleCopyPreferredLanguages() -> *const c_void;
        fn CFArrayGetCount(array: *const c_void) -> isize;
        fn CFArrayGetValueAtIndex(array: *const c_void, index: isize) -> *const c_void;
        fn CFStringGetCString(
            string: *const c_void,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(value: *const c_void);
    }

    // The language array owns its elements. Copy the first string before releasing it.
    unsafe {
        let languages = CFLocaleCopyPreferredLanguages();
        if languages.is_null() {
            return None;
        }
        let mut buffer = [0; 128];
        let locale = if CFArrayGetCount(languages) > 0
            && CFStringGetCString(
                CFArrayGetValueAtIndex(languages, 0),
                buffer.as_mut_ptr(),
                128,
                0x0800_0100,
            ) != 0
        {
            CStr::from_ptr(buffer.as_ptr())
                .to_str()
                .ok()
                .map(str::to_owned)
        } else {
            None
        };
        CFRelease(languages);
        locale
    }
}

#[cfg(windows)]
fn system_locale() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserDefaultLocaleName(name: *mut u16, count: i32) -> i32;
    }
    let mut buffer = [0; 85];
    let length = unsafe { GetUserDefaultLocaleName(buffer.as_mut_ptr(), buffer.len() as i32) };
    (length > 1).then(|| String::from_utf16_lossy(&buffer[..length as usize - 1]))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system_locale() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|value| !value.is_empty()))
}

pub fn read_claude_time_zone(db: &Connection) -> Result<String> {
    let row = db
        .query_row(
            "SELECT CAST(value_json AS BLOB) FROM preferences WHERE key = ?",
            [CLAUDE_TIME_ZONE],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()?;
    Ok(row
        .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
        .filter(|value| crate::provider_launch::valid_claude_time_zone(value))
        .unwrap_or_else(|| "auto".into()))
}

pub fn save_claude_time_zone(db: &Connection, time_zone: &str, updated_at: i64) -> Result<()> {
    ensure!(
        crate::provider_launch::valid_claude_time_zone(time_zone),
        "Invalid Claude Code time zone"
    );
    db.execute(
        "INSERT INTO preferences (key, value_json, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
        params![CLAUDE_TIME_ZONE, serde_json::to_string(time_zone)?, updated_at],
    )?;
    Ok(())
}

fn validate_model_preferences(
    value: &Value,
) -> Result<(Map<String, Value>, ClaudeRoleAssignments)> {
    let windows = value["contextWindows"]
        .as_object()
        .context("Invalid context window preferences")?;
    ensure!(
        windows.iter().all(|(id, mode)| {
            !id.is_empty()
                && id.encode_utf16().count() <= 256
                && matches!(mode.as_str(), Some("default" | "512k" | "maximum"))
        }),
        "Invalid context window preferences"
    );

    let mut fields = Map::from_iter([
        ("contextWindows".into(), Value::Object(windows.clone())),
        (
            "compaction".into(),
            parse_claude_compaction(&value["compaction"])?,
        ),
    ]);
    if let Some(search) = value.get("claudeWebSearch") {
        fields.insert(
            "claudeWebSearch".into(),
            serde_json::to_value(parse_claude_web_search(search)?)?,
        );
    }
    let assignments = value
        .get("claudeRoleAssignments")
        .map(parse_claude_role_assignments)
        .transpose()?
        .unwrap_or_default();
    Ok((fields, assignments))
}

fn model_preferences(db: &Connection) -> (Map<String, Value>, ClaudeRoleAssignments) {
    let row: Option<String> = db
        .query_row(
            "SELECT value_json FROM preferences WHERE key = ?",
            [AGENT_MODEL_PREFERENCES],
            |row| row.get(0),
        )
        .ok();
    row.and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .and_then(|value| validate_model_preferences(&value).ok())
        .unwrap_or_else(|| {
            (
                Map::from_iter([
                    ("contextWindows".into(), json!({})),
                    ("compaction".into(), default_claude_compaction()),
                ]),
                ClaudeRoleAssignments::default(),
            )
        })
}

fn default_claude_compaction() -> Value {
    json!({"mode": "follow", "effort": "follow"})
}

pub fn read_claude_role_assignments(db: &Connection) -> ClaudeRoleAssignments {
    let (_, assignments) = model_preferences(db);
    assignments
}

pub struct ClaudeRoleLaunchPreferences {
    pub assignments: ClaudeRoleAssignments,
    pub web_search: Option<ClaudeRoleAssignment>,
    pub(crate) context_windows: Map<String, Value>,
    pub compaction: Value,
}

impl ClaudeRoleLaunchPreferences {
    pub fn context_preference(&self, provider_id: &str) -> Option<&Value> {
        self.context_windows.get(provider_id)
    }
}

impl Default for ClaudeRoleLaunchPreferences {
    fn default() -> Self {
        Self {
            assignments: ClaudeRoleAssignments::default(),
            web_search: None,
            context_windows: Map::new(),
            compaction: default_claude_compaction(),
        }
    }
}

pub fn read_claude_role_launch_preferences(db: &Connection) -> ClaudeRoleLaunchPreferences {
    let (mut fields, assignments) = model_preferences(db);
    ClaudeRoleLaunchPreferences {
        assignments,
        web_search: fields
            .remove("claudeWebSearch")
            .and_then(|value| serde_json::from_value(value).ok()),
        context_windows: fields["contextWindows"]
            .as_object()
            .cloned()
            .unwrap_or_default(),
        compaction: fields
            .remove("compaction")
            .unwrap_or_else(default_claude_compaction),
    }
}

pub fn save_claude_role_assignments(
    db: &mut Connection,
    assignments: &ClaudeRoleAssignments,
    updated_at: i64,
) -> Result<()> {
    save_claude_model_assignments(db, assignments, None, updated_at)?;
    Ok(())
}

/// The outer option is the patch, and the inner option is the new value.
pub fn save_claude_model_assignments(
    db: &mut Connection,
    assignments: &ClaudeRoleAssignments,
    web_search: Option<Option<&ClaudeRoleAssignment>>,
    updated_at: i64,
) -> Result<Option<ClaudeRoleAssignment>> {
    save_claude_model_preferences(db, assignments, web_search, None, updated_at)
        .map(|saved| saved.0)
}

pub fn save_claude_model_preferences(
    db: &mut Connection,
    assignments: &ClaudeRoleAssignments,
    web_search: Option<Option<&ClaudeRoleAssignment>>,
    compaction: Option<Option<&Value>>,
    updated_at: i64,
) -> Result<(Option<ClaudeRoleAssignment>, Value)> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (mut preferences, _) = model_preferences(&tx);
    preferences.insert(
        "claudeRoleAssignments".into(),
        serde_json::to_value(assignments)?,
    );
    match web_search {
        Some(Some(target)) => {
            preferences.insert("claudeWebSearch".into(), serde_json::to_value(target)?);
        }
        Some(None) => {
            preferences.remove("claudeWebSearch");
        }
        None => {}
    }
    let saved_search = preferences
        .get("claudeWebSearch")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?;
    if let Some(compaction) = compaction {
        let value = compaction
            .map(parse_claude_compaction)
            .transpose()?
            .unwrap_or_else(default_claude_compaction);
        preferences.insert("compaction".into(), value);
    }
    let saved_compaction = preferences["compaction"].clone();
    tx.execute(
        "INSERT INTO preferences (key, value_json, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json,
                                       updated_at = excluded.updated_at",
        params![
            AGENT_MODEL_PREFERENCES,
            serde_json::to_string(&preferences)?,
            updated_at
        ],
    )?;
    tx.commit()?;
    Ok((saved_search, saved_compaction))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateShellSessionInput {
    pub id: String,
    pub task_id: String,
    pub execution_context_id: String,
    pub title: String,
    pub now: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRunInput {
    pub id: String,
    pub session_id: String,
    pub runtime_generation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    pub cols: i64,
    pub rows: i64,
    pub now: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRun {
    pub id: String,
    pub session_id: String,
    pub ordinal: i64,
    pub runtime_generation: String,
    pub profile: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
    pub status: String,
    pub cols: i64,
    pub rows: i64,
    pub started_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signal: Option<i64>,
}

impl SessionRun {
    fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            session_id: row.get("session_id")?,
            ordinal: row.get("ordinal")?,
            runtime_generation: row.get("runtime_generation")?,
            profile: row.get("profile")?,
            pid: row.get("pid")?,
            status: row.get("status")?,
            cols: row.get("cols")?,
            rows: row.get("rows")?,
            started_at: row.get("started_at")?,
            ended_at: row.get("ended_at")?,
            exit_code: row.get("exit_code")?,
            signal: row.get("signal")?,
        })
    }
}

pub fn create_shell_session(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &CreateShellSessionInput,
    committed_at: i64,
) -> Result<DomainCommit> {
    let title = trim(&input.title);
    ensure!(!title.is_empty(), "Session title must not be empty");
    execute(db, command, committed_at, |tx, events| {
        let task_workspace: String = tx
            .query_row(
                "SELECT workspace_id FROM tasks WHERE id = ? AND archived_at IS NULL",
                [&input.task_id],
                |row| row.get(0),
            )
            .optional()?
            .with_context(|| format!("Task {} does not exist or is archived", input.task_id))?;
        let context_workspace: Option<String> = tx
            .query_row(
                "SELECT workspace_id FROM execution_contexts WHERE id = ? AND archived_at IS NULL",
                [&input.execution_context_id],
                |row| row.get(0),
            )
            .optional()?;
        ensure!(
            context_workspace.as_deref() == Some(task_workspace.as_str()),
            "Session execution context must belong to the Task Workspace"
        );
        let title_source = if title == "Shell" {
            "default"
        } else {
            "manual"
        };
        tx.execute(
            "INSERT INTO sessions (
               id, task_id, execution_context_id, kind, status, title, title_source,
               created_at, updated_at, last_activity_at, version
             ) VALUES (?, ?, ?, 'shell', 'created', ?, ?, ?, ?, ?, 1)",
            params![
                input.id,
                input.task_id,
                input.execution_context_id,
                title,
                title_source,
                input.now,
                input.now,
                input.now
            ],
        )?;
        let session = require_session(tx, &input.id)?;
        let value = serde_json::to_value(&session)?;
        let mut event = session_event(
            command,
            "session.created",
            &session,
            input.now,
            value.clone(),
        );
        event.event_id = format!("{}:session-created", command.command_id);
        event.workspace_id = Some(task_workspace);
        events.push(event);
        Ok(value)
    })
}

pub fn promote_shell_to_claude(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    now: i64,
) -> Result<DomainCommit> {
    promote_shell_to_agent(db, command, session_id, LaunchProfile::ClaudeCode, now)
}

pub fn promote_shell_to_agent(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    profile: LaunchProfile,
    now: i64,
) -> Result<DomainCommit> {
    let title = match profile {
        LaunchProfile::ClaudeCode => "Claude",
        LaunchProfile::Codex => "Codex",
        LaunchProfile::Dsh => "DSH",
        LaunchProfile::Antigravity => "Antigravity",
        LaunchProfile::Shell => anyhow::bail!("Shell is not an agent profile"),
    };
    execute(db, command, now, |tx, events| {
        let before = require_session(tx, session_id)?;
        ensure!(
            before.kind == "shell" && before.archived_at.is_none(),
            "only an active Shell card can be promoted"
        );
        require_no_active_run(tx, session_id)?;
        tx.execute(
            "UPDATE sessions SET kind = ?, work_status = 'starting',
                 title = CASE WHEN title = 'Shell' OR title = id
                              THEN ? ELSE title END,
                 updated_at = ?, last_activity_at = ?, version = version + 1
             WHERE id = ?",
            params![profile.kind(), title, now, now, session_id],
        )?;
        if profile == LaunchProfile::ClaudeCode {
            tx.execute(
                "UPDATE provider_bindings SET resume_state = 'expired', restore_state = 'none',
                    restore_error = NULL, invalidated_at = ?, updated_at = ?,
                    metadata_json = json_patch(
                        CASE WHEN json_valid(metadata_json) THEN metadata_json ELSE '{}' END,
                        '{\"canFork\":false,\"observedUserPrompt\":false,\"observedNormalStop\":false,\"restoreIssue\":null}'
                    )
                 WHERE session_id = ?",
                params![now, now, session_id],
            )?;
        }
        let session = require_session(tx, session_id)?;
        events.push(session_event(
            command,
            "session.updated",
            &before,
            now,
            json!({"session": session}),
        ));
        Ok(serde_json::to_value(session)?)
    })
}

/// Reconfigure an untouched UI conversation card on the empty-card launchpad:
/// switch to another agent profile, change its working directory, or convert
/// it to a plain local Shell card before the first prompt is submitted.
pub fn reconfigure_untouched_session(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    target_profile: LaunchProfile,
    target_cwd: Option<&str>,
    owned_run_id: Option<&str>,
    now: i64,
) -> Result<DomainCommit> {
    let normalized_cwd = target_cwd.map(trim);
    if let Some(cwd) = normalized_cwd {
        ensure!(!cwd.is_empty(), "Session cwd must not be empty");
    }
    execute(db, command, now, |tx, events| {
        let before = require_session(tx, session_id)?;
        ensure!(
            before.kind != "shell" && before.archived_at.is_none(),
            "only an active agent card can be reconfigured from the empty launchpad"
        );
        let has_prompt: bool = tx.query_row(
            "SELECT EXISTS (
               SELECT 1 FROM provider_bindings
                WHERE session_id = ?1
                  AND json_valid(metadata_json)
                  AND json_extract(metadata_json, '$.observedUserPrompt') = 1
             )",
            [session_id],
            |row| row.get(0),
        )?;
        ensure!(
            !has_prompt,
            "cannot reconfigure a card that already has submitted conversation history"
        );
        if let Some(run_id) = owned_run_id
            && let Some(run) = get_run(tx, run_id)?
            && run.session_id == session_id
            && matches!(run.status.as_str(), "starting" | "running")
        {
            let _ = interrupt_run_in_transaction(tx, command, run_id, now)?;
        }
        require_no_active_run(tx, session_id)?;
        // Clear never-submitted startup runs/bindings so the new target opens as a clean card.
        tx.execute(
            "DELETE FROM provider_bindings WHERE session_id = ?",
            [session_id],
        )?;
        tx.execute(
            "DELETE FROM session_runs WHERE session_id = ?",
            [session_id],
        )?;
        let next_cwd = normalized_cwd.unwrap_or(&before.cwd);
        let target_title = target_profile.default_title();
        tx.execute(
            "UPDATE sessions
                SET kind = ?,
                    status = 'created',
                    work_status = 'idle',
                    cwd = ?,
                    title = CASE
                        WHEN title_source = 'default'
                          OR title IN ('Claude', 'Codex', 'DSH', 'Antigravity', 'Shell')
                          OR title = id
                        THEN ?
                        ELSE title
                    END,
                    updated_at = ?,
                    last_activity_at = ?,
                    version = version + 1
              WHERE id = ?",
            params![
                target_profile.kind(),
                next_cwd,
                target_title,
                now,
                now,
                session_id
            ],
        )?;
        let session = require_session(tx, session_id)?;
        if next_cwd != before.cwd {
            let mut cwd_event = session_event(
                command,
                "session.cwd-updated",
                &before,
                now,
                json!({"cwd": next_cwd}),
            );
            cwd_event.event_id.push_str(":cwd");
            events.push(cwd_event);
        }
        events.push(session_event(
            command,
            "session.updated",
            &before,
            now,
            json!({"session": session}),
        ));
        Ok(serde_json::to_value(session)?)
    })
}

/// Clears stale legacy terminal `restore_state = 'restoring'` flags and
/// rehabilitates legacy non-baseline startup-failure bindings left behind on
/// active Agent sessions now that all Agent cards run in UI Conversation mode.
pub fn clear_stale_restoring_agent_bindings(db: &mut Connection, now: i64) -> Result<usize> {
    let tx = db.transaction()?;
    let mut cleared = tx.execute(
        "UPDATE provider_bindings
            SET restore_state = 'none',
                restore_error = NULL,
                updated_at = ?1
          WHERE restore_state = 'restoring'
            AND session_id IN (
                SELECT id FROM sessions
                 WHERE archived_at IS NULL
                   AND kind IN ('codex', 'claude-code', 'antigravity', 'dsh')
            )",
        [now],
    )?;
    cleared += tx.execute(
        "UPDATE provider_bindings
            SET resume_state = 'available',
                restore_state = 'none',
                restore_error = NULL,
                invalidated_at = NULL,
                updated_at = ?1
          WHERE restore_state = 'failed'
            AND validated_at IS NOT NULL
            AND user_exited_at IS NULL
            AND provider_session_id <> ''
            AND provider_session_id NOT LIKE 'pending-%'
            AND (NOT json_valid(metadata_json)
                 OR json_type(metadata_json, '$.restore_baseline') IS NULL)
            AND session_id IN (
                SELECT id FROM sessions
                 WHERE archived_at IS NULL
                   AND kind IN ('codex', 'claude-code', 'antigravity', 'dsh')
            )",
        [now],
    )?;
    tx.execute(
        "UPDATE sessions
            SET work_status = 'idle',
                updated_at = ?1
          WHERE archived_at IS NULL
            AND kind IN ('codex', 'claude-code', 'antigravity', 'dsh')
            AND work_status = 'starting'
            AND NOT EXISTS (
                SELECT 1 FROM session_runs
                 WHERE session_id = sessions.id
                   AND status IN ('starting', 'running')
            )",
        [now],
    )?;
    tx.commit()?;
    Ok(cleared)
}

/// Expires unrecoverable provider bindings on an active Agent card while
/// preserving its working directory and historical DB records so the card can
/// open a clean fresh conversation in the same directory.
pub fn expire_provider_bindings_for_fresh_start(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    owned_run_id: Option<&str>,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let before = require_session(tx, session_id)?;
        ensure!(
            before.kind != "shell" && before.archived_at.is_none(),
            "only an active agent card can start a fresh conversation in the same directory"
        );
        if let Some(run_id) = owned_run_id
            && let Some(run) = get_run(tx, run_id)?
            && run.session_id == session_id
            && matches!(run.status.as_str(), "starting" | "running")
        {
            let _ = interrupt_run_in_transaction(tx, command, run_id, now)?;
        }
        require_no_active_run(tx, session_id)?;
        tx.execute(
            "UPDATE provider_bindings
                SET resume_state = 'expired',
                    restore_state = 'none',
                    restore_error = NULL,
                    invalidated_at = COALESCE(invalidated_at, ?1),
                    updated_at = ?1
              WHERE session_id = ?2",
            params![now, session_id],
        )?;
        tx.execute(
            "UPDATE sessions
                SET work_status = 'idle',
                    updated_at = ?1,
                    last_activity_at = ?1,
                    version = version + 1
              WHERE id = ?2",
            params![now, session_id],
        )?;
        let session = require_session(tx, session_id)?;
        events.push(session_event(
            command,
            "session.updated",
            &before,
            now,
            json!({"session": session}),
        ));
        Ok(serde_json::to_value(session)?)
    })
}

pub fn return_promoted_claude_to_shell(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    now: i64,
) -> Result<DomainCommit> {
    return_promoted_agent_to_shell(db, command, session_id, LaunchProfile::ClaudeCode, now)
}

pub fn return_promoted_agent_to_shell(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    profile: LaunchProfile,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let before = require_session(tx, session_id)?;
        ensure!(
            profile != LaunchProfile::Shell
                && before.kind == profile.kind()
                && before.archived_at.is_none(),
            "only an active {} card can return to Shell",
            profile.kind()
        );
        require_no_active_run(tx, session_id)?;
        tx.execute(
            "UPDATE sessions SET kind = 'shell', work_status = 'idle',
                 title = CASE WHEN title IN ('Claude', 'Codex', 'DSH', 'Antigravity') OR title = id
                              THEN 'Shell' ELSE title END,
                 updated_at = ?, last_activity_at = ?, version = version + 1
             WHERE id = ?",
            params![now, now, session_id],
        )?;
        let session = require_session(tx, session_id)?;
        events.push(session_event(
            command,
            "session.updated",
            &before,
            now,
            json!({"session": session}),
        ));
        Ok(serde_json::to_value(session)?)
    })
}

pub fn start_run(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &StartRunInput,
    committed_at: i64,
) -> Result<DomainCommit> {
    start_run_with_activity(db, command, input, committed_at, Some(input.now))
}

pub fn start_run_with_activity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &StartRunInput,
    committed_at: i64,
    activity_at: Option<i64>,
) -> Result<DomainCommit> {
    execute(db, command, committed_at, |tx, events| {
        let session = require_session(tx, &input.session_id)?;
        ensure!(
            session.archived_at.is_none(),
            "archived Session cannot start a new run"
        );
        let ordinal: i64 = tx.query_row(
            "SELECT COALESCE(MAX(ordinal), 0) + 1 FROM session_runs WHERE session_id = ?",
            [&input.session_id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO session_runs (
               id, session_id, ordinal, runtime_generation, profile, pid,
               status, cols, rows, started_at
             ) VALUES (?, ?, ?, ?, ?, ?, 'running', ?, ?, ?)",
            params![
                input.id,
                input.session_id,
                ordinal,
                input.runtime_generation,
                session.kind,
                input.pid,
                input.cols,
                input.rows,
                input.now
            ],
        )?;
        tx.execute(
            "UPDATE session_fork_intents
             SET state = 'starting', stage = 'restoring-provider', completed_steps = 1,
                 attempt = MAX(attempt, 1), attempt_count = MAX(attempt_count, 1),
                 started_at = ?, updated_at = ?
             WHERE session_id = ? AND operation_id = ? || session_id AND state = 'pending'",
            params![input.now, input.now, input.session_id, NATIVE_FORK_PREFIX],
        )?;
        tx.execute(
            "UPDATE sessions
             SET status = 'running',
                 work_status = CASE kind
                     WHEN 'claude-code' THEN CASE WHEN work_status = 'exited' THEN 'starting' ELSE work_status END
                     WHEN 'codex' THEN 'starting'
                     WHEN 'dsh' THEN 'starting'
                     WHEN 'antigravity' THEN 'starting'
                     ELSE 'idle'
                 END,
                 updated_at = ?, last_activity_at = COALESCE(?, last_activity_at),
                 version = version + 1
             WHERE id = ?",
            params![input.now, activity_at, input.session_id],
        )?;
        let run = serde_json::to_value(require_run(tx, &input.id)?)?;
        events.push(session_event(
            command,
            "session.run-started",
            &session,
            input.now,
            json!({"run": run}),
        ));
        Ok(run)
    })
}

pub fn finish_run(
    db: &mut Connection,
    command: &CommandMetadata,
    run_id: &str,
    exit_code: i64,
    signal: Option<i64>,
    now: i64,
    committed_at: i64,
) -> Result<DomainCommit> {
    finish_run_with_activity(
        db,
        command,
        run_id,
        exit_code,
        signal,
        now,
        committed_at,
        Some(now),
    )
}

/// Save the end of a run stopped by app shutdown without marking the session active again.
pub fn finish_run_on_shutdown(
    db: &mut Connection,
    command: &CommandMetadata,
    run_id: &str,
    exit_code: i64,
    signal: Option<i64>,
    now: i64,
) -> Result<DomainCommit> {
    finish_run_with_activity(db, command, run_id, exit_code, signal, now, now, None)
}

fn finish_run_with_activity(
    db: &mut Connection,
    command: &CommandMetadata,
    run_id: &str,
    exit_code: i64,
    signal: Option<i64>,
    now: i64,
    committed_at: i64,
    activity_at: Option<i64>,
) -> Result<DomainCommit> {
    execute(db, command, committed_at, |tx, events| {
        let before = require_run(tx, run_id)?;
        let session = require_session(tx, &before.session_id)?;
        let owns_work_status = before.profile != "claude-code"
            || tx
                .prepare(
                    "SELECT 1 FROM domain_events WHERE session_id = ?
                 AND event_type = 'provider-binding.recorded'
                 AND json_extract(payload_json, '$.runId') = ?",
                )?
                .exists(params![before.session_id, run_id])?;
        tx.execute(
            "UPDATE session_runs SET status = 'exited', ended_at = ?, exit_code = ?, signal = ?
             WHERE id = ?",
            params![now, exit_code, signal, run_id],
        )?;
        tx.execute(
            "UPDATE sessions
             SET status = CASE WHEN archived_at IS NULL THEN 'exited' ELSE 'archived' END,
                 work_status = CASE WHEN ? AND NOT (EXISTS (
                     SELECT 1 FROM provider_bindings WHERE session_id = sessions.id
                       AND provider = sessions.kind
                       AND ((work_status = 'error' AND restore_state = 'failed')
                         OR (provider = 'codex' AND work_status = 'starting' AND restore_state = 'restoring'))
                 )) THEN 'exited' ELSE work_status END,
                 updated_at = ?, last_activity_at = COALESCE(?, last_activity_at),
                 version = version + 1
             WHERE id = ?",
            params![owns_work_status, now, activity_at, before.session_id],
        )?;
        let run = serde_json::to_value(require_run(tx, run_id)?)?;
        events.push(session_event(
            command,
            "session.run-exited",
            &session,
            now,
            json!({"run": run}),
        ));
        Ok(run)
    })
}

pub struct ProviderBinding {
    pub id: String,
    pub provider_session_id: String,
    pub metadata: Value,
    pub resumable: bool,
    pub restore_state: String,
}

pub type ClaudeBinding = ProviderBinding;

pub(crate) const NATIVE_FORK_PREFIX: &str = "native-fork:";

pub struct ClaudeFork {
    pub source_id: String,
    pub metadata: Value,
    source_session: String,
    provider: String,
}

impl ClaudeFork {
    pub fn verify_source(&self, db: &Connection) -> Result<(String, ForkBinding)> {
        fork_source::accepted_binding(
            db,
            &self.source_session,
            &self.provider,
            &self.source_id,
            false,
        )
    }
}

pub fn pending_claude_fork(db: &Connection, session_id: &str) -> Result<Option<ClaudeFork>> {
    pending_provider_fork(db, session_id, "claude-code")
}

pub fn pending_provider_fork(
    db: &Connection,
    session_id: &str,
    provider: &str,
) -> Result<Option<ClaudeFork>> {
    Ok(db
        .query_row(
            &format!(
                "SELECT fork.source_provider_session_id, fork.permission_mode,
                         provider.metadata_json, fork.source_session_id
         FROM session_fork_intents AS fork
         JOIN sessions ON sessions.id = fork.source_session_id
         LEFT JOIN provider_bindings AS provider
           ON provider.id = ({}) AND provider.provider = fork.source_provider
           AND provider.provider_session_id = fork.source_provider_session_id
         WHERE fork.session_id = ? AND fork.operation_id = ? || fork.session_id
           AND fork.state = 'pending' AND fork.source_provider = ?",
                fork_source::CURRENT_BINDING
            ),
            params![session_id, NATIVE_FORK_PREFIX, provider],
            |row| {
                let permission: String = row.get(1)?;
                let stored: Option<String> = row.get(2)?;
                let binding: Value = stored
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or(Value::Null);
                Ok(ClaudeFork {
                    source_id: row.get(0)?,
                    source_session: row.get(3)?,
                    provider: provider.to_owned(),
                    metadata: {
                        let mut metadata = json!({
                        "providerConfigId": binding["providerConfigId"],
                        "model": binding["model"],
                        "permissionMode": permission,
                        });
                        if provider == "claude-code"
                            && (binding["modelSelection"] == "exact"
                                || binding["assignedRole"].is_string())
                        {
                            for key in CLAUDE_MODEL_FIELDS {
                                metadata[key] = binding[key].clone();
                            }
                        }
                        metadata
                    },
                })
            },
        )
        .optional()?)
}

pub fn unfinished_claude_forks(db: &Connection) -> Result<Vec<String>> {
    let mut query = db.prepare(
        "SELECT fork.session_id FROM session_fork_intents AS fork
         JOIN sessions ON sessions.id = fork.session_id
         WHERE fork.operation_id = ? || fork.session_id AND fork.state = 'starting'
           AND sessions.archived_at IS NULL",
    )?;
    Ok(query
        .query_map([NATIVE_FORK_PREFIX], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn has_unconfirmed_claude_fork(db: &Connection, session_id: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM session_fork_intents
         WHERE session_id = ? AND operation_id = ? || session_id AND state <> 'succeeded')",
        params![session_id, NATIVE_FORK_PREFIX],
        |row| row.get(0),
    )?)
}

pub fn fail_claude_fork(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    error: &str,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        if session.archived_at.is_some()
            || tx.execute(
                "UPDATE session_fork_intents
             SET state = 'failed', stage = 'failed', error_message = ?,
                 completed_at = ?, updated_at = ?, lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
             WHERE session_id = ? AND operation_id = ? || session_id
               AND state IN ('pending', 'starting')",
                params![error, now, now, session_id, NATIVE_FORK_PREFIX],
            )? == 0
        {
            return Ok(Value::Null);
        }
        tx.execute(
            "UPDATE sessions SET status = 'interrupted', work_status = 'error',
                 updated_at = ?, version = version + 1 WHERE id = ?",
            params![now, session_id],
        )?;
        let payload = json!({
            "result": "fork-failed", "sessionId": session_id,
            "provider": session.kind, "forkError": error,
        });
        events.push(session_event(
            command,
            "session.fork-failed",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
}

/// A permission exchange is owned by one Ready binding and one live run.
/// The ticket survives client/runtime failure; only its own reply may finish it.
pub struct ConversationPermissionWrite<'a> {
    pub provider: &'a str,
    pub card: &'a str,
    pub native: &'a str,
    pub binding: &'a str,
    pub run: &'a str,
    pub generation: &'a str,
    pub cwd: &'a Path,
    pub ticket: &'a str,
    pub codex_target: Option<&'a str>,
}

fn codex_yolo_verified(facts: &Value) -> bool {
    let policy = &facts["permission"]["Codex"];
    facts["provider"] == "Codex"
        && facts["network"] == true
        && facts["confirmed"] == true
        && facts["source"] == "Reply"
        && facts["read_scope"] == "Unrestricted"
        && policy["sandbox"] == "Unrestricted"
        && policy["approval"] == "Never"
        && policy["plan"].is_boolean()
}

fn codex_approval_pair(facts: &Value) -> Result<(&'static str, &'static str, &'static str)> {
    let policy = &facts["permission"]["Codex"];
    ensure!(facts["provider"] == "Codex" && facts["network"] == false
        && facts["confirmed"] == true && facts["source"] == "Reply"
        && facts["read_scope"].as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        && policy["sandbox"] == "ReadOnly" && policy["reviewer"] == "User", "Unverified Codex sandbox");
    match policy["approval"].as_str() {
        Some("OnRequest") => Ok(("on-request", "untrusted", "Untrusted")),
        Some("Untrusted") => Ok(("untrusted", "on-request", "OnRequest")),
        _ => bail!("Unsupported Codex approval"),
    }
}

pub fn write_conversation_permission(
    db: &Connection,
    write: ConversationPermissionWrite<'_>,
    verified: Option<&str>,
) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    let (provider, pending, binding) = match write.provider {
        "claude-code" => (
            "Claude",
            "claudePermissionPending",
            claude_binding(&tx, write.card)?,
        ),
        "antigravity" => (
            "Antigravity",
            "acpPermissionPending",
            antigravity_binding(&tx, write.card)?,
        ),
        "codex" => ("Codex", "codexPermissionPending", codex_binding(&tx, write.card)?),
        "dsh" => ("Dsh", "dshPermissionPending", dsh_binding(&tx, write.card)?),
        _ => bail!("Unsupported conversation permission provider"),
    };
    let mut binding = binding
        .filter(|b| b.resumable && b.id == write.binding && b.provider_session_id == write.native)
        .context("Conversation permission binding changed")?;
    let metadata = &mut binding.metadata;
    let baseline = &metadata["restore_baseline"];
    let cwd = write
        .cwd
        .to_str()
        .context("Invalid conversation directory")?;
    ensure!(
        metadata["provider"]
            .as_str()
            .is_none_or(|provider| provider == write.provider)
            && metadata["cwd"] == cwd
            && baseline["cwd"] == cwd
            && baseline["version"] == 1
            && baseline["facts"]["id"] == write.native
            && baseline["facts"]["provider"] == provider
            && metadata.get("catalogRollback").is_none(),
        "Conversation permission baseline changed"
    );
    if provider == "Codex" {
        let facts = &baseline["facts"];
        let profile = write.codex_target.and_then(CodexProfile::from_id);
        let plan = matches!(write.codex_target, Some("plan-on" | "plan-off"));
        let (original, mode, target) = if let Some(profile) = profile {
            let prior = CodexProfile::verified(facts).context("Unverified Codex sandbox")?;
            ensure!(prior != profile, "Codex sandbox already selected");
            (prior.id(), profile.id(), profile.id())
        } else if plan {
            ensure!(
                CodexProfile::verified(facts).is_some()
                    || codex_approval_pair(facts).is_ok()
                    || codex_yolo_verified(facts),
                "Unverified Codex session settings"
            );
            match facts["permission"]["Codex"]["plan"].as_bool() {
                Some(true) => ("plan-on", "plan-off", "PlanOff"),
                Some(false) => ("plan-off", "plan-on", "PlanOn"),
                None => bail!("Missing Codex plan baseline"),
            }
        } else { codex_approval_pair(facts)? };
        ensure!(write.codex_target == Some(mode), "Codex policy baseline changed");
        let ticket = json!({"id":write.ticket,"target":target});
        if let Some(actual) = verified {
            ensure!(metadata[pending] == ticket && (actual == mode || actual == original), "Codex session settings changed");
            if let Some(profile) = profile.filter(|_| actual == mode) {
                profile.store(&mut metadata["restore_baseline"]["facts"]);
                metadata["codexSandboxVerified"] = json!(true);
                metadata
                    .as_object_mut()
                    .unwrap()
                    .remove("codexApprovalVerified");
            } else if actual == mode && plan {
                metadata["restore_baseline"]["facts"]["permission"]["Codex"]["plan"] = json!(mode == "plan-on");
            } else if actual == mode {
                metadata["restore_baseline"]["facts"]["permission"]["Codex"]["approval"] = json!(target);
            }
            if !plan && profile.is_none() {
                metadata["codexApprovalVerified"] = json!(true);
            }
            metadata.as_object_mut().unwrap().remove(pending);
        } else {
            ensure!(metadata[pending].is_null(), "Codex approval unresolved");
            metadata[pending] = ticket;
        }
    } else if let Some(mode) = verified {
        ensure!(
            metadata[pending] == write.ticket,
            "Conversation permission ticket changed"
        );
        if write.provider == "dsh" {
            let permission = &mut metadata["restore_baseline"]["facts"]["permission"]["Dsh"];
            ensure!(permission["workspace_write"].is_boolean() && permission["plan"].is_boolean(),
                "DSH permission baseline changed");
            match mode {
                "read-only" => {
                    permission["workspace_write"] = json!(false);
                    permission["full_access"] = json!(false);
                }
                "workspace-write" => {
                    permission["workspace_write"] = json!(true);
                    permission["full_access"] = json!(false);
                }
                "danger-full-access" => {
                    permission["workspace_write"] = json!(true);
                    permission["full_access"] = json!(true);
                }
                "plan-on" | "plan-off" => permission["plan"] = json!(mode == "plan-on"),
                _ => bail!("Unsupported DSH policy"),
            }
        } else {
            let fact = match (write.provider, mode) {
                (_, "plan") => "Plan",
                (_, "default") => "Default",
                ("claude-code", "acceptEdits") => "AcceptEdits",
                ("claude-code", "bypassPermissions") => "BypassPermissions",
                ("antigravity", "accept-edits") => "AcceptEdits",
                ("antigravity", "auto") => "Auto",
                ("antigravity", "bypassPermissions") => "BypassPermissions",
                _ => bail!("Unsupported conversation permission"),
            };
            metadata["restore_baseline"]["facts"]["permission"] = json!({(provider):fact});
        }
        if write.provider == "claude-code" {
            metadata["permissionMode"] = json!(mode);
        }
        metadata
            .as_object_mut()
            .context("Invalid conversation metadata")?
            .remove(pending);
    } else {
        ensure!(
            metadata[pending].is_null(),
            "Conversation permission unresolved"
        );
        metadata[pending] = json!(write.ticket);
    }
    let changed = tx.execute(
        "UPDATE provider_bindings SET metadata_json=?1 WHERE id=?2 AND session_id=?3
         AND EXISTS (SELECT 1 FROM sessions WHERE id=?3 AND cwd=?4 AND archived_at IS NULL
                     AND kind=?7)
         AND EXISTS (SELECT 1 FROM session_runs WHERE id=?5 AND runtime_generation=?6
                     AND status='running' AND profile=?7 AND id=(SELECT id FROM
                     session_runs WHERE session_id=?3 ORDER BY ordinal DESC LIMIT 1))",
        params![
            serde_json::to_string(metadata)?,
            write.binding,
            write.card,
            cwd,
            write.run,
            write.generation,
            write.provider
        ],
    )?;
    ensure!(changed == 1, "Conversation permission run changed");
    tx.commit()?;
    Ok(())
}

pub enum SelectionProvider {
    Dsh { created: u64 },
    Codex,
    Antigravity,
    Claude,
}

pub struct ConversationSelection<'a> {
    pub card: &'a str,
    pub native: &'a str,
    pub provider: SelectionProvider,
    pub binding: &'a str,
    pub run: &'a str,
    pub generation: &'a str,
    pub cwd: &'a Path,
    pub model: &'a str,
    pub effort: Option<&'a str>,
}

/// Remember exactly what the running root read back. A late result must
/// not modify a new run, a rebound card, or a pending permission decision.
pub fn write_conversation_selection(db: &Connection, choice: ConversationSelection<'_>) -> Result<()> {
    let tx = db.unchecked_transaction()?;
    let (kind, current) = match choice.provider {
        SelectionProvider::Dsh { .. } => ("dsh", dsh_binding(&tx, choice.card)?),
        SelectionProvider::Codex => ("codex", codex_binding(&tx, choice.card)?),
        SelectionProvider::Antigravity => ("antigravity", antigravity_binding(&tx, choice.card)?),
        SelectionProvider::Claude => ("claude-code", claude_binding(&tx, choice.card)?),
    };
    let mut binding = current
        .filter(|b| b.resumable && b.id == choice.binding && b.provider_session_id == choice.native)
        .context("Conversation selection binding changed")?;
    let cwd = choice.cwd.to_str().context("Invalid conversation directory")?;
    let meta = &mut binding.metadata;
    let baseline = &meta["restore_baseline"];
    let facts = &baseline["facts"];
    let requires_confirmed = !matches!(choice.provider, SelectionProvider::Claude);
    ensure!(meta["provider"] == kind && meta["cwd"] == cwd
        && meta.get("catalogRollback").is_none() && baseline["cwd"] == cwd && baseline["version"] == 1
        && facts["id"] == choice.native && (!requires_confirmed || facts["confirmed"] == true)
        && !choice.model.is_empty() && choice.effort.is_none_or(|e| !e.is_empty()),
        "Conversation selection baseline changed");
    match choice.provider {
        SelectionProvider::Dsh { created } => {
            ensure!(meta["dshPermissionPending"].is_null() && facts["provider"] == "Dsh"
                && facts["dsh_created"] == created && created > 0, "DSH selection baseline changed");
        }
        SelectionProvider::Codex => {
            ensure!(choice.effort.is_some(), "Missing Codex reasoning effort");
            ensure!(meta["codexPermissionPending"].is_null(), "Codex permissions unconfirmed");
            ensure!(
                CodexProfile::verified(facts).is_some()
                    || codex_approval_pair(facts).is_ok()
                    || codex_yolo_verified(facts),
                "Unverified Codex selection"
            );
            if let Some(effort) = choice.effort
                && meta.get("reasoningEffort").is_some()
            {
                meta["reasoningEffort"] = json!(effort);
            }
        }
        SelectionProvider::Antigravity => {
            let gateway = baseline["fingerprint"]
                .as_str()
                .is_some_and(|fp| fp.contains("\ngateway:"));
            ensure!(
                choice.effort.is_some() || gateway,
                "Missing Antigravity reasoning effort"
            );
            ensure!(meta["acpPermissionPending"].is_null() && facts["provider"] == "Antigravity"
                && facts["source"] == "Reply" && facts["permission"]["Antigravity"].is_string(),
                "Antigravity selection baseline changed");
        }
        SelectionProvider::Claude => {
            ensure!(
                meta["claudePermissionPending"].is_null()
                    && facts["provider"] == "Claude"
                    && facts["route"].is_string()
                    && facts["token_source"].is_string(),
                "Claude selection baseline changed"
            );
            if let Some(role) = choice
                .model
                .strip_prefix("matou-role/")
                .filter(|r| matches!(*r, "opus" | "sonnet" | "haiku" | "fable"))
            {
                meta["assignedRole"] = json!(role);
            }
            if let Some(effort) = choice.effort {
                meta["effort"] = json!(effort);
            } else if let Some(obj) = meta.as_object_mut() {
                obj.remove("effort");
            }
        }
    }
    meta["model"] = json!(choice.model);
    if !matches!(choice.provider, SelectionProvider::Claude) {
        if let Some(effort) = choice.effort {
            if meta.get("providerSource").is_some() || meta.get("agentEffort").is_some() {
                meta["agentEffort"] = json!(effort);
            }
        } else if let Some(obj) = meta.as_object_mut() {
            obj.remove("agentEffort");
        }
    }
    meta["restore_baseline"]["facts"]["model"] = json!(choice.model);
    meta["restore_baseline"]["facts"]["effort"] = match choice.effort {
        Some(effort) => json!(effort),
        None => Value::Null,
    };
    let changed = tx.execute(
        "UPDATE provider_bindings SET metadata_json=?1 WHERE id=?2 AND session_id=?3
         AND EXISTS (SELECT 1 FROM sessions WHERE id=?3 AND cwd=?4 AND archived_at IS NULL AND kind=?7)
         AND EXISTS (SELECT 1 FROM session_runs WHERE id=?5 AND runtime_generation=?6
                     AND status='running' AND profile=?7 AND id=(SELECT id FROM
                     session_runs WHERE session_id=?3 ORDER BY ordinal DESC LIMIT 1))",
        params![serde_json::to_string(meta)?, choice.binding, choice.card, cwd, choice.run, choice.generation, kind],
    )?;
    ensure!(changed == 1, "Conversation selection run changed");
    tx.commit()?;
    Ok(())
}

pub fn claude_binding(db: &Connection, session_id: &str) -> Result<Option<ClaudeBinding>> {
    Ok(db
        .query_row(
            "SELECT id, provider_session_id, metadata_json, restore_state,
                (resume_state = 'available' AND (validated_at IS NOT NULL
                    OR CASE WHEN json_valid(metadata_json)
                       THEN json_extract(metadata_json, '$.loadedFromCatalog') = 1
                       ELSE 0 END IS TRUE)
                    AND invalidated_at IS NULL AND user_exited_at IS NULL
                    AND restore_state <> 'failed' AND provider_session_id <> '') AS resumable
         FROM provider_bindings WHERE session_id = ? AND provider = 'claude-code'
           AND EXISTS (SELECT 1 FROM sessions WHERE id = session_id AND kind = 'claude-code')
         ORDER BY CASE WHEN json_valid(metadata_json)
                    THEN json_type(metadata_json, '$.catalogRollback') IS NOT NULL ELSE 0 END DESC,
                  CASE WHEN (validated_at IS NOT NULL
                       OR CASE WHEN json_valid(metadata_json)
                          THEN json_extract(metadata_json, '$.loadedFromCatalog') = 1
                          ELSE 0 END IS TRUE)
                       AND provider_session_id <> ''
                       AND provider_session_id NOT LIKE 'pending-%' THEN 1 ELSE 0 END DESC,
                  updated_at DESC, (invalidated_at IS NULL) DESC, id DESC LIMIT 1",
            [session_id],
            |row| {
                let metadata: String = row.get("metadata_json")?;
                Ok(ClaudeBinding {
                    id: row.get("id")?,
                    provider_session_id: row.get("provider_session_id")?,
                    metadata: serde_json::from_str(&metadata).unwrap_or(Value::Null),
                    resumable: row.get("resumable")?,
                    restore_state: row.get("restore_state")?,
                })
            },
        )
        .optional()?)
}

pub fn codex_binding(db: &Connection, session_id: &str) -> Result<Option<ProviderBinding>> {
    runtime_provider_binding(db, session_id, "codex")
}

pub fn antigravity_binding(db: &Connection, session_id: &str) -> Result<Option<ProviderBinding>> {
    runtime_provider_binding(db, session_id, "antigravity")
}

pub fn dsh_binding(db: &Connection, session_id: &str) -> Result<Option<ProviderBinding>> {
    runtime_provider_binding(db, session_id, "dsh")
}

fn runtime_provider_binding(
    db: &Connection,
    session_id: &str,
    provider: &str,
) -> Result<Option<ProviderBinding>> {
    Ok(db
        .query_row(
            "SELECT id, provider_session_id, metadata_json, restore_state,
                (resume_state IN ('available', 'resumed') AND validated_at IS NOT NULL
                    AND invalidated_at IS NULL AND user_exited_at IS NULL
                    AND restore_state <> 'failed') AS resumable
             FROM provider_bindings WHERE session_id = ?1 AND provider = ?2
               AND EXISTS (SELECT 1 FROM sessions WHERE id = ?1 AND kind = ?2)
             ORDER BY CASE WHEN json_valid(metadata_json)
                        THEN json_type(metadata_json, '$.catalogRollback') IS NOT NULL ELSE 0 END DESC,
                      CASE WHEN restore_state IN ('restoring', 'failed') THEN 0
                           WHEN resume_state IN ('available', 'resumed')
                             AND validated_at IS NOT NULL AND invalidated_at IS NULL
                             AND user_exited_at IS NULL THEN 1 ELSE 2 END,
                      CASE WHEN resume_state IN ('available', 'resumed')
                             AND invalidated_at IS NULL THEN validated_at END DESC,
                      updated_at DESC, id DESC LIMIT 1",
            params![session_id, provider],
            |row| {
                let metadata: String = row.get("metadata_json")?;
                Ok(ProviderBinding {
                    id: row.get("id")?,
                    provider_session_id: row.get("provider_session_id")?,
                    metadata: serde_json::from_str(&metadata).unwrap_or(Value::Null),
                    resumable: row.get("resumable")?,
                    restore_state: row.get("restore_state")?,
                })
            },
        )
        .optional()?)
}

// Legacy cards can have a run but no binding. Their existing domain event
// records the failure without manufacturing a provider conversation identity.
pub fn unbound_codex_restore(db: &Connection, session_id: &str) -> Result<Option<Value>> {
    let payload: Option<String> = db
        .query_row(
            "SELECT payload_json FROM domain_events WHERE session_id = ?
           AND event_type = 'session.restore-state-changed'
           AND json_extract(payload_json, '$.provider') = 'codex'
         ORDER BY seq DESC LIMIT 1",
            [session_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(payload
        .and_then(|payload| serde_json::from_str::<Value>(&payload).ok())
        .filter(|payload| payload["bindingId"].is_null()))
}

/// A missing permission is distinct from an explicit default on rollback.
pub fn write_provider_permission(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    binding_id: &str,
    permission: Option<&Value>,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        let provider = session.kind.as_str();
        ensure!(
            matches!(provider, "claude-code" | "codex" | "dsh" | "antigravity"),
            "Unsupported permission provider"
        );
        let raw: String = tx.query_row(
            "SELECT metadata_json FROM provider_bindings
             WHERE id = ? AND session_id = ? AND provider = ?",
            params![binding_id, session_id, provider],
            |row| row.get(0),
        )?;
        let mut metadata: serde_json::Map<String, Value> = serde_json::from_str(&raw)?;
        if let Some(permission) = permission {
            metadata.insert("permissionMode".into(), permission.clone());
        } else {
            metadata.remove("permissionMode");
        }
        tx.execute(
            "UPDATE provider_bindings SET metadata_json = ? WHERE id = ?",
            params![serde_json::to_string(&metadata)?, binding_id],
        )?;
        let payload = json!({
            "sessionId": session_id, "bindingId": binding_id, "provider": provider,
            "permissionMode": permission,
        });
        events.push(session_event(
            command,
            "provider-binding.permission-mode-updated",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
}

#[derive(Clone, Copy)]
pub enum ClaudeRestore<'a> {
    Begin(&'a str),
    Ready {
        binding_id: &'a str,
        run_id: &'a str,
    },
    Fail {
        binding_id: &'a str,
        error: &'a str,
    },
    FailToStart {
        binding_id: &'a str,
        error: &'a str,
    },
    Retry,
    Fresh,
    PermissionFresh,
}

fn record_restore_failure(
    metadata: &mut serde_json::Map<String, Value>,
    change: ClaudeRestore<'_>,
    error: Option<&str>,
) {
    if let Some(error) = error {
        let mut reason = RestoreFailure::classify(error);
        if reason == RestoreFailure::Unknown && matches!(change, ClaudeRestore::FailToStart { .. })
        {
            reason = RestoreFailure::Startup;
        }
        metadata.insert("restoreFailure".into(), json!(reason));
    } else {
        metadata.remove("restoreFailure");
    }
}

pub struct ClaudeCatalogLoad<'a> {
    pub binding_id: &'a str,
    pub session_id: &'a str,
    pub scene_id: &'a str,
    pub cwd: &'a str,
    pub provider_session_id: &'a str,
    pub title: &'a str,
    pub model: Option<&'a str>,
    pub permission_mode: &'a str,
}

pub fn load_claude_catalog_binding(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeCatalogLoad<'_>,
    now: i64,
) -> Result<DomainCommit> {
    load_provider_catalog_binding(db, command, input, "claude-code", false, now)
}

pub fn catalog_binding_owners(
    db: &Connection,
    provider: &str,
    provider_ids: &[&str],
) -> Result<Vec<(String, String, String)>> {
    let mut query = db.prepare(
        "SELECT binding.provider_session_id, session.id, session.title
         FROM provider_bindings AS binding
         JOIN sessions AS session ON session.id = binding.session_id
         JOIN tasks ON tasks.id = session.task_id
         JOIN workspaces ON workspaces.id = tasks.workspace_id
         WHERE binding.provider = ?1
           AND (binding.resume_state = 'available'
                OR (?1 = 'codex' AND binding.resume_state = 'resumed'))
           AND binding.invalidated_at IS NULL AND binding.user_exited_at IS NULL
           AND session.kind = ?1 AND session.archived_at IS NULL
           AND tasks.archived_at IS NULL AND workspaces.archived_at IS NULL
           AND binding.provider_session_id IN (SELECT value FROM json_each(?2))
         ORDER BY binding.updated_at DESC, session.id",
    )?;
    let rows = query.query_map(
        params![provider, serde_json::to_string(provider_ids)?],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn provider_session_manual_titles(
    db: &Connection,
    provider: &str,
) -> Result<HashMap<String, String>> {
    read_provider_session_manual_titles(db, provider, None)
}

pub fn provider_session_manual_title(
    db: &Connection,
    provider: &str,
    provider_session_id: &str,
) -> Result<Option<String>> {
    Ok(
        read_provider_session_manual_titles(db, provider, Some(provider_session_id))?
            .into_values()
            .next(),
    )
}

fn read_provider_session_manual_titles(
    db: &Connection,
    provider: &str,
    provider_session_id: Option<&str>,
) -> Result<HashMap<String, String>> {
    let mut query = db.prepare(
        "WITH bindings AS (
             SELECT CASE WHEN binding.provider = 'codex' THEN lower(binding.provider_session_id)
                         ELSE binding.provider_session_id END AS provider_id,
                 binding.metadata_json, binding.resume_state, session.kind,
                 session.title, session.title_source, binding.updated_at, binding.id,
                 CASE WHEN binding.resume_state IN ('available', 'resumed')
                           AND binding.invalidated_at IS NULL AND binding.user_exited_at IS NULL
                           AND session.archived_at IS NULL AND session.kind = binding.provider
                      THEN 0 ELSE 1 END AS inactive
             FROM provider_bindings AS binding
             JOIN sessions AS session ON session.id = binding.session_id
             WHERE binding.provider = ?1 AND binding.provider_session_id <> ''
         ), ranked AS (
             SELECT *, row_number() OVER (
                 PARTITION BY provider_id ORDER BY inactive, updated_at DESC, id DESC
             ) AS rank
             FROM bindings
             WHERE ?2 IS NULL OR provider_id = CASE WHEN ?1 = 'codex' THEN lower(?2) ELSE ?2 END
         )
         SELECT provider_id, metadata_json, resume_state, kind, title, title_source
         FROM ranked WHERE rank = 1",
    )?;
    let mut rows = query.query(params![provider, provider_session_id])?;
    let mut titles = HashMap::new();
    while let Some(row) = rows.next()? {
        let raw: String = row.get("metadata_json")?;
        let metadata: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        let title: Option<String> = if let Some(value) = metadata.get("manualTitle") {
            value.as_str().map(str::to_owned)
        } else {
            let state: String = row.get("resume_state")?;
            let kind: String = row.get("kind")?;
            let source: Option<String> = row.get("title_source")?;
            if matches!(state.as_str(), "available" | "resumed")
                && kind == provider
                && source.as_deref() == Some("manual")
            {
                Some(row.get("title")?)
            } else {
                None
            }
        };
        if let Some(title) = title.as_deref().map(trim).filter(|title| !title.is_empty()) {
            titles.insert(row.get("provider_id")?, title.to_owned());
        }
    }
    Ok(titles)
}

pub fn ensure_codex_catalog_available(
    db: &Connection,
    session_id: &str,
    provider_session_id: &str,
) -> Result<()> {
    if let Some((_, owner, title)) =
        catalog_binding_owners(db, "codex", &[provider_session_id])?.first()
    {
        ensure!(owner != session_id, "已载入当前卡片");
        bail!("已载入“{title}”");
    }
    Ok(())
}

/// A confirmed handoff is valid for one active source in the destination scene.
/// Return its binding ID so the caller can retire exactly that card.
pub fn claude_catalog_source(
    db: &Connection,
    scene_id: &str,
    target: &str,
    provider_session_id: &str,
    expected_source: Option<&str>,
) -> Result<Option<String>> {
    let owners = catalog_binding_owners(db, "claude-code", &[provider_session_id])?;
    match owners.as_slice() {
        [] if expected_source.is_none() => Ok(None),
        [] => bail!("The confirmed source card no longer owns this session"),
        [(_, owner, _)] if owner == target => {
            if let Some(source) = expected_source {
                let binding = claude_binding(db, target)?.context("The session owner changed")?;
                ensure!(
                    binding.provider_session_id == provider_session_id
                        && binding.metadata["catalogTakeoverFrom"] == source,
                    "The confirmed source card no longer owns this session"
                );
            }
            Ok(None)
        }
        [(_, owner, _)] => {
            ensure!(
                expected_source == Some(owner.as_str()),
                "This session is already open in another card. Confirm the current source before loading."
            );
            let binding = claude_binding(db, owner)?
                .filter(|binding| {
                    binding.resumable
                        && binding.provider_session_id == provider_session_id
                        && binding.restore_state == "none"
                })
                .context("The confirmed source no longer has an available session")?;
            let in_scene: bool = db.query_row(
                "SELECT EXISTS (SELECT 1 FROM session_canvas_memberships
                 WHERE scene_id = ? AND session_id = ?)",
                params![scene_id, owner],
                |row| row.get(0),
            )?;
            ensure!(
                in_scene,
                "The confirmed source card is no longer in this scene"
            );
            Ok(Some(binding.id))
        }
        _ => bail!("More than one card owns this session. The source card is ambiguous."),
    }
}

#[derive(Serialize, Deserialize)]
struct CatalogRollback {
    source_binding: Option<String>,
    target_kind: String,
    target_title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_title_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_provider_title: Option<String>,
    target_status: String,
    target_work_status: String,
    target_activity: i64,
    previous_binding: Option<CatalogBindingSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_execution_context_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target_environment: Option<CatalogEnvironmentSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_context: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct CatalogEnvironmentSnapshot {
    local_execution_context_id: String,
    managed_worktree_id: Option<String>,
    active_target: String,
    state: String,
    error_message: Option<String>,
    updated_at: i64,
}

#[derive(Serialize, Deserialize)]
struct CatalogBindingSnapshot {
    resume_state: String,
    restore_state: String,
    restore_error: Option<String>,
    invalidated_at: Option<i64>,
    user_exited_at: Option<i64>,
    validated_at: Option<i64>,
    updated_at: i64,
    metadata_json: String,
}

pub struct CatalogReplacement<'a> {
    pub takeover_from: Option<&'a str>,
    pub source_cwd: Option<&'a str>,
}

pub fn load_provider_catalog_binding(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeCatalogLoad<'_>,
    provider: &str,
    completed_turn: bool,
    now: i64,
) -> Result<DomainCommit> {
    load_provider_catalog_binding_with_rollback(
        db,
        command,
        input,
        provider,
        completed_turn,
        None,
        now,
    )
}

pub fn load_provider_catalog_binding_with_rollback(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeCatalogLoad<'_>,
    provider: &str,
    completed_turn: bool,
    replacement: Option<CatalogReplacement<'_>>,
    now: i64,
) -> Result<DomainCommit> {
    ensure!(
        matches!(provider, "claude-code" | "codex" | "dsh" | "antigravity"),
        "Unsupported catalog provider"
    );
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, input.session_id)?;
        ensure!(session.archived_at.is_none(), "Session does not exist");
        let in_scene: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_canvas_memberships AS member
                JOIN scenes ON scenes.id = member.scene_id AND scenes.archived_at IS NULL
                WHERE member.session_id = ? AND member.scene_id = ?)",
            params![input.session_id, input.scene_id],
            |row| row.get(0),
        )?;
        ensure!(
            in_scene
                && session.cwd == input.cwd
                && matches!(
                    session.kind.as_str(),
                    "shell" | "claude-code" | "codex" | "dsh" | "antigravity"
                ),
            "Card is no longer available in this scene and working directory"
        );
        let workspace_id: String = tx
            .query_row(
                "SELECT workspace_id FROM tasks WHERE id = ? AND archived_at IS NULL",
                [&session.task_id],
                |row| row.get(0),
            )
            .optional()?
            .context("Session does not exist")?;
        let running: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_runs
                WHERE session_id = ? AND status IN ('starting', 'running'))",
            [input.session_id],
            |row| row.get(0),
        )?;
        ensure!(!running, "Card already has a running process");
        ensure!(
            !has_unconfirmed_claude_fork(tx, input.session_id)?,
            "Card has an unconfirmed fork"
        );

        let manual_title = provider_session_manual_title(tx, provider, input.provider_session_id)?;
        let title = manual_title.as_deref().unwrap_or(input.title);
        let title_source = if manual_title.is_some() {
            "manual"
        } else {
            "auto"
        };
        let provider_title = (!trim(input.title).is_empty()).then_some(input.title);

        let expected_source = replacement
            .as_ref()
            .and_then(|replacement| replacement.takeover_from);
        let source_binding = if provider == "claude-code" {
            claude_catalog_source(
                tx,
                input.scene_id,
                input.session_id,
                input.provider_session_id,
                expected_source,
            )?
        } else {
            None
        };
        if provider == "codex" {
            ensure_codex_catalog_available(tx, input.session_id, input.provider_session_id)?;
        }
        // A legacy title still lives on the card. Keep it on the old binding
        // before the card changes conversations.
        let previous_title = trim(&session.title);
        if session.title_source.as_deref() == Some("manual")
            && !previous_title.is_empty()
            && let Some(binding) = current_catalog_binding(tx, &session)?
            && !trim(&binding.provider_session_id).is_empty()
            && binding.metadata.get("manualTitle").is_none()
            && (session.kind != provider
                || binding.provider_session_id != input.provider_session_id)
        {
            tx.execute(
                "UPDATE provider_bindings SET metadata_json = ?
                 WHERE id = ? AND resume_state IN ('available', 'resumed')",
                params![
                    manual_binding_metadata(binding.metadata, Some(previous_title))?,
                    binding.id
                ],
            )?;
        }
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT id, metadata_json FROM provider_bindings
                 WHERE session_id = ? AND provider = ? AND provider_session_id = ?",
                params![input.session_id, provider, input.provider_session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let binding_id = existing.as_ref().map_or(input.binding_id, |(id, _)| id);
        let mut metadata: serde_json::Map<String, Value> = existing
            .as_ref()
            .and_then(|(_, metadata)| serde_json::from_str(metadata).ok())
            .unwrap_or_default();
        metadata.remove("invalidationReason");
        metadata.remove("restoreFailure");
        metadata.remove("restoreIssue");
        metadata.remove("provisional");
        metadata.remove("lastHookEvent");
        if let Some(title) = &manual_title {
            metadata.insert("manualTitle".into(), json!(title));
        } else {
            metadata.remove("manualTitle");
        }
        if provider != "claude-code" || metadata.get("modelSelection") != Some(&json!("exact")) {
            if let Some(model) = input.model {
                metadata.insert("model".into(), json!(model));
            } else {
                metadata.remove("model");
            }
        }
        // A catalog summary may report the provider default for an existing binding.
        metadata
            .entry("permissionMode")
            .or_insert_with(|| json!(input.permission_mode));
        metadata.extend([
            ("loadedFromCatalog".into(), json!(true)),
            ("spawnRevision".into(), json!(now)),
            (
                "observedUserPrompt".into(),
                json!(provider == "codex" && completed_turn),
            ),
            (
                "observedNormalStop".into(),
                json!(provider == "codex" && completed_turn),
            ),
            (
                "canFork".into(),
                json!(
                    provider == "claude-code"
                        || (provider == "codex" && completed_turn)
                        || (provider == "antigravity"
                            && metadata.get("canFork") == Some(&Value::Bool(true)))
                ),
            ),
        ]);
        if replacement.is_some() {
            let target_work_status = tx.query_row(
                "SELECT work_status FROM sessions WHERE id = ?",
                [input.session_id],
                |row| row.get(0),
            )?;
            let previous_binding = existing.as_ref().map(|(id, _)| tx.query_row(
                "SELECT resume_state, restore_state, restore_error, invalidated_at, user_exited_at,
                        validated_at, updated_at, metadata_json FROM provider_bindings WHERE id = ?",
                [id],
                |row| Ok(CatalogBindingSnapshot {
                    resume_state: row.get(0)?,
                    restore_state: row.get(1)?,
                    restore_error: row.get(2)?,
                    invalidated_at: row.get(3)?,
                    user_exited_at: row.get(4)?,
                    validated_at: row.get(5)?,
                    updated_at: row.get(6)?,
                    metadata_json: row.get(7)?,
                }),
            )).transpose()?;
            if let Some(source_binding) = &source_binding {
                let active: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM session_runs AS run
                       JOIN provider_bindings AS binding ON binding.session_id = run.session_id
                       WHERE binding.id = ? AND run.status IN ('starting', 'running'))",
                    [source_binding],
                    |row| row.get(0),
                )?;
                ensure!(!active, "The source card still has a running process");
                tx.execute(
                    "UPDATE provider_bindings SET resume_state = 'expired' WHERE id = ?",
                    [source_binding],
                )?;
                metadata.insert("catalogTakeoverFrom".into(), json!(expected_source));
            }
            let mut rollback = CatalogRollback {
                source_binding,
                target_kind: session.kind.clone(),
                target_title: session.title.clone(),
                target_title_source: session.title_source.clone(),
                target_provider_title: session.provider_title.clone(),
                target_status: session.status.clone(),
                target_work_status,
                target_activity: session.last_activity_at,
                previous_binding,
                target_cwd: None,
                target_execution_context_id: None,
                target_environment: None,
                created_context: None,
            };
            if let Some(source_cwd) = replacement.as_ref().and_then(|value| value.source_cwd)
                && source_cwd != session.cwd
            {
                relocate_catalog_target(
                    tx,
                    command,
                    &session,
                    &workspace_id,
                    source_cwd,
                    &mut rollback,
                    now,
                )?;
                metadata.insert("cwd".into(), json!(source_cwd));
            }
            metadata.insert("catalogRollback".into(), serde_json::to_value(rollback)?);
        } else {
            expire_other_catalog_bindings(tx, input.session_id, provider, binding_id, now)?;
        }
        tx.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                resume_state, restore_state, metadata_json, created_at, updated_at, validated_at)
             VALUES (?, ?, ?, ?, 'available', 'restoring', ?, ?, ?, ?)
             ON CONFLICT(session_id, provider, provider_session_id) DO UPDATE SET
                resume_state = excluded.resume_state, restore_state = excluded.restore_state,
                restore_error = NULL, invalidated_at = NULL, user_exited_at = NULL,
                validated_at = excluded.validated_at,
                metadata_json = excluded.metadata_json, updated_at = excluded.updated_at",
            params![
                binding_id,
                input.session_id,
                provider,
                input.provider_session_id,
                serde_json::to_string(&metadata)?,
                now,
                now,
                now
            ],
        )?;
        tx.execute(
            "UPDATE sessions SET kind = ?, title = ?, title_source = ?, provider_title = ?,
                 status = 'starting',
                 work_status = 'starting', updated_at = ?, last_activity_at = ?, version = version + 1
             WHERE id = ?",
            params![provider, title, title_source, provider_title, now, now, input.session_id],
        )?;
        let mut payload = json!({
            "sessionId": input.session_id, "provider": provider, "bindingId": binding_id,
            "providerSessionId": input.provider_session_id, "restoreState": "restoring",
            "restoreError": null, "spawnRevision": now,
        });
        let mut mode_changed = session_event(
            command,
            "session.mode-changed",
            &session,
            now,
            payload.clone(),
        );
        mode_changed.event_id = format!("{}:session.mode-changed", command.command_id);
        mode_changed.workspace_id = Some(workspace_id.clone());
        events.push(mode_changed);

        let dismissal = json!({
            "operation": "dismiss",
            "replacementKey": format!("provider-restore:{}", session.id),
        });
        let mut notification = session_event(
            command,
            "agent.notification",
            &session,
            now,
            json!({
                "targetSessionId": session.id,
                "provider": provider,
                "runId": format!("restore:{binding_id}"),
                "event": dismissal,
            }),
        );
        notification.event_id = format!("{}:agent.notification", command.command_id);
        notification.workspace_id = Some(workspace_id);
        payload["agentNotification"] = notification_projection(&notification);
        events.push(notification);
        Ok(payload)
    })
}

fn relocate_catalog_target(
    db: &Connection,
    command: &CommandMetadata,
    session: &Session,
    workspace_id: &str,
    source_cwd: &str,
    rollback: &mut CatalogRollback,
    now: i64,
) -> Result<()> {
    ensure!(
        Path::new(source_cwd).is_absolute(),
        "Catalog conversation directory must be absolute"
    );
    ensure!(
        !db.prepare("SELECT 1 FROM session_environment_transitions WHERE session_id = ?")?
            .exists([&session.id])?,
        "Card environment is already changing"
    );
    rollback.target_cwd = Some(session.cwd.clone());
    rollback.target_execution_context_id = Some(session.execution_context_id.clone());
    rollback.target_environment = db
        .query_row(
            "SELECT local_execution_context_id, managed_worktree_id, active_target, state,
                error_message, updated_at FROM session_environment_bindings WHERE session_id = ?",
            [&session.id],
            |row| {
                Ok(CatalogEnvironmentSnapshot {
                    local_execution_context_id: row.get(0)?,
                    managed_worktree_id: row.get(1)?,
                    active_target: row.get(2)?,
                    state: row.get(3)?,
                    error_message: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            },
        )
        .optional()?;
    let context_cwd: String = db.query_row(
        "SELECT cwd FROM execution_contexts WHERE id = ?",
        [&session.execution_context_id],
        |row| row.get(0),
    )?;
    let source_path = Path::new(source_cwd);
    let context_path = Path::new(&context_cwd);
    let within_context = source_path.starts_with(context_path)
        && !source_path
            .ancestors()
            .take_while(|path| *path != context_path)
            .any(|path| path.join(".git").exists());
    if !within_context {
        // Contexts can be shared by sibling cards. Give this card its own local
        // context instead of changing the directory beneath those siblings.
        let context_id = format!("catalog-context:{}", command.command_id);
        db.execute(
            "INSERT INTO execution_contexts (id, workspace_id, kind, cwd, created_at)
             VALUES (?, ?, 'plain-directory', ?, ?)",
            params![context_id, workspace_id, source_cwd, now],
        )?;
        db.execute(
            "INSERT INTO session_environment_bindings
                 (session_id, local_execution_context_id, active_target, state, updated_at)
             VALUES (?, ?, 'local', 'ready', ?)
             ON CONFLICT(session_id) DO UPDATE SET
                 local_execution_context_id = excluded.local_execution_context_id,
                 active_target = 'local', state = 'ready', error_message = NULL,
                 updated_at = excluded.updated_at",
            params![session.id, context_id, now],
        )?;
        db.execute(
            "UPDATE sessions SET execution_context_id = ? WHERE id = ?",
            params![context_id, session.id],
        )?;
        rollback.created_context = Some(context_id);
    }
    db.execute(
        "UPDATE sessions SET cwd = ? WHERE id = ?",
        params![source_cwd, session.id],
    )?;
    Ok(())
}

fn expire_other_catalog_bindings(
    db: &Connection,
    session: &str,
    provider: &str,
    binding: &str,
    now: i64,
) -> Result<()> {
    // Retiring an already expired binding again would make its historical
    // title look newer than a later clear on another card.
    db.execute(
        "UPDATE provider_bindings SET resume_state = 'expired', restore_state = 'none',
            restore_error = NULL, invalidated_at = ?,
            metadata_json = CASE WHEN provider = 'claude-code' AND json_valid(metadata_json)
                THEN json_remove(metadata_json, '$.restoreIssue') ELSE metadata_json END,
            updated_at = CASE WHEN resume_state = 'expired' AND invalidated_at IS NOT NULL
                              THEN updated_at ELSE ? END
         WHERE session_id = ? AND provider = ? AND id <> ?",
        params![now, now, session, provider, binding],
    )?;
    Ok(())
}

fn rollback_catalog_binding(
    db: &Connection,
    session: &Session,
    binding_id: &str,
    rollback: CatalogRollback,
    now: i64,
) -> Result<()> {
    if let (Some(cwd), Some(context)) =
        (&rollback.target_cwd, &rollback.target_execution_context_id)
    {
        if let Some(environment) = &rollback.target_environment {
            db.execute(
                "INSERT INTO session_environment_bindings
                     (session_id, local_execution_context_id, managed_worktree_id, active_target,
                      state, error_message, updated_at)
                 VALUES (?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(session_id) DO UPDATE SET
                     local_execution_context_id = excluded.local_execution_context_id,
                     managed_worktree_id = excluded.managed_worktree_id,
                     active_target = excluded.active_target, state = excluded.state,
                     error_message = excluded.error_message, updated_at = excluded.updated_at",
                params![
                    session.id,
                    environment.local_execution_context_id,
                    environment.managed_worktree_id,
                    environment.active_target,
                    environment.state,
                    environment.error_message,
                    environment.updated_at
                ],
            )?;
        } else {
            db.execute(
                "DELETE FROM session_environment_bindings WHERE session_id = ?",
                [&session.id],
            )?;
        }
        db.execute(
            "UPDATE sessions SET cwd = ?, execution_context_id = ? WHERE id = ?",
            params![cwd, context, session.id],
        )?;
        if let Some(created) = &rollback.created_context {
            db.execute(
                "DELETE FROM execution_contexts WHERE id = ?1
                   AND NOT EXISTS (SELECT 1 FROM sessions WHERE execution_context_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM tasks WHERE execution_context_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM worktrees WHERE execution_context_id = ?1)
                   AND NOT EXISTS (SELECT 1 FROM session_environment_bindings
                                   WHERE local_execution_context_id = ?1)",
                [created],
            )?;
        }
    }
    if let Some(previous) = rollback.previous_binding {
        db.execute(
            "UPDATE provider_bindings SET resume_state = ?, restore_state = ?, restore_error = ?,
                 invalidated_at = ?, user_exited_at = ?, validated_at = ?, updated_at = ?,
                 metadata_json = ? WHERE id = ?",
            params![
                previous.resume_state,
                previous.restore_state,
                previous.restore_error,
                previous.invalidated_at,
                previous.user_exited_at,
                previous.validated_at,
                previous.updated_at,
                previous.metadata_json,
                binding_id,
            ],
        )?;
    } else {
        db.execute("DELETE FROM provider_bindings WHERE id = ?", [binding_id])?;
    }
    if let Some(source) = rollback.source_binding {
        db.execute(
            "UPDATE provider_bindings SET resume_state = 'available'
             WHERE id = ? AND resume_state = 'expired' AND invalidated_at IS NULL
               AND user_exited_at IS NULL",
            [source],
        )?;
    }
    if session.archived_at.is_none() {
        db.execute(
            "UPDATE sessions SET kind = ?1, title = ?2,
                 title_source = COALESCE(?3, title_source),
                 provider_title = CASE WHEN ?3 IS NOT NULL THEN ?4 ELSE provider_title END,
                 status = ?5, work_status = ?6, last_activity_at = ?7, updated_at = ?8,
                 version = version + 1 WHERE id = ?9",
            params![
                rollback.target_kind,
                rollback.target_title,
                rollback.target_title_source,
                rollback.target_provider_title,
                rollback.target_status,
                rollback.target_work_status,
                rollback.target_activity,
                now,
                session.id,
            ],
        )?;
    }
    Ok(())
}

/// Cancel a staged takeover/replacement when the destination is disposed.
pub fn cancel_claude_catalog_load(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    revision: i64,
    now: i64,
) -> Result<()> {
    cancel_provider_catalog_load(db, command, session_id, "claude-code", revision, now)
}

pub fn cancel_provider_catalog_load(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    provider: &str,
    revision: i64,
    now: i64,
) -> Result<()> {
    execute(db, command, now, |tx, _| {
        let binding = if provider == "claude-code" {
            claude_binding(tx, session_id)?
        } else {
            runtime_provider_binding(tx, session_id, provider)?
        };
        let Some(binding) = binding else {
            return Ok(Value::Null);
        };
        if binding.metadata["spawnRevision"] == revision
            && let Some(rollback) = binding.metadata.get("catalogRollback")
        {
            let session = require_session(tx, session_id)?;
            rollback_catalog_binding(
                tx,
                &session,
                &binding.id,
                serde_json::from_value(rollback.clone())?,
                now,
            )?;
        }
        Ok(Value::Null)
    })?;
    Ok(())
}

/// A process from the previous runtime cannot finish confirming its candidate.
pub fn rollback_interrupted_catalog_loads(db: &mut Connection, now: i64) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let staged = {
        let mut query = tx.prepare(
            "SELECT id, session_id, json_extract(metadata_json, '$.catalogRollback')
             FROM provider_bindings WHERE CASE WHEN json_valid(metadata_json)
                   THEN json_type(metadata_json, '$.catalogRollback') = 'object' ELSE 0 END",
        )?;
        query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (binding_id, session_id, rollback) in staged {
        let session = require_session(&tx, &session_id)?;
        rollback_catalog_binding(
            &tx,
            &session,
            &binding_id,
            serde_json::from_str(&rollback)?,
            now,
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn change_claude_restore(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    change: ClaudeRestore<'_>,
    now: i64,
) -> Result<Option<DomainCommit>> {
    change_claude_restore_with_issue(db, command, session_id, change, None, now)
}

pub fn change_claude_restore_with_issue(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    change: ClaudeRestore<'_>,
    issue: Option<&Value>,
    now: i64,
) -> Result<Option<DomainCommit>> {
    let Some(binding) = claude_binding(db, session_id)? else {
        return Ok(None);
    };
    let mut metadata = binding.metadata.as_object().cloned().unwrap_or_default();
    let (resume, restore, error, update_session) = match change {
        ClaudeRestore::Begin(id)
            if binding.id == id && binding.resumable && binding.restore_state != "restoring" =>
        {
            ("available", "restoring", None, None)
        }
        ClaudeRestore::Fail { binding_id, error }
        | ClaudeRestore::FailToStart { binding_id, error }
            if binding.id == binding_id && binding.resumable =>
        {
            ("failed", "failed", Some(error), Some("error"))
        }
        ClaudeRestore::Retry | ClaudeRestore::Fresh if binding.restore_state == "failed" => {
            let revision = metadata
                .get("spawnRevision")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            metadata.insert("spawnRevision".into(), json!(revision.saturating_add(1)));
            match change {
                ClaudeRestore::Retry => ("available", "restoring", None, Some("starting")),
                _ => ("expired", "none", None, Some("starting")),
            }
        }
        ClaudeRestore::PermissionFresh if !binding.resumable => {
            ("expired", "none", None, Some("starting"))
        }
        _ => return Ok(None),
    };
    metadata.remove("restoreIssue");
    if restore == "failed"
        && let Some(issue) = issue
    {
        metadata.insert("restoreIssue".into(), issue.clone());
    }
    record_restore_failure(&mut metadata, change, error);
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        let rollback = error.and_then(|_| metadata.remove("catalogRollback"));
        if let Some(rollback) = rollback {
            rollback_catalog_binding(
                tx,
                &session,
                &binding.id,
                serde_json::from_value(rollback)?,
                now,
            )?;
        } else {
            ensure!(
                session.archived_at.is_none() && session.kind == "claude-code",
                "Claude restore requires an active Claude Code card"
            );
            tx.execute(
            "UPDATE provider_bindings SET resume_state = ?, restore_state = ?, restore_error = ?,
                 user_exited_at = NULL, metadata_json = ?, updated_at = ?,
                 invalidated_at = CASE WHEN ? = 'available' THEN NULL
                   WHEN ? = 'expired' THEN COALESCE(invalidated_at, ?) ELSE ? END
             WHERE id = ?",
            params![
                resume,
                restore,
                error,
                serde_json::to_string(&metadata)?,
                now,
                resume,
                resume,
                now,
                now,
                binding.id
            ],
        )?;
            if let Some(work_status) = update_session {
                tx.execute(
                    "UPDATE sessions SET
                     status = CASE WHEN ? = 'starting' THEN 'starting' ELSE status END,
                     work_status = ?, updated_at = ?, version = version + 1 WHERE id = ?",
                    params![work_status, work_status, now, session_id],
                )?;
            }
        }
        let payload = json!({
            "sessionId": session_id, "provider": "claude-code",
            "bindingId": binding.id, "providerSessionId": binding.provider_session_id,
            "restoreState": restore, "restoreError": error,
            "spawnRevision": metadata.get("spawnRevision"),
        });
        events.push(session_event(
            command,
            "session.restore-state-changed",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
    .map(Some)
}

pub fn change_codex_restore(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    change: ClaudeRestore<'_>,
    failure_title: &str,
    now: i64,
) -> Result<Option<DomainCommit>> {
    change_runtime_provider_restore(db, command, session_id, "codex", change, failure_title, now)
}

pub fn change_dsh_restore(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    change: ClaudeRestore<'_>,
    now: i64,
) -> Result<Option<DomainCommit>> {
    change_runtime_provider_restore(db, command, session_id, "dsh", change, "DSH", now)
}

pub fn change_antigravity_restore(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    change: ClaudeRestore<'_>,
    now: i64,
) -> Result<Option<DomainCommit>> {
    change_runtime_provider_restore(
        db,
        command,
        session_id,
        "antigravity",
        change,
        "Antigravity",
        now,
    )
}

fn change_runtime_provider_restore(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    provider: &str,
    change: ClaudeRestore<'_>,
    failure_title: &str,
    now: i64,
) -> Result<Option<DomainCommit>> {
    let binding = runtime_provider_binding(db, session_id, provider)?;
    let target = binding.as_ref().map(|binding| binding.id.as_str());
    let unbound = if binding.is_none() && provider == "codex" {
        unbound_codex_restore(db, session_id)?
    } else {
        None
    };
    let previous = binding
        .as_ref()
        .map(|binding| binding.restore_state.as_str())
        .or_else(|| {
            unbound
                .as_ref()
                .and_then(|event| event["restoreState"].as_str())
        });
    let mut metadata = binding
        .as_ref()
        .and_then(|binding| binding.metadata.as_object())
        .cloned()
        .unwrap_or_default();
    let (resume, restore, error, work) = match change {
        ClaudeRestore::Begin(id)
            if target == Some(id)
                && binding.as_ref().is_some_and(|binding| binding.resumable)
                && previous != Some("restoring") =>
        {
            ("available", "restoring", None, Some("starting"))
        }
        ClaudeRestore::Ready { binding_id, .. }
            if provider == "codex"
                && target == Some(binding_id)
                && previous == Some("restoring") =>
        {
            ("available", "none", None, None)
        }
        ClaudeRestore::Fail { binding_id, error }
        | ClaudeRestore::FailToStart { binding_id, error }
            if target.unwrap_or_default() == binding_id && previous != Some("failed") =>
        {
            ("failed", "failed", Some(error), Some("error"))
        }
        ClaudeRestore::Retry if previous == Some("failed") => {
            ("available", "restoring", None, Some("starting"))
        }
        ClaudeRestore::Fresh if previous == Some("failed") => {
            ("expired", "none", None, Some("starting"))
        }
        _ => return Ok(None),
    };
    record_restore_failure(&mut metadata, change, error);
    let revision = match change {
        ClaudeRestore::Retry | ClaudeRestore::Fresh => {
            let revision = metadata
                .get("spawnRevision")
                .and_then(Value::as_i64)
                .or_else(|| unbound.as_ref().and_then(|e| e["spawnRevision"].as_i64()))
                .unwrap_or(0)
                .saturating_add(1);
            metadata.insert("spawnRevision".into(), json!(revision));
            Some(revision)
        }
        _ => metadata
            .get("spawnRevision")
            .and_then(Value::as_i64)
            .or_else(|| {
                unbound
                    .as_ref()
                    .and_then(|event| event["spawnRevision"].as_i64())
            }),
    };
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        ensure!(
            session.archived_at.is_none() && session.kind == provider,
            if provider == "codex" {
                "Codex restore requires an active Codex card"
            } else if provider == "antigravity" {
                "Antigravity restore requires an active Antigravity card"
            } else {
                "DSH restore requires an active DSH card"
            }
        );
        if let ClaudeRestore::Ready { run_id, .. } = change {
            let run = require_run(tx, run_id)?;
            ensure!(
                run.session_id == session_id && run.status == "running",
                "Codex restore requires the current live run"
            );
        }
        if let Some(rollback) = error.and_then(|_| metadata.remove("catalogRollback")) {
            rollback_catalog_binding(
                tx,
                &session,
                target.context("Catalog rollback requires a provider binding")?,
                serde_json::from_value(rollback)?,
                now,
            )?;
        } else {
            if matches!(change, ClaudeRestore::Fresh) {
                tx.execute(
                    "UPDATE provider_bindings SET resume_state = 'expired', restore_state = 'none',
                         restore_error = NULL, invalidated_at = COALESCE(invalidated_at, ?)
                     WHERE session_id = ? AND provider = ? AND id <> ?",
                    params![now, session_id, provider, target.unwrap_or_default()],
                )?;
            }
            if let Some(id) = target {
                tx.execute(
                    "UPDATE provider_bindings SET resume_state = ?, restore_state = ?, restore_error = ?,
                        metadata_json = ?, updated_at = ?, user_exited_at = NULL,
                        invalidated_at = CASE WHEN ? = 'available' THEN NULL ELSE ? END
                     WHERE id = ?",
                    params![resume, restore, error, serde_json::to_string(&metadata)?, now, resume, now, id],
                )?;
            }
            if let Some(work) = work {
                tx.execute(
                    "UPDATE sessions SET work_status = ?, updated_at = ?, version = version + 1
                     WHERE id = ?",
                    params![work, now, session_id],
                )?;
            }
        }
        let mut payload = json!({
            "sessionId": session_id, "provider": provider, "bindingId": target,
            "providerSessionId": binding.as_ref().map(|binding| &binding.provider_session_id),
            "restoreState": restore, "restoreError": error, "spawnRevision": revision,
        });
        if let ClaudeRestore::Ready { run_id, .. } = change {
            payload["runId"] = json!(run_id);
        }
        events.push(session_event(
            command, "session.restore-state-changed", &session, now, payload.clone(),
        ));
        let replacement_key = format!("provider-restore:{session_id}");
        let notification = match change {
            ClaudeRestore::Fail { error, .. } | ClaudeRestore::FailToStart { error, .. } => Some(json!({
                "operation": "upsert", "replacementKey": replacement_key, "eventType": "error",
                "title": failure_title, "body": error, "sound": true,
            })),
            ClaudeRestore::Retry | ClaudeRestore::Fresh => Some(json!({
                "operation": "dismiss", "replacementKey": replacement_key,
            })),
            _ => None,
        };
        if let Some(notification) = notification {
            let mut event = session_event(command, "agent.notification", &session, now, json!({
                "targetSessionId": session_id, "provider": provider,
                "runId": format!("restore:{}", target.unwrap_or(session_id)), "event": notification,
            }));
            event.event_id.push_str(":agent.notification");
            event.workspace_id = Some(tx.query_row(
                "SELECT workspace_id FROM tasks WHERE id = ?", [&session.task_id], |row| row.get(0),
            )?);
            payload["agentNotification"] = notification_projection(&event);
            events.push(event);
        }
        Ok(payload)
    }).map(Some)
}

pub struct ProviderIdentity<'a> {
    pub binding_id: &'a str,
    pub session_id: &'a str,
    pub run_id: &'a str,
    pub generation: &'a str,
    pub provider_session_id: &'a str,
    pub expected_id: Option<&'a str>,
    pub launch_metadata: &'a Value,
    pub observed_metadata: &'a Value,
    pub event_name: &'a str,
    pub first_for_run: bool,
}

pub type ClaudeIdentity<'a> = ProviderIdentity<'a>;

const CLAUDE_MODEL_FIELDS: [&str; 5] = [
    "providerConfigId",
    "model",
    "assignedRole",
    "effort",
    "modelSelection",
];

pub struct ClaudeModelUpdate<'a> {
    pub session_id: &'a str,
    pub run_id: &'a str,
    pub generation: &'a str,
    pub provider_session_id: &'a str,
    pub selected: &'a ClaudeModelSelection,
}

pub fn record_claude_model_selection(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeModelUpdate<'_>,
    now: i64,
) -> Result<Option<DomainCommit>> {
    let binding = |db: &Connection| -> Result<Option<ClaudeBinding>> {
        Ok(claude_binding(db, input.session_id)?.filter(|binding| {
            binding.resumable
                && binding.restore_state == "none"
                && binding.provider_session_id == input.provider_session_id
        }))
    };
    let Some(current) = binding(db)? else {
        return Ok(None);
    };
    let selected = input.selected;
    let exact = !selected.follows_role;
    // A native effort edit is also a card change, even for the same model.
    if current.metadata["providerConfigId"] == selected.provider_id
        && current.metadata["model"] == selected.model
        && current.metadata["assignedRole"].as_str() == selected.role
        && (current.metadata["modelSelection"] == "exact") == exact
        && current.metadata["effort"].as_str() == selected.effort.as_deref()
    {
        return Ok(None);
    }
    let mut fields = json!({
        "providerConfigId": selected.provider_id,
        "model": selected.model,
        "assignedRole": selected.role,
        "effort": selected.effort,
    });
    if exact {
        fields["modelSelection"] = json!("exact");
    }
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, input.session_id)?;
        let owns_run: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM session_runs WHERE id = ? AND runtime_generation = ?
                AND status = 'running' AND profile = 'claude-code' AND id =
                (SELECT id FROM session_runs WHERE session_id = ? ORDER BY ordinal DESC LIMIT 1))",
            params![input.run_id, input.generation, input.session_id],
            |row| row.get(0),
        )?;
        ensure!(
            session.archived_at.is_none() && session.kind == "claude-code" && owns_run,
            "Claude model selection no longer owns its SessionRun"
        );
        let current = binding(tx)?.context("Claude model selection no longer owns its binding")?;
        let mut metadata = current.metadata.as_object().cloned().unwrap_or_default();
        for key in CLAUDE_MODEL_FIELDS {
            if let Some(value) = fields.get(key) {
                metadata.insert(key.into(), value.clone());
            } else {
                metadata.remove(key);
            }
        }
        tx.execute(
            "UPDATE provider_bindings SET metadata_json = ?, updated_at = ? WHERE id = ?",
            params![serde_json::to_string(&metadata)?, now, current.id],
        )?;
        let payload = json!({
            "sessionId": input.session_id, "runId": input.run_id, "provider": "claude-code",
            "providerSessionId": input.provider_session_id, "bindingId": current.id,
            "metadata": fields, "restoreState": "none", "restoreError": null,
        });
        events.push(session_event(
            command,
            "provider-binding.recorded",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
    .map(Some)
}

/// Native editors may change the primary model and level, never the
/// provider, credentials, permission policy or auxiliary destinations.
pub fn record_card_selection(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run: &str,
    generation: &str,
    binding: &ProviderBinding,
    model: &str,
    effort: Option<&str>,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        let current = match session.kind.as_str() {
            "codex" => codex_binding(tx, session_id)?,
            "dsh" => dsh_binding(tx, session_id)?,
            "antigravity" => antigravity_binding(tx, session_id)?,
            _ => None,
        }
        .context("Missing managed card")?;
        ensure!(
            current.id == binding.id
                && current.metadata == binding.metadata
                && current.resumable
                && current.restore_state == "none"
                && session.archived_at.is_none()
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_runs WHERE id=? AND runtime_generation=?
                 AND profile=? AND status='running' AND id=(SELECT id FROM session_runs
                 WHERE session_id=? ORDER BY ordinal DESC LIMIT 1))",
                    params![run, generation, session.kind, session_id],
                    |row| row.get::<_, bool>(0)
                )?,
            "Native selection no longer owns the card"
        );
        let mut metadata = current.metadata;
        metadata["model"] = json!(model);
        metadata["agentEffort"] = json!(effort);
        if session.kind == "codex" {
            metadata["reasoningEffort"] = json!(effort);
        }
        if session.kind == "antigravity" {
            metadata["agentWindows"][model] = metadata["agentSharedWindow"].clone();
        }
        tx.execute(
            "UPDATE provider_bindings SET metadata_json=?,updated_at=? WHERE id=?",
            params![serde_json::to_string(&metadata)?, now, current.id],
        )?;
        let fields = json!({"model":model,"agentEffort":effort});
        let payload = json!({"sessionId":session_id,"runId":run,"provider":session.kind,
            "providerSessionId":current.provider_session_id,"bindingId":current.id,
            "metadata":fields,"restoreState":"none","restoreError":null});
        events.push(session_event(
            command,
            "provider-binding.recorded",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
}

/// Persist a verified same-provider hot model/effort switch on a bound card so
/// cold restarts launch directly with the last active model, effort, and window.
pub fn record_hot_card_selection(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run: &str,
    generation: &str,
    binding: &ProviderBinding,
    model: &str,
    effort: Option<&str>,
    context_window: Option<u64>,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        let current = match session.kind.as_str() {
            "codex" => codex_binding(tx, session_id)?,
            "dsh" => dsh_binding(tx, session_id)?,
            "antigravity" => antigravity_binding(tx, session_id)?,
            _ => None,
        }
        .context("Missing managed card")?;
        ensure!(
            current.id == binding.id
                && current.resumable
                && current.restore_state == "none"
                && session.archived_at.is_none()
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_runs WHERE id=? AND runtime_generation=?
                 AND profile=? AND status='running' AND id=(SELECT id FROM session_runs
                 WHERE session_id=? ORDER BY ordinal DESC LIMIT 1))",
                    params![run, generation, session.kind, session_id],
                    |row| row.get::<_, bool>(0)
                )?,
            "Hot selection no longer owns the card"
        );
        let mut metadata = current.metadata;
        metadata["model"] = json!(model);
        metadata["agentEffort"] = json!(effort);
        if let Some(window) = context_window
            && metadata["agentContextWindow"]
                .as_u64()
                .is_some_and(|existing| existing > window)
        {
            metadata["agentContextWindow"] = json!(window);
        }
        if session.kind == "codex" {
            metadata["reasoningEffort"] = json!(effort);
        }
        if session.kind == "antigravity" {
            let window = context_window
                .map(|w| json!(w))
                .unwrap_or_else(|| metadata["agentSharedWindow"].clone());
            if !metadata["agentWindows"].is_object() {
                metadata["agentWindows"] = json!({});
            }
            metadata["agentWindows"][model] = window;
        }
        tx.execute(
            "UPDATE provider_bindings SET metadata_json=?,updated_at=? WHERE id=?",
            params![serde_json::to_string(&metadata)?, now, current.id],
        )?;
        let fields = json!({"model": model, "agentEffort": effort, "agentContextWindow": context_window});
        let payload = json!({"sessionId": session_id, "runId": run, "provider": session.kind,
            "providerSessionId": current.provider_session_id, "bindingId": current.id,
            "metadata": fields, "restoreState": "none", "restoreError": null});
        events.push(session_event(
            command,
            "provider-binding.recorded",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
}

/// Persist a verified in-place official subscription model/effort switch on a
/// bound Antigravity or Codex card so cold restarts restore the active choice.
pub fn record_official_card_selection(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run: &str,
    generation: &str,
    binding: &ProviderBinding,
    patch: &Value,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        let current = match session.kind.as_str() {
            "codex" => codex_binding(tx, session_id)?,
            "antigravity" => antigravity_binding(tx, session_id)?,
            _ => None,
        }
        .context("Missing official card binding")?;
        ensure!(
            current.id == binding.id
                && current.resumable
                && current.restore_state == "none"
                && session.archived_at.is_none()
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM session_runs WHERE id=? AND runtime_generation=?
                 AND profile=? AND status='running' AND id=(SELECT id FROM session_runs
                 WHERE session_id=? ORDER BY ordinal DESC LIMIT 1))",
                    params![run, generation, session.kind, session_id],
                    |row| row.get::<_, bool>(0)
                )?,
            "Official in-place selection no longer owns the card"
        );
        let mut metadata = current.metadata;
        if let (Some(dest), Some(src)) = (metadata.as_object_mut(), patch.as_object()) {
            for (k, v) in src {
                dest.insert(k.clone(), v.clone());
            }
        }
        tx.execute(
            "UPDATE provider_bindings SET metadata_json=?,updated_at=? WHERE id=?",
            params![serde_json::to_string(&metadata)?, now, current.id],
        )?;
        let payload = json!({
            "sessionId": session_id,
            "runId": run,
            "provider": session.kind,
            "providerSessionId": current.provider_session_id,
            "bindingId": current.id,
            "metadata": patch,
            "restoreState": "none",
            "restoreError": null,
        });
        events.push(session_event(
            command,
            "provider-binding.recorded",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
}



pub fn record_claude_identity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeIdentity<'_>,
    now: i64,
) -> Result<DomainCommit> {
    record_provider_identity(db, command, input, "claude-code", None, false, now)
}

pub fn record_claude_catalog_identity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeIdentity<'_>,
    now: i64,
) -> Result<DomainCommit> {
    record_provider_identity(db, command, input, "claude-code", None, true, now)
}

pub struct ClaudeContinuation<'a> {
    pub session_id: &'a str,
    pub source_provider_session_id: &'a str,
    pub target_provider_session_id: &'a str,
    pub new_binding_id: &'a str,
}

pub struct ClaudeContinuationObservation<'a> {
    pub run_id: &'a str,
    pub generation: &'a str,
    pub event_name: &'a str,
    pub metadata: &'a Map<String, Value>,
}

pub fn record_claude_continuation(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeContinuation<'_>,
    observation: &ClaudeContinuationObservation<'_>,
    now: i64,
) -> Result<DomainCommit> {
    write_claude_continuation(db, command, input, None, Some(observation), now)
        .map(|(_, commit)| commit)
}

pub fn advance_claude_continuation_binding(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeContinuation<'_>,
    source_binding_id: &str,
    now: i64,
) -> Result<(ClaudeBinding, DomainCommit)> {
    write_claude_continuation(db, command, input, Some(source_binding_id), None, now)
}

fn write_claude_continuation(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ClaudeContinuation<'_>,
    source_binding_id: Option<&str>,
    observation: Option<&ClaudeContinuationObservation<'_>>,
    now: i64,
) -> Result<(ClaudeBinding, DomainCommit)> {
    let mut binding = None;
    let target = input.target_provider_session_id;
    let commit = execute(db, command, now, |tx, events| {
        let session = require_session(tx, input.session_id)?;
        ensure!(
            session.archived_at.is_none() && session.kind == "claude-code",
            "Claude continuation requires an active Claude card"
        );
        if let Some(observation) = observation {
            let owns_run: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM session_runs WHERE id = ? AND runtime_generation = ?
                   AND status = 'running' AND profile = 'claude-code' AND id =
                   (SELECT id FROM session_runs WHERE session_id = ? ORDER BY ordinal DESC LIMIT 1))",
                params![observation.run_id, observation.generation, input.session_id],
                |row| row.get(0),
            )?;
            ensure!(
                owns_run,
                "Claude continuation no longer owns its SessionRun"
            );
        }
        let source = claude_binding(tx, input.session_id)?
            .filter(|source| {
                source.resumable
                    && source.provider_session_id == input.source_provider_session_id
                    && source.metadata.get("catalogRollback").is_none()
                    && source_binding_id.is_none_or(|id| source.id == id)
            })
            .context("Claude continuation no longer owns its source binding")?;
        ensure!(
            !target.is_empty() && target != source.provider_session_id,
            "Invalid Claude continuation target"
        );
        let occupied: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM provider_bindings b JOIN sessions s ON s.id = b.session_id
               WHERE b.provider = 'claude-code' AND b.provider_session_id = ?
                 AND s.id <> ? AND s.archived_at IS NULL AND s.kind = 'claude-code'
                 AND b.resume_state = 'available' AND b.invalidated_at IS NULL
                 AND b.user_exited_at IS NULL AND b.restore_state <> 'failed')",
            params![target, input.session_id],
            |row| row.get(0),
        )?;
        ensure!(
            !occupied,
            "Claude continuation target belongs to another active card"
        );
        let blocked: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM provider_bindings
               WHERE session_id = ? AND provider = 'claude-code' AND provider_session_id = ?
                 AND (user_exited_at IS NOT NULL OR CASE WHEN json_valid(metadata_json)
                     THEN json_type(metadata_json, '$.catalogRollback') IS NOT NULL ELSE 0 END))",
            params![input.session_id, target],
            |row| row.get(0),
        )?;
        ensure!(!blocked, "Claude continuation target cannot be reactivated");

        let mut metadata = source.metadata.as_object().cloned().unwrap_or_default();
        metadata.remove("restoreIssue");
        for key in ["invalidationReason", "restoreFailure", "provisional"] {
            metadata.remove(key);
        }
        if let Some(observation) = observation {
            let has_model_binding = metadata.get("modelSelection") == Some(&json!("exact"))
                || metadata.get("assignedRole").is_some_and(Value::is_string);
            for key in ["cwd", "permissionMode", "model"] {
                if (key != "model" || !has_model_binding)
                    && let Some(value) = observation.metadata.get(key)
                {
                    metadata.insert(key.into(), value.clone());
                }
            }
            metadata.insert("lastHookEvent".into(), json!(observation.event_name));
            for (key, event) in [
                ("observedUserPrompt", "UserPromptSubmit"),
                ("observedNormalStop", "Stop"),
            ] {
                if observation.event_name == event {
                    metadata.insert(key.into(), Value::Bool(true));
                }
            }
            if metadata.get("observedUserPrompt") == Some(&Value::Bool(true))
                && metadata.get("observedNormalStop") == Some(&Value::Bool(true))
            {
                metadata.insert("canFork".into(), Value::Bool(true));
            }
        }
        let updated_at = tx.query_row(
            "SELECT MAX(updated_at, ?) FROM provider_bindings WHERE id = ?",
            params![now, source.id],
            |row| row.get::<_, i64>(0),
        )?;
        tx.execute(
            "UPDATE provider_bindings SET resume_state = 'expired', restore_state = 'none',
                 restore_error = NULL, invalidated_at = COALESCE(invalidated_at, ?),
                 metadata_json = CASE WHEN json_valid(metadata_json)
                    THEN json_remove(metadata_json, '$.restoreIssue') ELSE metadata_json END
             WHERE id = ?",
            params![now, source.id],
        )?;
        tx.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                 resume_state, metadata_json, created_at, updated_at, validated_at)
             VALUES (?, ?, 'claude-code', ?, 'available', ?, ?, ?, ?)
             ON CONFLICT(session_id, provider, provider_session_id) DO UPDATE SET
                 resume_state = 'available', restore_state = 'none', restore_error = NULL,
                 metadata_json = excluded.metadata_json, invalidated_at = NULL,
                 validated_at = COALESCE(provider_bindings.validated_at, excluded.validated_at),
                 updated_at = excluded.updated_at",
            params![
                input.new_binding_id,
                input.session_id,
                target,
                serde_json::to_string(&metadata)?,
                now,
                updated_at,
                now,
            ],
        )?;
        let current = claude_binding(tx, input.session_id)?
            .filter(|current| current.resumable && current.provider_session_id == target)
            .context("Claude continuation did not become the current binding")?;
        let mut public_metadata = Map::new();
        for key in CLAUDE_MODEL_FIELDS.into_iter().chain([
            "permissionMode",
            "loadedFromCatalog",
            "cwd",
            "lastHookEvent",
            "observedUserPrompt",
            "observedNormalStop",
            "canFork",
        ]) {
            if let Some(value) = metadata.get(key) {
                public_metadata.insert(key.into(), value.clone());
            }
        }
        let payload = json!({
            "sessionId": input.session_id, "runId": observation.map(|obs| obs.run_id),
            "provider": "claude-code", "providerSessionId": target,
            "bindingId": current.id, "metadata": public_metadata,
            "restoreState": "none", "restoreError": null,
            "spawnRevision": metadata.get("spawnRevision"),
        });
        events.push(session_event(
            command,
            "provider-binding.recorded",
            &session,
            now,
            payload.clone(),
        ));
        binding = Some(current);
        Ok(payload)
    })?;
    let binding = match binding {
        Some(binding) => binding,
        None => claude_binding(db, input.session_id)?
            .filter(|binding| binding.resumable && binding.id == commit.result["bindingId"])
            .context("Replayed Claude continuation no longer owns its target binding")?,
    };
    Ok((binding, commit))
}

pub fn record_codex_identity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ProviderIdentity<'_>,
    now: i64,
) -> Result<DomainCommit> {
    ensure!(
        input.event_name == "SessionStart" && input.first_for_run,
        "Codex identity requires SessionStart on its current run"
    );
    record_provider_identity(db, command, input, "codex", None, false, now)
}

pub fn record_codex_fork_readiness(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ProviderIdentity<'_>,
    now: i64,
) -> Result<DomainCommit> {
    ensure!(
        !input.first_for_run
            && input.expected_id.is_some()
            && matches!(input.event_name, "UserPromptSubmit" | "Stop"),
        "Codex Fork readiness requires a normal turn on the confirmed run"
    );
    record_provider_identity(db, command, input, "codex", None, false, now)
}

pub fn project_dsh_status(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run_id: &str,
    status: &str,
    title: Option<&str>,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, session_id)?;
        ensure!(
            session.kind == "dsh" && session.archived_at.is_none(),
            "DSH status requires an active DSH session"
        );
        let run = require_run(tx, run_id)?;
        ensure!(
            run.session_id == session_id && run.status == "running",
            "DSH run is no longer active"
        );
        tx.execute(
            "UPDATE sessions SET work_status = ?, provider_title = COALESCE(?, provider_title),
                 title = CASE WHEN ? IS NOT NULL AND title_source <> 'manual' THEN ? ELSE title END,
                 title_source = CASE WHEN ? IS NOT NULL AND title_source <> 'manual' THEN 'auto' ELSE title_source END,
                 updated_at = ?, version = version + 1 WHERE id = ?",
            params![status, title, title, title, title, now, session_id],
        )?;
        let payload = json!({"sessionId": session_id, "runId": run_id, "workStatus": status});
        events.push(session_event(
            command,
            "session.work-status-changed",
            &session,
            now,
            payload.clone(),
        ));
        Ok(payload)
    })
}

pub fn record_dsh_identity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ProviderIdentity<'_>,
    now: i64,
) -> Result<DomainCommit> {
    ensure!(
        input.event_name == "ready",
        "DSH identity requires a persistent ready observation"
    );
    record_provider_identity(db, command, input, "dsh", None, false, now)
}

pub fn record_antigravity_identity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ProviderIdentity<'_>,
    now: i64,
) -> Result<DomainCommit> {
    record_provider_identity(db, command, input, "antigravity", None, false, now)
}

pub fn record_codex_fork_identity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ProviderIdentity<'_>,
    lease: &crate::hierarchy::canvas::NativeForkLease<'_>,
    now: i64,
) -> Result<DomainCommit> {
    ensure!(
        input.event_name == "SessionStart" && input.first_for_run,
        "Codex Fork requires SessionStart on its current run"
    );
    record_provider_identity(db, command, input, "codex", Some(lease), false, now)
}

fn record_provider_identity(
    db: &mut Connection,
    command: &CommandMetadata,
    input: &ProviderIdentity<'_>,
    provider: &str,
    lease: Option<&crate::hierarchy::canvas::NativeForkLease<'_>>,
    claude_catalog_load: bool,
    now: i64,
) -> Result<DomainCommit> {
    let provider_session_id = if let Some(expected) = input.expected_id {
        ensure!(
            expected == input.provider_session_id,
            "Provider session identity mismatch"
        );
        ensure!(
            !matches!(input.event_name, "unknown" | "SessionEnd"),
            "Provider restore requires a lifecycle event that confirms the conversation"
        );
        input.provider_session_id
    } else {
        trim(input.provider_session_id)
    };
    ensure!(
        !provider_session_id.is_empty(),
        "Provider session identity must not be empty"
    );
    execute(db, command, now, |tx, events| {
        let session = require_session(tx, input.session_id)?;
        let run = tx
            .query_row(
                "SELECT id, runtime_generation, status, profile FROM session_runs
             WHERE session_id = ? ORDER BY ordinal DESC LIMIT 1",
                [input.session_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?;
        ensure!(
            session.archived_at.is_none()
                && session.kind == provider
                && run
                    .as_ref()
                    .is_some_and(|(id, generation, status, profile)| {
                        id == input.run_id
                            && generation == input.generation
                            && status == "running"
                            && profile == provider
                    }),
            "Provider hook no longer owns its SessionRun"
        );
        let fork: Option<(String, String)> =
            if matches!(provider, "claude-code" | "codex" | "antigravity") {
                tx.query_row(
                    "SELECT state, source_provider_session_id FROM session_fork_intents
             WHERE session_id = ? AND operation_id = ? || session_id AND source_provider = ?
               AND state <> 'succeeded'",
                    params![input.session_id, NATIVE_FORK_PREFIX, provider],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?
            } else {
                None
            };
        if provider == "codex" && fork.is_some() {
            let lease = lease.context("Codex Fork identity requires the current lease")?;
            ensure!(
                lease.owner == input.generation
                    && tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM session_fork_intents WHERE session_id = ?
                   AND operation_id = ? AND lease_owner = ? AND lease_token = ? AND lease_fence = ?
                   AND state = 'starting' AND stage = 'starting-window')",
                        params![
                            input.session_id,
                            lease.operation_id,
                            lease.owner,
                            lease.token,
                            lease.fence
                        ],
                        |row| row.get::<_, bool>(0),
                    )?,
                "Codex Fork lease is stale"
            );
        } else {
            ensure!(
                lease.is_none(),
                "Codex Fork intent no longer owns the child"
            );
        }
        if let Some((state, source_id)) = &fork {
            ensure!(
                state == "starting"
                    && input.first_for_run
                    && input.expected_id.is_none()
                    && !matches!(input.event_name, "unknown" | "SessionEnd"),
                "Fork requires a lifecycle identity from its active launch"
            );
            ensure!(
                provider_session_id != trim(source_id),
                "Fork returned the source conversation"
            );
        }
        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT id, metadata_json FROM provider_bindings
             WHERE session_id = ? AND provider = ? AND provider_session_id = ?",
                params![input.session_id, provider, provider_session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if matches!(provider, "codex" | "dsh" | "antigravity") && input.expected_id.is_none() {
            let expired: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM provider_bindings
                   WHERE session_id = ? AND provider = ? AND resume_state = 'expired'
                     AND CASE WHEN provider = 'codex' THEN lower(trim(provider_session_id))
                              ELSE provider_session_id END = ?)",
                params![input.session_id, provider, provider_session_id],
                |row| row.get(0),
            )?;
            ensure!(
                !expired,
                if provider == "codex" {
                    "Fresh Codex run returned an expired conversation identity"
                } else if provider == "antigravity" {
                    "Fresh Antigravity run returned an expired conversation identity"
                } else {
                    "Fresh DSH run returned an expired conversation identity"
                }
            );
        }
        if input.expected_id.is_some() {
            ensure!(
                (if provider == "claude-code" {
                    claude_binding(tx, input.session_id)?
                } else {
                    runtime_provider_binding(tx, input.session_id, provider)?
                })
                .is_some_and(|binding| binding.resumable
                    && binding.provider_session_id == provider_session_id),
                "Provider hook no longer owns its restore binding"
            );
        }
        let binding_id = existing.as_ref().map_or(input.binding_id, |(id, _)| id);
        let mut metadata: serde_json::Map<String, Value> = existing
            .as_ref()
            .and_then(|(_, metadata)| serde_json::from_str(metadata).ok())
            .unwrap_or_default();
        if provider == "codex"
            && let Some(ticket) = metadata
                .get("codexPermissionPending")
                .filter(|v| !v.is_null())
                .cloned()
        {
            let facts = &input.observed_metadata["restore_baseline"]["facts"];
            let saved = metadata
                .get("restore_baseline")
                .context("Missing Codex baseline")?["facts"]
                .clone();
            let previous = &saved;
            let target = ticket["target"]
                .as_str()
                .context("Missing Codex permission target")?;
            if let Some(requested) = CodexProfile::from_id(target) {
                let original =
                    CodexProfile::verified(previous).context("Invalid previous sandbox")?;
                let actual = CodexProfile::verified(facts).context("Invalid observed sandbox")?;
                ensure!(
                    original != requested
                        && (actual == original || actual == requested)
                        && previous["permission"]["Codex"]["plan"]
                            == facts["permission"]["Codex"]["plan"],
                    "Unexpected Codex sandbox"
                );
                metadata.insert("codexSandboxVerified".into(), json!(true));
                metadata.remove("codexApprovalVerified");
            } else if matches!(target, "PlanOn" | "PlanOff") {
                let mut expected = previous.clone();
                let prior = previous["permission"]["Codex"]["plan"]
                    .as_bool()
                    .context("Missing plan mode")?;
                ensure!(prior == (target == "PlanOff"), "Invalid plan ticket");
                expected["permission"]["Codex"]["plan"] =
                    facts["permission"]["Codex"]["plan"].clone();
                ensure!(
                    facts["permission"] == expected["permission"]
                        && facts["network"] == previous["network"]
                        && facts["read_scope"] == previous["read_scope"],
                    "Codex access changed during plan recovery"
                );
            } else {
                let (_, _, expected) = codex_approval_pair(previous)?;
                codex_approval_pair(facts)?;
                ensure!(
                    target == expected && facts["read_scope"] == previous["read_scope"],
                    "Codex approval scope changed"
                );
                metadata.insert("codexApprovalVerified".into(), json!(true));
            }
            ensure!(input.launch_metadata.get("codexPermissionPending") == Some(&ticket)
                && ticket["id"].as_str().is_some_and(|id| !id.is_empty()) && ticket["target"] == target
                && input.expected_id == Some(provider_session_id)
                && input.observed_metadata.get("codexPermissionPending") == Some(&Value::Null)
                && facts["id"] == provider_session_id && previous["id"] == provider_session_id,
                "Unverified Codex approval recovery");
        }
        if provider == "dsh"
            && let Some(ticket) = metadata.get("dshPermissionPending").filter(|v| !v.is_null())
        {
            let old = &metadata.get("restore_baseline").context("Missing DSH baseline")?["facts"];
            let now = &input.observed_metadata["restore_baseline"]["facts"];
            let before = &old["permission"]["Dsh"];
            let after = &now["permission"]["Dsh"];
            ensure!(input.launch_metadata.get("dshPermissionPending") == Some(ticket)
                && input.expected_id == Some(provider_session_id)
                && input.observed_metadata.get("dshPermissionPending") == Some(&Value::Null)
                && now["id"] == provider_session_id && old["id"] == provider_session_id
                && now["dsh_created"].is_u64() && old["dsh_created"] == now["dsh_created"]
                && after["workspace_write"].is_boolean() && after["plan"].is_boolean()
                && (after["workspace_write"] == false || before["workspace_write"] == true)
                && (after["plan"] == true || before["plan"] == false),
                "Unverified DSH permission recovery");
        }
        if provider == "antigravity"
            && let Some(ticket) = metadata.get("acpPermissionPending").filter(|v| !v.is_null())
        {
            ensure!(input.launch_metadata.get("acpPermissionPending") == Some(ticket)
                && input.expected_id.is_some()
                && input.observed_metadata.get("acpPermissionPending") == Some(&Value::Null)
                && input.observed_metadata["restore_baseline"]["facts"]["permission"] == json!({"Antigravity":"Plan"}),
                "Unverified ACP permission recovery");
        }
        if provider == "claude-code" && input.observed_metadata.get("restore_baseline").is_some()
            && let Some(ticket) = metadata.get("claudePermissionPending").filter(|v| !v.is_null())
        {
            ensure!(input.launch_metadata.get("claudePermissionPending") == Some(ticket)
                && input.expected_id.is_some()
                && input.observed_metadata.get("claudePermissionPending") == Some(&Value::Null)
                && input.observed_metadata["permissionMode"] == "plan",
                "Unverified Claude permission recovery");
        }
        if input.expected_id.is_some()
            && let Some(rollback) = metadata.remove("catalogRollback")
        {
            let rollback: CatalogRollback = serde_json::from_value(rollback)?;
            expire_other_catalog_bindings(tx, input.session_id, provider, binding_id, now)?;
            if let Some(source) = rollback.source_binding {
                tx.execute(
                    "UPDATE provider_bindings SET invalidated_at = ?, updated_at = ?
                     WHERE id = ? AND resume_state = 'expired' AND invalidated_at IS NULL",
                    params![now, now, source],
                )?;
            }
        }
        let claude_exact = provider == "claude-code"
            && (input.launch_metadata["modelSelection"] == "exact"
                || metadata.get("modelSelection") == Some(&json!("exact")));
        let claude_launch_role =
            provider == "claude-code" && input.launch_metadata["assignedRole"].is_string();
        let claude_bound_role =
            provider == "claude-code" && metadata.get("assignedRole").is_some_and(Value::is_string);
        // The first hook can still echo the old transcript model. Commit
        // the route that actually launched before it can be resumed again.
        let catalog_model_changed = claude_catalog_load
            && input.first_for_run
            && input.expected_id.is_some()
            && input.launch_metadata["model"]
                .as_str()
                .is_some_and(|model| {
                    !model.is_empty() && metadata.get("model") != Some(&json!(model))
                });
        if catalog_model_changed
            || (claude_launch_role && input.first_for_run)
            || (claude_exact
                && input.first_for_run
                && (input.launch_metadata["modelSelection"] == "exact"
                    || metadata.get("providerConfigId")
                        != input.launch_metadata.get("providerConfigId")))
        {
            for key in CLAUDE_MODEL_FIELDS {
                if key == "model"
                    && claude_launch_role
                    && input.launch_metadata[key].as_str().is_none_or(str::is_empty)
                {
                    continue;
                }
                if let Some(value) = input.launch_metadata.get(key) {
                    metadata.insert(key.into(), value.clone());
                } else {
                    metadata.remove(key);
                }
            }
        }
        let keep_launch_model_fields =
            claude_exact || claude_launch_role || claude_bound_role || catalog_model_changed;
        for (key, value) in input.launch_metadata.as_object().into_iter().flatten() {
            if provider == "antigravity" && key == "expectedModel" {
                continue;
            }
            if keep_launch_model_fields && CLAUDE_MODEL_FIELDS.contains(&key.as_str()) {
                continue;
            }
            if key == "providerConfigId" || (provider == "codex" && key == "permissionMode") {
                metadata.insert(key.clone(), value.clone());
            } else {
                metadata.entry(key.clone()).or_insert_with(|| value.clone());
            }
        }
        metadata.extend(
            input
                .observed_metadata
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(key, _)| {
                    !(keep_launch_model_fields && CLAUDE_MODEL_FIELDS.contains(&key.as_str()))
                })
                .map(|(key, value)| (key.clone(), value.clone())),
        );
        metadata.remove("invalidationReason");
        metadata.remove("restoreFailure");
        metadata.remove("restoreIssue");
        metadata.remove("provisional");
        metadata.insert("lastHookEvent".into(), json!(input.event_name));
        let title = trim(&session.title);
        if session.title_source.as_deref() == Some("manual") && !title.is_empty() {
            metadata.insert("manualTitle".into(), json!(title));
        } else {
            metadata.remove("manualTitle");
        }
        if matches!(provider, "claude-code" | "codex") {
            for (key, observed) in [
                ("observedUserPrompt", input.event_name == "UserPromptSubmit"),
                ("observedNormalStop", input.event_name == "Stop"),
            ] {
                metadata.insert(
                    key.into(),
                    Value::Bool(
                        observed || metadata.get(key).and_then(Value::as_bool) == Some(true),
                    ),
                );
            }
            let can_fork =
                metadata["observedUserPrompt"] == true && metadata["observedNormalStop"] == true;
            metadata.insert("canFork".into(), json!(can_fork));
        }
        tx.execute(
            "INSERT INTO provider_bindings (
                 id, session_id, provider, provider_session_id, resume_state,
                 metadata_json, created_at, updated_at, validated_at
             ) VALUES (?, ?, ?, ?, 'available', ?, ?, ?, ?)
             ON CONFLICT(session_id, provider, provider_session_id) DO UPDATE SET
                 resume_state = 'available', metadata_json = excluded.metadata_json,
                 updated_at = excluded.updated_at, validated_at = excluded.validated_at,
                 invalidated_at = NULL, restore_state = 'none', restore_error = NULL",
            params![
                binding_id,
                input.session_id,
                provider,
                provider_session_id,
                serde_json::to_string(&metadata)?,
                now,
                now,
                now
            ],
        )?;
        if matches!(provider, "codex" | "dsh" | "antigravity") {
            tx.execute(
                "UPDATE provider_bindings SET resume_state = 'expired', restore_state = 'none',
                     restore_error = NULL, invalidated_at = COALESCE(invalidated_at, ?)
                 WHERE session_id = ? AND provider = ? AND id <> ?",
                params![now, input.session_id, provider, binding_id],
            )?;
        }
        if fork.is_some() {
            tx.execute(
                "UPDATE session_fork_intents SET state = 'succeeded', stage = 'succeeded',
                     completed_steps = total_steps, completed_at = ?, updated_at = ?,
                     lease_owner = NULL, lease_token = NULL, lease_expires_at = NULL
                 WHERE session_id = ?",
                params![now, now, input.session_id],
            )?;
            tx.execute(
                "UPDATE sessions SET work_status = 'idle', updated_at = ?, version = version + 1
                 WHERE id = ? AND work_status = 'starting'",
                params![now, input.session_id],
            )?;
        }
        if matches!(provider, "codex" | "dsh" | "antigravity") && input.first_for_run {
            tx.execute(
                "UPDATE sessions SET work_status = 'idle', updated_at = ?, version = version + 1
                 WHERE id = ?",
                params![now, input.session_id],
            )?;
        }
        // Publish only the fields owned by this observation. Existing binding
        // metadata can contain fields from other versions of the runtime.
        let mut public_metadata = serde_json::Map::new();
        for key in [
            "providerConfigId",
            "providerSource",
            "model",
            "permissionMode",
            "loadedFromCatalog",
            "cwd",
            "lastHookEvent",
            "observedUserPrompt",
            "observedNormalStop",
            "canFork",
        ] {
            if let Some(value) = metadata.get(key) {
                public_metadata.insert(key.into(), value.clone());
            }
        }
        let payload = json!({
            "sessionId": input.session_id, "runId": input.run_id,
            "provider": provider, "providerSessionId": provider_session_id,
            "bindingId": binding_id, "metadata": public_metadata,
            "restoreState": "none", "restoreError": null,
            "spawnRevision": metadata.get("spawnRevision")
                .or_else(|| input.launch_metadata.get("spawnRevision")),
        });
        events.push(session_event(
            command,
            "provider-binding.recorded",
            &session,
            now,
            payload.clone(),
        ));
        if input.expected_id.is_some() && input.first_for_run {
            let mut event = session_event(
                command,
                "session.restore-state-changed",
                &session,
                now,
                payload.clone(),
            );
            event.event_id.push_str(":restore");
            events.push(event);
        }
        let cwd = input.observed_metadata["cwd"]
            .as_str()
            .unwrap_or(&session.cwd);
        if cwd != session.cwd {
            tx.execute(
                "UPDATE sessions SET cwd = ?, updated_at = ?, version = version + 1
                 WHERE id = ?",
                params![cwd, now, input.session_id],
            )?;
        }
        if cwd != session.cwd || input.first_for_run {
            let work_status: String = tx.query_row(
                "SELECT work_status FROM sessions WHERE id = ?",
                [input.session_id],
                |row| row.get(0),
            )?;
            let mut event = session_event(
                command,
                "session.mode-changed",
                &session,
                now,
                json!({"runId": input.run_id, "provider": provider, "workStatus": work_status}),
            );
            event.event_id.push_str(":mode");
            events.push(event);
        }
        Ok(payload)
    })
}

/// Publish after the owner has accepted the hook's conversation identity.
pub fn publish_claude_notification(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run_id: &str,
    generation: &str,
    event: Value,
    now: i64,
) -> Result<DomainCommit> {
    publish_provider_notification(
        db,
        command,
        session_id,
        run_id,
        generation,
        "claude-code",
        event,
        now,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn publish_provider_notification(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run_id: &str,
    generation: &str,
    provider: &str,
    event: Value,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let owner: Option<(String, String)> = tx
            .query_row(
                "SELECT tasks.workspace_id, sessions.task_id
                 FROM sessions JOIN tasks ON tasks.id = sessions.task_id
                 JOIN session_runs ON session_runs.id = (
                     SELECT id FROM session_runs WHERE session_id = sessions.id
                     ORDER BY ordinal DESC LIMIT 1
                 )
                 WHERE sessions.id = ? AND sessions.archived_at IS NULL
                   AND sessions.kind = ? AND session_runs.id = ?
                   AND session_runs.runtime_generation = ?
                   AND session_runs.status = 'running' AND session_runs.profile = ?",
                params![session_id, provider, run_id, generation, provider],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((workspace_id, task_id)) = owner else {
            return Ok(json!({"published": false}));
        };
        ensure!(event.is_object(), "Expected a notification object");
        let notification = DomainEventInput {
            event_id: command.command_id.clone(),
            event_type: "agent.notification".into(),
            aggregate_type: "session".into(),
            aggregate_id: session_id.into(),
            workspace_id: Some(workspace_id),
            task_id: Some(task_id),
            session_id: Some(session_id.into()),
            payload: json!({
                "targetSessionId": session_id,
                "runId": run_id,
                "provider": provider,
                "event": event,
            }),
            schema_version: Some(1),
            required_terminal_sequence: None,
            occurred_at: now,
        };
        let projection = notification_projection(&notification);
        events.push(notification);
        Ok(json!({"published": true, "agentNotification": projection}))
    })
}

fn notification_projection(notification: &DomainEventInput) -> Value {
    let mut event = notification.payload["event"].clone();
    event["eventId"] = json!(notification.event_id);
    event["workspaceId"] = json!(notification.workspace_id);
    event["taskId"] = json!(notification.task_id);
    event["sessionId"] = json!(notification.session_id);
    event["occurredAt"] = json!(notification.occurred_at);
    event
}

pub fn interrupt_run(
    db: &mut Connection,
    command: &CommandMetadata,
    run_id: &str,
    now: i64,
    committed_at: i64,
) -> Result<DomainCommit> {
    execute(db, command, committed_at, |tx, events| {
        let (run, event) = interrupt_run_in_transaction(tx, command, run_id, now)?;
        events.push(event);
        Ok(run)
    })
}

/// Record a deliberately retired PTY as interrupted without surfacing its exit as an error.
pub fn interrupt_run_for_environment(
    db: &mut Connection,
    command: &CommandMetadata,
    run_id: &str,
    now: i64,
) -> Result<DomainCommit> {
    execute(db, command, now, |tx, events| {
        let (run, mut event) = interrupt_run_in_transaction(tx, command, run_id, now)?;
        event.payload["exitReason"] = json!("environment-transition");
        events.push(event);
        Ok(run)
    })
}

pub(crate) fn interrupt_run_in_transaction(
    tx: &Connection,
    command: &CommandMetadata,
    run_id: &str,
    now: i64,
) -> Result<(Value, DomainEventInput)> {
    let before = require_run(tx, run_id)?;
    let session = require_session(tx, &before.session_id)?;
    ensure!(
        matches!(before.status.as_str(), "starting" | "running"),
        "only an active SessionRun can be interrupted"
    );
    tx.execute(
        "UPDATE session_runs SET status = 'interrupted', ended_at = ? WHERE id = ?",
        params![now, run_id],
    )?;
    tx.execute(
        "UPDATE sessions SET
               status = CASE WHEN archived_at IS NULL THEN 'interrupted' ELSE status END,
               work_status = CASE WHEN archived_at IS NULL THEN 'interrupted' ELSE work_status END,
               updated_at = ?, last_activity_at = ?, version = version + 1
             WHERE id = ?",
        params![now, now, before.session_id],
    )?;
    let run = serde_json::to_value(require_run(tx, run_id)?)?;
    let event = session_event(
        command,
        "session.run-interrupted",
        &session,
        now,
        json!({"run": run}),
    );
    Ok((run, event))
}

pub fn rename_session(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    title: &str,
    now: i64,
    committed_at: i64,
) -> Result<DomainCommit> {
    let title = trim(title);
    ensure!(!title.is_empty(), "Session title must not be empty");
    execute(db, command, committed_at, |tx, events| {
        let before = require_session(tx, session_id)?;
        ensure!(
            before.archived_at.is_none(),
            "archived Session cannot be renamed"
        );
        tx.execute(
            "UPDATE sessions SET title = ?, title_source = 'manual', updated_at = ?,
               version = version + 1 WHERE id = ?",
            params![title, now, session_id],
        )?;
        write_manual_binding_title(tx, &before, Some(title), now)?;
        let session = serde_json::to_value(require_session(tx, session_id)?)?;
        events.push(session_event(
            command,
            "session.updated",
            &before,
            now,
            json!({"session": session}),
        ));
        Ok(session)
    })
}

fn write_manual_binding_title(
    db: &Connection,
    session: &Session,
    title: Option<&str>,
    now: i64,
) -> Result<()> {
    if let Some(binding) = current_catalog_binding(db, session)?
        .filter(|binding| !trim(&binding.provider_session_id).is_empty())
    {
        db.execute(
            "UPDATE provider_bindings SET metadata_json = ?, updated_at = ? WHERE id = ?",
            params![
                manual_binding_metadata(binding.metadata, title)?,
                now,
                binding.id
            ],
        )?;
    }
    Ok(())
}

fn current_catalog_binding(db: &Connection, session: &Session) -> Result<Option<ProviderBinding>> {
    match session.kind.as_str() {
        "claude-code" => claude_binding(db, &session.id),
        "codex" | "dsh" | "antigravity" => runtime_provider_binding(db, &session.id, &session.kind),
        _ => Ok(None),
    }
}

fn manual_binding_metadata(metadata: Value, title: Option<&str>) -> Result<String> {
    let mut metadata = match metadata {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    metadata.insert("manualTitle".into(), json!(title));
    Ok(serde_json::to_string(&metadata)?)
}

pub fn observe_codex_title(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run_id: &str,
    generation: &str,
    provider_session_id: &str,
    title: &str,
    now: i64,
) -> Result<Option<DomainCommit>> {
    observe_provider_title(
        db,
        command,
        session_id,
        run_id,
        generation,
        "codex",
        provider_session_id,
        title,
        now,
    )
}

pub fn observe_provider_title(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    run_id: &str,
    generation: &str,
    provider: &str,
    provider_session_id: &str,
    title: &str,
    now: i64,
) -> Result<Option<DomainCommit>> {
    let title = trim(title);
    let before = require_session(db, session_id)?;
    let manual = before.title_source.as_deref() == Some("manual");
    // The serialized owner is the sole writer. Skip unchanged observations
    // before opening the command transaction, including its replay receipt.
    if title.is_empty()
        || (before.provider_title.as_deref() == Some(title)
            && (manual
                || (before.title_source.as_deref() == Some("auto") && before.title == title)))
    {
        return Ok(None);
    }
    // Title observation is optional. A provider can deliver it after the
    // handoff has replaced its run, even though the switch itself succeeded.
    let owns_run: bool = db.query_row(
        "SELECT EXISTS (
               SELECT 1 FROM session_runs
               WHERE session_id = ?1 AND id = ?2 AND runtime_generation = ?3
                 AND profile = ?4 AND status = 'running'
                 AND ordinal = (SELECT max(ordinal) FROM session_runs WHERE session_id = ?1)
             )",
        params![session_id, run_id, generation, provider],
        |row| row.get(0),
    )?;
    if before.archived_at.is_some()
        || !owns_run
        || !runtime_provider_binding(db, session_id, provider)?.is_some_and(|binding| {
            binding.resumable && binding.provider_session_id == provider_session_id
        })
    {
        return Ok(None);
    }
    execute(db, command, now, |tx, events| {
        write_provider_title(tx, command, events, &before, title, manual, now)
    })
    .map(Some)
}

pub(crate) fn default_session_title(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "shell" => "Shell",
        "claude-code" => "Claude",
        "codex" => "Codex",
        "dsh" => "DSH",
        "antigravity" => "Antigravity",
        _ => return None,
    })
}

// Kept under its original name for the existing runtime command.
pub fn restore_codex_title(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    now: i64,
) -> Result<Option<DomainCommit>> {
    ensure!(
        !db.is_readonly("main")?
            && !db.pragma_query_value(None, "query_only", |row| row.get::<_, bool>(0))?,
        "The database is in read-only recovery mode"
    );
    let before = require_session(db, session_id)?;
    if before.title_source.as_deref() != Some("manual") {
        return Ok(None);
    }
    ensure!(
        before.archived_at.is_none(),
        "archived Session cannot be renamed"
    );
    if let Some(title) = before
        .provider_title
        .as_deref()
        .map(trim)
        .filter(|title| !title.is_empty())
    {
        return execute(db, command, now, |tx, events| {
            write_manual_binding_title(tx, &before, None, now)?;
            write_provider_title(tx, command, events, &before, title, false, now)
        })
        .map(Some);
    }

    let title = default_session_title(&before.kind)
        .context("This session does not have a default title")?;
    execute(db, command, now, |tx, events| {
        tx.execute(
            "UPDATE sessions SET title = ?, title_source = 'default', updated_at = ?,
                 version = version + 1 WHERE id = ?",
            params![title, now, session_id],
        )?;
        write_manual_binding_title(tx, &before, None, now)?;
        let session = serde_json::to_value(require_session(tx, session_id)?)?;
        events.push(session_event(
            command,
            "session.updated",
            &before,
            now,
            json!({"session": session}),
        ));
        Ok(session)
    })
    .map(Some)
}

fn write_provider_title(
    tx: &Connection,
    command: &CommandMetadata,
    events: &mut Vec<DomainEventInput>,
    before: &Session,
    provider_title: &str,
    manual: bool,
    now: i64,
) -> Result<Value> {
    let (title, source) = if manual {
        (before.title.as_str(), "manual")
    } else {
        (provider_title, "auto")
    };
    tx.execute(
        "UPDATE sessions SET title = ?, title_source = ?, provider_title = ?,
             updated_at = ?, version = version + 1 WHERE id = ?",
        params![title, source, provider_title, now, before.id],
    )?;
    let session = serde_json::to_value(require_session(tx, &before.id)?)?;
    events.push(session_event(
        command,
        "session.updated",
        before,
        now,
        json!({"session": session}),
    ));
    Ok(session)
}

pub fn update_cwd(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    cwd: &str,
    now: i64,
    committed_at: i64,
) -> Result<DomainCommit> {
    update_cwd_with_activity(db, command, session_id, cwd, now, committed_at, Some(now))
}

pub fn update_cwd_with_activity(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    cwd: &str,
    now: i64,
    committed_at: i64,
    activity_at: Option<i64>,
) -> Result<DomainCommit> {
    let cwd = trim(cwd);
    ensure!(!cwd.is_empty(), "Session cwd must not be empty");
    execute(db, command, committed_at, |tx, events| {
        let before = require_session(tx, session_id)?;
        ensure!(
            before.archived_at.is_none(),
            "archived Session cwd cannot be modified"
        );
        tx.execute(
            "UPDATE sessions SET cwd = ?, updated_at = ?, last_activity_at = COALESCE(?, last_activity_at),
               version = version + 1 WHERE id = ?",
            params![cwd, now, activity_at, session_id],
        )?;
        let session = serde_json::to_value(require_session(tx, session_id)?)?;
        events.push(session_event(
            command,
            "session.cwd-updated",
            &before,
            now,
            json!({"cwd": cwd}),
        ));
        Ok(session)
    })
}

pub fn archive_session(
    db: &mut Connection,
    command: &CommandMetadata,
    session_id: &str,
    now: i64,
    committed_at: i64,
) -> Result<DomainCommit> {
    execute(db, command, committed_at, |tx, events| {
        let before = require_session(tx, session_id)?;
        require_no_active_run(tx, session_id)?;
        tx.execute(
            "UPDATE sessions SET status = 'archived', archived_at = ?, updated_at = ?,
               version = version + 1 WHERE id = ?",
            params![now, now, session_id],
        )?;
        let session = serde_json::to_value(require_session(tx, session_id)?)?;
        events.push(session_event(
            command,
            "session.archived",
            &before,
            now,
            json!({"archivedAt": now}),
        ));
        Ok(session)
    })
}

pub(crate) fn require_no_active_run(db: &Connection, session_id: &str) -> Result<()> {
    let active = db
        .prepare(
            "SELECT 1 FROM session_runs WHERE session_id = ? AND status IN ('starting', 'running')",
        )?
        .exists([session_id])?;
    ensure!(
        !active,
        "active SessionRuns must be stopped before archiving a Session"
    );
    Ok(())
}

pub fn get_session(db: &Connection, id: &str) -> Result<Option<Session>> {
    Ok(db
        .query_row(
            "SELECT * FROM sessions WHERE id = ?",
            [id],
            Session::from_row,
        )
        .optional()?)
}

pub fn list_sessions(db: &Connection) -> Result<Vec<Session>> {
    let mut query = db.prepare("SELECT * FROM sessions ORDER BY created_at, id")?;
    Ok(query
        .query_map([], Session::from_row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn get_run(db: &Connection, id: &str) -> Result<Option<SessionRun>> {
    Ok(db
        .query_row(
            "SELECT * FROM session_runs WHERE id = ?",
            [id],
            SessionRun::from_row,
        )
        .optional()?)
}

pub fn list_runs(db: &Connection, session_id: &str) -> Result<Vec<SessionRun>> {
    let mut query =
        db.prepare("SELECT * FROM session_runs WHERE session_id = ? ORDER BY ordinal")?;
    Ok(query
        .query_map([session_id], SessionRun::from_row)?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn list_all_runs(db: &Connection) -> Result<Vec<SessionRun>> {
    let mut query = db.prepare("SELECT * FROM session_runs ORDER BY session_id, ordinal")?;
    Ok(query
        .query_map([], SessionRun::from_row)?
        .collect::<rusqlite::Result<_>>()?)
}

fn require_session(db: &Connection, id: &str) -> Result<Session> {
    get_session(db, id)?.context("Session does not exist")
}

fn require_run(db: &Connection, id: &str) -> Result<SessionRun> {
    get_run(db, id)?.context("SessionRun does not exist")
}

fn session_event(
    command: &CommandMetadata,
    event_type: &str,
    session: &Session,
    occurred_at: i64,
    payload: Value,
) -> DomainEventInput {
    DomainEventInput {
        event_id: command.command_id.clone(),
        event_type: event_type.to_owned(),
        aggregate_type: "session".into(),
        aggregate_id: session.id.clone(),
        workspace_id: None,
        task_id: Some(session.task_id.clone()),
        session_id: Some(session.id.clone()),
        payload,
        schema_version: None,
        required_terminal_sequence: None,
        occurred_at,
    }
}

fn trim(text: &str) -> &str {
    // ECMAScript String.trim includes U+FEFF and does not remove U+0085.
    text.trim_matches(|character| {
        matches!(character,
            '\u{0009}'..='\u{000D}' | ' ' | '\u{00A0}' | '\u{1680}'
            | '\u{2000}'..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}'
            | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        hierarchy::{
            BootstrapWindowInput, HierarchyIds, bootstrap_window,
            canvas::{CanvasIds, CanvasMessages, CreateShellSiblingInput, create_shell_sibling},
        },
        storage::{configure_connection, migrate},
    };

    fn command(id: &str) -> CommandMetadata {
        CommandMetadata {
            command_id: id.into(),
            command_type: "test.session-run".into(),
            request_hash: id.into(),
            causation_id: None,
            correlation_id: None,
        }
    }

    fn test_abs(path: &str) -> String {
        #[cfg(windows)]
        {
            format!(r"C:{}", path.replace('/', r"\"))
        }
        #[cfg(not(windows))]
        {
            path.to_owned()
        }
    }

    fn shell_session_fixture(mut db: Connection) -> Result<Connection> {
        configure_connection(&db)?;
        migrate(&mut db, 1)?;
        bootstrap_window(
            &mut db,
            &command("bootstrap"),
            &BootstrapWindowInput {
                window_id: "window".into(),
                default_root_directory: test_abs("/workspace"),
                default_name: "Workspace".into(),
                now: 2,
            },
            &HierarchyIds {
                workspace_id: "workspace".into(),
                execution_context_id: "context".into(),
                task_id: "task".into(),
                scene_id: "scene".into(),
                root_node_id: "root".into(),
                session_id: "session".into(),
                mount_id: "mount".into(),
            },
            "Task",
            2,
        )?;
        Ok(db)
    }

    #[test]
    fn codex_permission_ticket_changes_only_the_confirmed_setting() -> Result<()> {
        let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
        promote_shell_to_agent(&mut db, &command("promote"), "session", LaunchProfile::Codex, 3)?;
        start_run(&mut db, &command("start"), &StartRunInput {
            id: "run".into(), session_id: "session".into(), runtime_generation: "generation".into(),
            pid: None, cols: 80, rows: 24, now: 4,
        }, 4)?;
        let cwd = get_session(&db, "session")?.unwrap().cwd;
        let meta = json!({"cwd":cwd,"permissionMode":"readOnly","restore_baseline":{"cwd":cwd,"version":1,
            "facts":{"id":"thread","provider":"Codex","network":false,"confirmed":true,"source":"Reply","read_scope":"a".repeat(64),"permission":{"Codex":{
                "sandbox":"ReadOnly","reviewer":"User","approval":"OnRequest","plan":false}}}}});
        db.execute("INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
            resume_state, metadata_json, created_at, updated_at, validated_at)
            VALUES ('binding','session','codex','thread','available',?,10,10,10)", [meta.to_string()])?;
        let update = |ticket, generation, target, value| write_conversation_permission(&db, ConversationPermissionWrite {
            provider:"codex", card:"session", native:"thread", binding:"binding", run:"run", generation,
            cwd:Path::new(&cwd), ticket, codex_target: Some(target),
        }, value);
        let write = |ticket, generation, value| update(ticket, generation, "untrusted", value);
        write("rejected", "generation", None)?;
        write("rejected", "generation", Some("on-request"))?;
        let unchanged = codex_binding(&db, "session")?.unwrap().metadata;
        assert!(unchanged["codexPermissionPending"].is_null());
        assert_eq!(unchanged["restore_baseline"], meta["restore_baseline"]);
        write("ticket", "generation", None)?;
        let pending = codex_binding(&db, "session")?.unwrap().metadata;
        assert_eq!(pending["restore_baseline"], meta["restore_baseline"]);
        assert!(!pending["codexPermissionPending"].is_null());
        assert!(write("ticket", "generation", Some("never")).is_err());
        assert!(write("other", "generation", Some("untrusted")).is_err());
        assert!(write("ticket", "stale", Some("untrusted")).is_err());
        write("ticket", "generation", Some("untrusted"))?;
        let saved = codex_binding(&db, "session")?.unwrap().metadata;
        assert_eq!(saved["permissionMode"], "readOnly");
        assert_eq!(saved["restore_baseline"]["facts"]["permission"]["Codex"]["approval"], "Untrusted");
        assert!(saved["codexPermissionPending"].is_null());
        assert!(write("stale", "generation", None).is_err());
        update("plan", "generation", "plan-on", None)?;
        assert!(update("plan", "generation", "on-request", Some("on-request")).is_err());
        update("plan", "generation", "plan-on", Some("plan-on"))?;
        let mut expected = saved;
        expected["restore_baseline"]["facts"]["permission"]["Codex"]["plan"] = json!(true);
        assert_eq!(codex_binding(&db, "session")?.unwrap().metadata, expected);
        Ok(())
    }

    fn claude_session_db() -> Result<Connection> {
        let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
        promote_shell_to_claude(&mut db, &command("promote"), "session", 3)?;
        Ok(db)
    }

    const CONTINUATION: ClaudeContinuation<'static> = ClaudeContinuation {
        session_id: "session",
        source_provider_session_id: "old",
        target_provider_session_id: "new",
        new_binding_id: "a-target",
    };

    fn claude_continuation_db() -> Result<Connection> {
        let mut db = claude_session_db()?;
        start_run(
            &mut db,
            &command("start"),
            &StartRunInput {
                id: "run".into(),
                session_id: "session".into(),
                runtime_generation: "generation".into(),
                pid: None,
                cols: 80,
                rows: 24,
                now: 4,
            },
            4,
        )?;
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                 resume_state, metadata_json, created_at, updated_at, validated_at)
             VALUES ('z-source', 'session', 'claude-code', 'old', 'available', ?, 10, 10, 10)",
            [json!({
                "canFork": true, "observedUserPrompt": true, "observedNormalStop": true,
                "providerConfigId": "selected-provider", "model": "selected-model",
                "modelSelection": "exact", "assignedRole": "sonnet", "effort": "high",
                "spawnRevision": 42, "loadedFromCatalog": true, "lastHookEvent": "SessionStart",
                "permissionMode": "default", "invalidationReason": "stale",
                "restoreFailure": "stale", "provisional": true,
            })
            .to_string()],
        )?;
        Ok(db)
    }

    #[test]
    fn late_provider_title_after_handoff_is_ignored() -> Result<()> {
        let mut db = claude_continuation_db()?;
        start_claude_run(&mut db, "replacement", "generation", 12)?;
        let stale = observe_provider_title(
            &mut db,
            &command("old-title"),
            "session",
            "run",
            "generation",
            "claude-code",
            "old",
            "Retired title",
            13,
        );
        println!("retired run title: {stale:?}");
        assert!(stale?.is_none());
        assert!(require_session(&db, "session")?.provider_title.is_none());
        assert!(
            observe_provider_title(
                &mut db,
                &command("current-title"),
                "session",
                "replacement",
                "generation",
                "claude-code",
                "old",
                "Current title",
                14,
            )?
            .is_some()
        );
        assert_eq!(
            require_session(&db, "session")?.provider_title.as_deref(),
            Some("Current title")
        );
        Ok(())
    }

    #[test]
    fn quota_recovery_projects_only_the_current_failed_claude_binding() -> Result<()> {
        let mut db = claude_continuation_db()?;
        let node = |db: &Connection| -> Result<Value> {
            Ok(crate::session_graph::project_scene_graph(db, "scene", None)?["nodes"][0].clone())
        };
        assert!(node(&db)?.get("providerRestoreIssue").is_none());
        let issue = json!({"kind":"quota","account":"ChatGPT","role":"haiku","retryAt":1796905421002_i64,
            "providerId":"chatgpt","model":"test-model","message":"fixture"});
        let failed = ClaudeRestore::FailToStart {
            binding_id: "z-source",
            error: "fixture",
        };
        change_claude_restore_with_issue(
            &mut db,
            &command("quota"),
            "session",
            failed,
            Some(&issue),
            20,
        )?;
        assert_eq!(
            claude_binding(&db, "session")?.unwrap().metadata["restoreIssue"],
            issue
        );
        assert_eq!(node(&db)?["providerRestoreIssue"], issue);
        change_claude_restore(
            &mut db,
            &command("retry"),
            "session",
            ClaudeRestore::Retry,
            21,
        )?;
        assert!(
            claude_binding(&db, "session")?
                .unwrap()
                .metadata
                .get("restoreIssue")
                .is_none()
        );
        change_claude_restore(&mut db, &command("missing-cli"), "session", failed, 22)?;
        assert!(node(&db)?.get("providerRestoreIssue").is_none());
        Ok(())
    }

    #[test]
    fn claude_continuation_inherits_metadata_and_wins_both_current_binding_orders() -> Result<()> {
        let observed =
            json!({"permissionMode": "plan", "model": "startup-model", "cwd": "/observed"});
        for live in [true, false] {
            let mut db = claude_continuation_db()?;
            // Reuse a history row whose stable ID and creation time sort before the source.
            db.execute_batch(
                "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                     resume_state, created_at, updated_at, validated_at, invalidated_at)
                 VALUES ('a-existing', 'session', 'claude-code', 'new', 'expired', 5, 5, 5, 6)",
            )?;
            let commit = if live {
                record_claude_continuation(
                    &mut db,
                    &command("continuation"),
                    &CONTINUATION,
                    &ClaudeContinuationObservation {
                        run_id: "run",
                        generation: "generation",
                        event_name: "Stop",
                        metadata: observed.as_object().unwrap(),
                    },
                    10,
                )?
            } else {
                let (binding, commit) = advance_claude_continuation_binding(
                    &mut db,
                    &command("continuation"),
                    &CONTINUATION,
                    "z-source",
                    10,
                )?;
                assert_eq!(binding.id, "a-existing");
                commit
            };
            let current = claude_binding(&db, "session")?.unwrap();
            assert_eq!(current.id, "a-existing");
            assert_eq!(current.provider_session_id, "new");
            assert!(current.resumable);
            let metadata = current.metadata;
            for (key, value) in [
                ("canFork", json!(true)),
                ("observedUserPrompt", json!(true)),
                ("observedNormalStop", json!(true)),
                ("modelSelection", json!("exact")),
                ("providerConfigId", json!("selected-provider")),
                ("model", json!("selected-model")),
                ("assignedRole", json!("sonnet")),
                ("effort", json!("high")),
                ("spawnRevision", json!(42)),
                ("loadedFromCatalog", json!(true)),
            ] {
                assert_eq!(metadata[key], value, "{key}");
            }
            assert_eq!(
                metadata["lastHookEvent"],
                if live { "Stop" } else { "SessionStart" }
            );
            assert_eq!(
                metadata["permissionMode"],
                if live { "plan" } else { "default" }
            );
            assert_eq!(
                metadata["cwd"],
                if live {
                    json!("/observed")
                } else {
                    Value::Null
                }
            );
            for key in ["invalidationReason", "restoreFailure", "provisional"] {
                assert!(metadata.get(key).is_none(), "{key}");
            }
            let fork_binding: String = db.query_row(
                &format!(
                    "SELECT ({}) FROM sessions WHERE id = 'session'",
                    fork_source::CURRENT_BINDING
                ),
                [],
                |row| row.get(0),
            )?;
            assert_eq!(fork_binding, current.id);
            let historical: (String, String, String, Option<String>, i64, i64) = db.query_row(
                "SELECT id, resume_state, restore_state, restore_error, invalidated_at, updated_at
                 FROM provider_bindings WHERE session_id = 'session'
                 AND provider = 'claude-code' AND provider_session_id = 'old'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )?;
            assert_eq!(
                historical,
                (
                    "z-source".into(),
                    "expired".into(),
                    "none".into(),
                    None,
                    10,
                    10
                )
            );
            let current_times: (i64, i64, Option<i64>) = db.query_row(
                "SELECT updated_at, validated_at, invalidated_at FROM provider_bindings WHERE id = ?",
                [&current.id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(current_times, (10, 5, None));
            assert_eq!(commit.first_event_sequence, commit.last_event_sequence);
            let event: String = db.query_row(
                "SELECT event_type FROM domain_events WHERE command_id = 'continuation'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(event, "provider-binding.recorded");
        }
        Ok(())
    }

    #[test]
    fn claude_continuation_preserves_ownership_and_rollback_guards() -> Result<()> {
        for (setup, reason) in [
            (
                "INSERT INTO sessions (id, task_id, execution_context_id, kind, status, title, cwd,
                     created_at, updated_at, last_activity_at)
                 SELECT 'other', task_id, execution_context_id, kind, 'created', 'Other', cwd,
                     created_at, updated_at, last_activity_at FROM sessions WHERE id = 'session';
                 INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                     resume_state, created_at, updated_at)
                 VALUES ('other-target', 'other', 'claude-code', 'new', 'available', 1, 1);",
                "another active card",
            ),
            (
                "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                     resume_state, created_at, updated_at, user_exited_at)
                 VALUES ('a-existing', 'session', 'claude-code', 'new', 'expired', 1, 1, 2);",
                "cannot be reactivated",
            ),
            (
                "UPDATE provider_bindings SET metadata_json = '{\"catalogRollback\":null}'
                 WHERE id = 'z-source';",
                "source binding",
            ),
            (
                "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                     resume_state, metadata_json, created_at, updated_at)
                 VALUES ('a-existing', 'session', 'claude-code', 'new', 'expired',
                         '{\"catalogRollback\":{}}', 1, 1);",
                "source binding",
            ),
        ] {
            let mut db = claude_continuation_db()?;
            db.execute_batch(setup)?;
            let observation = ClaudeContinuationObservation {
                run_id: "run",
                generation: "generation",
                event_name: "Stop",
                metadata: &Map::new(),
            };
            let live = record_claude_continuation(
                &mut db,
                &command("live"),
                &CONTINUATION,
                &observation,
                20,
            );
            let cold = advance_claude_continuation_binding(
                &mut db,
                &command("cold"),
                &CONTINUATION,
                "z-source",
                20,
            );
            assert!(matches!(live, Err(ref error) if error.to_string().contains(reason)));
            assert!(matches!(cold, Err(ref error) if error.to_string().contains(reason)));
            let source: (String, Option<i64>) = db.query_row(
                "SELECT resume_state, invalidated_at FROM provider_bindings WHERE id = 'z-source'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(source, ("available".into(), None));
            assert_eq!(
                db.query_row(
                    "SELECT COUNT(*) FROM domain_events WHERE command_id IN ('live', 'cold')",
                    [],
                    |row| row.get::<_, i64>(0),
                )?,
                0
            );
        }
        let mut db = claude_continuation_db()?;
        let stale_run = ClaudeContinuationObservation {
            run_id: "run",
            generation: "wrong-generation",
            event_name: "Stop",
            metadata: &Map::new(),
        };
        assert!(
            record_claude_continuation(
                &mut db,
                &command("stale-run"),
                &CONTINUATION,
                &stale_run,
                20
            )
            .is_err()
        );
        assert!(
            advance_claude_continuation_binding(
                &mut db,
                &command("stale-source"),
                &CONTINUATION,
                "wrong-binding",
                20
            )
            .is_err()
        );
        Ok(())
    }

    fn load_titled_conversation(
        db: &mut Connection,
        provider: &str,
        session_id: &str,
        provider_session_id: &str,
        title: &str,
        now: i64,
    ) -> Result<()> {
        let cwd = require_session(db, session_id)?.cwd;
        load_provider_catalog_binding(
            db,
            &command(&format!("load-{now}")),
            &ClaudeCatalogLoad {
                binding_id: &format!("binding-{now}"),
                session_id,
                scene_id: "scene",
                cwd: &cwd,
                provider_session_id,
                title,
                model: None,
                permission_mode: "default",
            },
            provider,
            false,
            now,
        )?;
        Ok(())
    }

    #[test]
    fn resume_uses_the_latest_archived_settings_or_creates_no_card() -> Result<()> {
        use crate::hierarchy::canvas::{
            SessionSiblingProfile, SiblingStart, create_session_sibling,
        };
        let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
        let cwd = require_session(&db, "session")?.cwd;
        let create = |db: &mut Connection, id: &str, resume| {
            let options = if resume {
                Some(SiblingStart::Resume("native"))
            } else {
                None
            };
            create_session_sibling(
                db,
                &command(id),
                &CreateShellSiblingInput {
                    window_id: "window".into(),
                    scene_id: "scene".into(),
                    source_session_id: "session".into(),
                    parent_session_id: None,
                    execution_context_id: None,
                    title: None,
                    navigation: None,
                    now: 7,
                },
                &CanvasIds {
                    scene_id: "scene".into(),
                    root_node_id: format!("{id}-root"),
                    secondary_node_id: format!("{id}-node"),
                    session_id: id.into(),
                    mount_id: format!("{id}-mount"),
                    relation_id: format!("{id}-relation"),
                },
                &CanvasMessages {
                    new_canvas: "Canvas",
                    duplicate_scene_name: "Duplicate",
                    workspace_path_invalid: "Invalid path",
                    detached_session_must_return: "Detached",
                },
                7,
                &SessionSiblingProfile {
                    kind: LaunchProfile::Codex,
                    cwd: Some(&cwd),
                    initial_options: options,
                },
            )
        };
        create(&mut db, "old", false)?;
        let metadata = json!({"restore_baseline":{"version":1,"cwd":cwd,"facts":{"id":"native","model":"saved"}}});
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
             resume_state, metadata_json, created_at, updated_at, validated_at)
             VALUES ('old-binding', 'old', 'codex', 'native', 'available', ?, 3, 4, 4)",
            [metadata.to_string()],
        )?;
        assert!(create(&mut db, "duplicate", true).is_err());
        archive_session(&mut db, &command("archive-old"), "old", 5, 5)?;
        create(&mut db, "resumed", true)?;
        let binding = codex_binding(&db, "resumed")?.unwrap();
        assert_eq!(binding.metadata, metadata);
        assert_eq!(binding.provider_session_id, "native");
        archive_session(&mut db, &command("archive-resumed"), "resumed", 8, 8)?;
        db.execute(
            "UPDATE provider_bindings SET updated_at=9,
            metadata_json=json_set(metadata_json,'$.codexPermissionPending',1)
            WHERE session_id='resumed'",
            [],
        )?;
        assert!(create(&mut db, "unsafe", true).is_err());
        for skipped in ["duplicate", "unsafe"] {
            assert!(get_session(&db, skipped)?.is_none());
        }
        Ok(())
    }

    #[test]
    fn manual_catalog_titles_follow_conversations_across_rebinding_and_archive() -> Result<()> {
        for provider in ["claude-code", "codex", "dsh", "antigravity"] {
            let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
            create_shell_sibling(
                &mut db,
                &command("create-sibling"),
                &CreateShellSiblingInput {
                    window_id: "window".into(),
                    scene_id: "scene".into(),
                    source_session_id: "session".into(),
                    parent_session_id: None,
                    execution_context_id: None,
                    title: None,
                    navigation: None,
                    now: 3,
                },
                &CanvasIds {
                    scene_id: "scene".into(),
                    root_node_id: "sibling-root".into(),
                    secondary_node_id: "sibling-secondary".into(),
                    session_id: "sibling".into(),
                    mount_id: "sibling-mount".into(),
                    relation_id: "sibling-relation".into(),
                },
                &CanvasMessages {
                    new_canvas: "Canvas",
                    duplicate_scene_name: "Duplicate canvas",
                    workspace_path_invalid: "Invalid workspace path",
                    detached_session_must_return: "Return detached session to the canvas",
                },
                3,
            )?;
            let lookup = |db: &Connection, id| provider_session_manual_title(db, provider, id);
            load_titled_conversation(&mut db, provider, "session", "first", "Original", 4)?;
            rename_session(
                &mut db,
                &command("rename-first"),
                "session",
                " 制作皮肤 ",
                5,
                5,
            )?;
            assert_eq!(lookup(&db, "first")?.as_deref(), Some("制作皮肤"));
            // Simulate an upgrade from a database that renamed only the card.
            db.execute(
                "UPDATE provider_bindings
                 SET metadata_json = json_remove(metadata_json, '$.manualTitle')
                 WHERE id = 'binding-4'",
                [],
            )?;

            load_titled_conversation(&mut db, provider, "session", "second", "Another", 6)?;
            let auto = require_session(&db, "session")?;
            assert_eq!(auto.title, "Another");
            assert_eq!(auto.title_source.as_deref(), Some("auto"));
            assert_eq!(auto.provider_title.as_deref(), Some("Another"));
            rename_session(
                &mut db,
                &command("rename-second"),
                "session",
                "登录重构",
                7,
                7,
            )?;
            assert_eq!(
                provider_session_manual_titles(&db, provider)?,
                HashMap::from([
                    ("first".into(), "制作皮肤".into()),
                    ("second".into(), "登录重构".into()),
                ])
            );
            load_titled_conversation(&mut db, provider, "sibling", "first", "Original", 9)?;
            let reloaded = require_session(&db, "sibling")?;
            assert_eq!(reloaded.title, "制作皮肤");
            assert_eq!(reloaded.title_source.as_deref(), Some("manual"));
            assert_eq!(reloaded.provider_title.as_deref(), Some("Original"));

            restore_codex_title(&mut db, &command("clear"), "sibling", 10)?;
            assert_eq!(lookup(&db, "first")?, None);
            archive_session(&mut db, &command("archive-sibling"), "sibling", 11, 11)?;
            assert_eq!(lookup(&db, "first")?, None);
            assert_eq!(lookup(&db, "second")?.as_deref(), Some("登录重构"));
            let metadata: String = db.query_row(
                "SELECT metadata_json FROM provider_bindings WHERE id = 'binding-9'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(
                serde_json::from_str::<Value>(&metadata)?.get("manualTitle"),
                Some(&Value::Null)
            );
            load_titled_conversation(&mut db, provider, "session", "third", "Third", 12)?;
            assert_eq!(lookup(&db, "first")?, None);
            rename_session(
                &mut db,
                &command("rename-third"),
                "session",
                "历史标题",
                13,
                13,
            )?;
            archive_session(&mut db, &command("archive"), "session", 14, 14)?;
            assert_eq!(lookup(&db, "third")?.as_deref(), Some("历史标题"));
        }
        Ok(())
    }

    #[test]
    fn first_provider_identity_keeps_a_manually_named_card_title() -> Result<()> {
        for profile in [
            LaunchProfile::ClaudeCode,
            LaunchProfile::Codex,
            LaunchProfile::Dsh,
            LaunchProfile::Antigravity,
        ] {
            let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
            promote_shell_to_agent(&mut db, &command("promote"), "session", profile, 3)?;
            rename_session(&mut db, &command("rename"), "session", " 制作皮肤 ", 4, 4)?;
            start_claude_run(&mut db, "run", "generation", 5)?;
            record_provider_identity(
                &mut db,
                &command("bind"),
                &ProviderIdentity {
                    binding_id: "binding",
                    session_id: "session",
                    run_id: "run",
                    generation: "generation",
                    provider_session_id: "first",
                    expected_id: None,
                    launch_metadata: &Value::Null,
                    observed_metadata: &Value::Null,
                    event_name: "SessionStart",
                    first_for_run: true,
                },
                profile.kind(),
                None,
                false,
                6,
            )?;
            let binding = runtime_provider_binding(&db, "session", profile.kind())?.unwrap();
            assert_eq!(binding.metadata["manualTitle"], "制作皮肤");
            assert_eq!(require_session(&db, "session")?.provider_title, None);
            restore_codex_title(&mut db, &command("clear-to-default"), "session", 7)?;
            let binding = runtime_provider_binding(&db, "session", profile.kind())?.unwrap();
            assert_eq!(binding.metadata.get("manualTitle"), Some(&Value::Null));
            assert_eq!(
                provider_session_manual_title(&db, profile.kind(), "first")?,
                None
            );
        }
        Ok(())
    }

    #[test]
    fn catalog_title_lookup_distinguishes_legacy_titles_from_explicit_clears() -> Result<()> {
        let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
        load_titled_conversation(&mut db, "codex", "session", "First-ID", "Original", 3)?;
        db.execute(
            "UPDATE sessions SET title = '  Legacy title  ', title_source = 'manual' WHERE id = 'session'",
            [],
        )?;
        let lookup = || provider_session_manual_title(&db, "codex", "fIrSt-Id");
        assert_eq!(lookup()?.as_deref(), Some("Legacy title"));
        assert_eq!(
            provider_session_manual_titles(&db, "codex")?["first-id"],
            "Legacy title"
        );
        db.execute("UPDATE provider_bindings SET resume_state = 'expired'", [])?;
        assert_eq!(lookup()?, None);
        db.execute("UPDATE provider_bindings SET resume_state = 'resumed'", [])?;
        for metadata in [json!({"manualTitle": null}), json!({"manualTitle": "  "})] {
            db.execute(
                "UPDATE provider_bindings SET metadata_json = ?",
                [metadata.to_string()],
            )?;
            assert_eq!(lookup()?, None);
        }
        db.execute("UPDATE provider_bindings SET metadata_json = '{broken'", [])?;
        assert_eq!(lookup()?.as_deref(), Some("Legacy title"));
        db.pragma_update(None, "query_only", true)?;
        assert_eq!(lookup()?.as_deref(), Some("Legacy title"));
        Ok(())
    }

    #[test]
    fn catalog_load_changes_only_target_directory_and_rolls_back_environment() -> Result<()> {
        let workspace_path = test_abs("/workspace");
        let worktree_path = test_abs("/worktree");
        let other_worktree = test_abs("/other-worktree");
        for managed in [false, true] {
            let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
            rename_session(
                &mut db,
                &command("rename-target"),
                "session",
                "Before load",
                3,
                3,
            )?;
            if managed {
                db.execute(
                    "INSERT INTO execution_contexts (id, workspace_id, kind, cwd, created_at)
                     VALUES ('worktree-context', 'workspace', 'git-worktree', ?1, 3)",
                    [&worktree_path],
                )?;
                db.execute(
                    "INSERT INTO worktrees (id, execution_context_id, repository_root, worktree_path,
                         branch_name, state, created_at, updated_at)
                     VALUES ('worktree', 'worktree-context', ?1, ?2, 'feature', 'ready', 3, 3)",
                    params![&workspace_path, &worktree_path],
                )?;
                db.execute(
                    "UPDATE sessions SET execution_context_id = 'worktree-context', cwd = ?1
                     WHERE id = 'session'",
                    [&worktree_path],
                )?;
                db.execute(
                    "UPDATE session_environment_bindings SET managed_worktree_id = 'worktree',
                         active_target = 'worktree' WHERE session_id = 'session'",
                    [],
                )?;
            }
            let before = require_session(&db, "session")?;
            let environment_before: (String, Option<String>, String) = db.query_row(
                "SELECT local_execution_context_id, managed_worktree_id, active_target
                 FROM session_environment_bindings WHERE session_id = 'session'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            load_provider_catalog_binding_with_rollback(
                &mut db,
                &command("catalog-other-directory"),
                &ClaudeCatalogLoad {
                    binding_id: "loaded",
                    session_id: "session",
                    scene_id: "scene",
                    cwd: &before.cwd,
                    provider_session_id: "conversation",
                    title: "Existing conversation",
                    model: None,
                    permission_mode: "default",
                },
                "claude-code",
                false,
                Some(CatalogReplacement {
                    takeover_from: None,
                    source_cwd: Some(&other_worktree),
                }),
                4,
            )?;
            let loaded = require_session(&db, "session")?;
            assert_eq!(loaded.title, "Existing conversation");
            assert_eq!(loaded.title_source.as_deref(), Some("auto"));
            assert_eq!(
                loaded.provider_title.as_deref(),
                Some("Existing conversation")
            );
            assert_eq!(loaded.cwd, other_worktree);
            assert_ne!(loaded.execution_context_id, before.execution_context_id);
            let environment = crate::hierarchy::session_environment::binding(&db, "session")?
                .context("environment after catalog load")?;
            assert_eq!(
                environment.target,
                crate::hierarchy::session_environment::Target::Local
            );
            assert_eq!(environment.local_path, loaded.cwd);
            let original_context: String = db.query_row(
                "SELECT cwd FROM execution_contexts WHERE id = ?",
                [&before.execution_context_id],
                |row| row.get(0),
            )?;
            assert_eq!(original_context, before.cwd);

            // The same persisted snapshot is used after a runtime restart.
            rollback_interrupted_catalog_loads(&mut db, 5)?;
            let restored = require_session(&db, "session")?;
            assert_eq!(restored.cwd, before.cwd);
            assert_eq!(restored.execution_context_id, before.execution_context_id);
            assert_eq!(restored.kind, before.kind);
            assert_eq!(restored.title, before.title);
            assert_eq!(restored.title_source, before.title_source);
            assert_eq!(restored.provider_title, before.provider_title);
            let environment_after: (String, Option<String>, String) = db.query_row(
                "SELECT local_execution_context_id, managed_worktree_id, active_target
                 FROM session_environment_bindings WHERE session_id = 'session'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            assert_eq!(environment_after, environment_before);
            assert!(
                !db.prepare("SELECT 1 FROM execution_contexts WHERE id = ?")?
                    .exists([&loaded.execution_context_id])?
            );
        }
        Ok(())
    }

    #[test]
    fn catalog_load_in_context_subdirectory_preserves_context_and_cancels_cleanly() -> Result<()> {
        let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
        let before = require_session(&db, "session")?;
        let subdirectory = test_abs("/workspace/subdirectory");
        load_provider_catalog_binding_with_rollback(
            &mut db,
            &command("catalog-subdirectory"),
            &ClaudeCatalogLoad {
                binding_id: "loaded",
                session_id: "session",
                scene_id: "scene",
                cwd: &before.cwd,
                provider_session_id: "conversation",
                title: "Existing conversation",
                model: None,
                permission_mode: "default",
            },
            "claude-code",
            false,
            Some(CatalogReplacement {
                takeover_from: None,
                source_cwd: Some(&subdirectory),
            }),
            4,
        )?;
        let loaded = require_session(&db, "session")?;
        assert_eq!(loaded.cwd, subdirectory);
        assert_eq!(loaded.execution_context_id, before.execution_context_id);
        cancel_claude_catalog_load(&mut db, &command("cancel"), "session", 4, 5)?;
        let restored = require_session(&db, "session")?;
        assert_eq!(restored.cwd, before.cwd);
        assert_eq!(restored.execution_context_id, before.execution_context_id);
        Ok(())
    }

    #[test]
    fn catalog_load_relocates_and_finishes_each_runtime_provider_transaction() -> Result<()> {
        let other_worktree = test_abs("/other-worktree");
        for provider in ["codex", "dsh", "antigravity"] {
            for outcome in ["failure", "cancel", "restart", "confirm"] {
                let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
                db.execute(
                    "UPDATE sessions SET kind = ? WHERE id = 'session'",
                    [provider],
                )?;
                db.execute(
                    "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                         resume_state, restore_state, metadata_json, created_at, updated_at, validated_at)
                     VALUES ('previous', 'session', ?, 'previous-conversation', 'available',
                         'none', '{}', 3, 100, 100)",
                    [provider],
                )?;
                let before = require_session(&db, "session")?;
                load_provider_catalog_binding_with_rollback(
                    &mut db,
                    &command("catalog-relocate"),
                    &ClaudeCatalogLoad {
                        binding_id: "loaded",
                        session_id: "session",
                        scene_id: "scene",
                        cwd: &before.cwd,
                        provider_session_id: "conversation",
                        title: "Existing conversation",
                        model: None,
                        permission_mode: "default",
                    },
                    provider,
                    false,
                    Some(CatalogReplacement {
                        takeover_from: None,
                        source_cwd: Some(&other_worktree),
                    }),
                    4,
                )?;
                let pending = runtime_provider_binding(&db, "session", provider)?
                    .context("staged catalog binding")?;
                assert_eq!(pending.id, "loaded", "{provider}/{outcome}");
                assert_eq!(require_session(&db, "session")?.cwd, other_worktree);
                match outcome {
                    "failure" => {
                        change_runtime_provider_restore(
                            &mut db,
                            &command("failed"),
                            "session",
                            provider,
                            ClaudeRestore::Fail {
                                binding_id: "loaded",
                                error: "resume failed",
                            },
                            "Provider",
                            5,
                        )?;
                    }
                    "cancel" => cancel_provider_catalog_load(
                        &mut db,
                        &command("cancel"),
                        "session",
                        provider,
                        4,
                        5,
                    )?,
                    "restart" => rollback_interrupted_catalog_loads(&mut db, 5)?,
                    "confirm" => {
                        start_claude_run(&mut db, "run", "generation", 5)?;
                        record_provider_identity(
                            &mut db,
                            &command("confirmed"),
                            &ProviderIdentity {
                                binding_id: "unused",
                                session_id: "session",
                                run_id: "run",
                                generation: "generation",
                                provider_session_id: "conversation",
                                expected_id: Some("conversation"),
                                launch_metadata: &Value::Null,
                                observed_metadata: &Value::Null,
                                event_name: if provider == "dsh" {
                                    "ready"
                                } else {
                                    "SessionStart"
                                },
                                first_for_run: true,
                            },
                            provider,
                            None,
                            false,
                            6,
                        )?;
                        rollback_interrupted_catalog_loads(&mut db, 7)?;
                    }
                    _ => unreachable!(),
                }
                let after = require_session(&db, "session")?;
                let binding = runtime_provider_binding(&db, "session", provider)?
                    .context("catalog result binding")?;
                if outcome == "confirm" {
                    assert_eq!(after.cwd, other_worktree);
                    assert_eq!(binding.id, "loaded");
                    assert!(binding.metadata.get("catalogRollback").is_none());
                } else {
                    assert_eq!(after.cwd, before.cwd, "{provider}/{outcome}");
                    assert_eq!(after.execution_context_id, before.execution_context_id);
                    assert_eq!(binding.id, "previous");
                    assert_eq!(binding.restore_state, "none");
                    assert!(binding.resumable);
                }
            }
        }
        Ok(())
    }

    #[test]
    fn restore_automatic_title_reuses_provider_or_creation_default() -> Result<()> {
        for (profile, provider_title, expected) in [
            (LaunchProfile::Shell, None, "Shell"),
            (LaunchProfile::ClaudeCode, None, "Claude"),
            (LaunchProfile::Codex, None, "Codex"),
            (
                LaunchProfile::Codex,
                Some("Provider title"),
                "Provider title",
            ),
            (LaunchProfile::Dsh, None, "DSH"),
            (LaunchProfile::Antigravity, None, "Antigravity"),
        ] {
            let db_file = tempfile::NamedTempFile::new()?;
            let mut db = shell_session_fixture(Connection::open(db_file.path())?)?;
            if profile != LaunchProfile::Shell {
                promote_shell_to_agent(&mut db, &command("promote"), "session", profile, 3)?;
            }
            rename_session(&mut db, &command("rename"), "session", "Manual title", 4, 4)?;
            db.execute(
                "UPDATE sessions SET provider_title = ? WHERE id = 'session'",
                [provider_title],
            )?;
            let before = require_session(&db, "session")?;

            let graph = crate::session_graph::project_scene_graph(&db, "scene", Some("window"))?;
            assert_eq!(graph["nodes"][0]["titleSource"], "manual");
            assert!(restore_codex_title(&mut db, &command("restore"), "session", 5)?.is_some());
            drop(db);
            let mut db = Connection::open(db_file.path())?;
            let restored = require_session(&db, "session")?;
            assert_eq!(restored.title, expected);
            assert_eq!(
                restored.title_source.as_deref(),
                Some(if provider_title.is_some() {
                    "auto"
                } else {
                    "default"
                })
            );
            assert_eq!(restored.provider_title, before.provider_title);
            assert_eq!(restored.cwd, before.cwd);
            assert_eq!(restored.status, before.status);
            assert_eq!(restored.execution_context_id, before.execution_context_id);
            assert!(restore_codex_title(&mut db, &command("again"), "session", 6)?.is_none());
            assert_eq!(require_session(&db, "session")?, restored);
            let graph = crate::session_graph::project_scene_graph(&db, "scene", Some("window"))?;
            assert_eq!(graph["nodes"][0]["title"], expected);
            assert_eq!(
                graph["nodes"][0]["titleSource"],
                restored.title_source.unwrap()
            );
        }
        Ok(())
    }

    #[test]
    fn restore_automatic_title_rejects_a_read_only_connection() -> Result<()> {
        let mut db = shell_session_fixture(Connection::open_in_memory()?)?;
        rename_session(&mut db, &command("rename"), "session", "Manual title", 3, 3)?;
        let before = require_session(&db, "session")?;
        db.pragma_update(None, "query_only", true)?;
        let error = restore_codex_title(&mut db, &command("restore"), "session", 4).unwrap_err();
        assert!(error.to_string().contains("read-only"));
        assert_eq!(require_session(&db, "session")?, before);
        Ok(())
    }

    fn start_claude_run(db: &mut Connection, id: &str, generation: &str, now: i64) -> Result<()> {
        start_run(
            db,
            &command(id),
            &StartRunInput {
                id: id.into(),
                session_id: "session".into(),
                runtime_generation: generation.into(),
                pid: None,
                cols: 80,
                rows: 24,
                now,
            },
            now,
        )?;
        Ok(())
    }

    fn assert_session_status(db: &Connection, status: &str, work_status: &str) -> Result<()> {
        let (actual_status, actual_work_status): (String, String) = db.query_row(
            "SELECT status, work_status FROM sessions WHERE id = 'session'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(
            (actual_status.as_str(), actual_work_status.as_str()),
            (status, work_status)
        );
        Ok(())
    }

    #[test]
    fn starting_a_bound_claude_session_clears_the_previous_exit_status() -> Result<()> {
        let mut db = claude_session_db()?;
        start_claude_run(&mut db, "first-run", "first-generation", 4)?;
        record_claude_identity(
            &mut db,
            &command("bind"),
            &ClaudeIdentity {
                binding_id: "binding",
                session_id: "session",
                run_id: "first-run",
                generation: "first-generation",
                provider_session_id: "conversation",
                expected_id: None,
                launch_metadata: &Value::Null,
                observed_metadata: &Value::Null,
                event_name: "SessionStart",
                first_for_run: true,
            },
            5,
        )?;
        finish_run(&mut db, &command("exit"), "first-run", 0, None, 6, 6)?;
        assert_session_status(&db, "exited", "exited")?;

        start_claude_run(&mut db, "resumed-run", "next-generation", 7)?;
        assert_session_status(&db, "running", "starting")?;
        Ok(())
    }

    #[test]
    fn starting_a_claude_run_preserves_non_exit_work_status() -> Result<()> {
        for status in ["idle", "running", "needs-input", "interrupted"] {
            let mut db = claude_session_db()?;
            db.execute(
                "UPDATE sessions SET work_status = ? WHERE id = 'session'",
                [status],
            )?;

            start_claude_run(&mut db, "replacement-run", "first-generation", 4)?;
            assert_session_status(&db, "running", status)?;
        }
        Ok(())
    }

    #[test]
    fn write_conversation_selection_supports_effortless_dsh_claude_and_codex_yolo() -> Result<()> {
        let db = shell_session_fixture(Connection::open_in_memory()?)?;
        let cwd: String = db.query_row("SELECT cwd FROM sessions WHERE id = 'session'", [], |r| r.get(0))?;
        let cwd_path = Path::new(&cwd);

        // 1. DSH switching to a model without reasoning effort clears agentEffort & facts.effort.
        db.execute("UPDATE sessions SET kind = 'dsh' WHERE id = 'session'", [])?;
        db.execute(
            "INSERT INTO session_runs (id, session_id, ordinal, runtime_generation, profile, status, started_at)
             VALUES ('run-dsh', 'session', 1, 'gen-1', 'dsh', 'running', 10)",
            [],
        )?;
        let dsh_meta = json!({
            "provider": "dsh",
            "cwd": cwd,
            "providerSource": "codex",
            "model": "deepseek-reasoner",
            "agentEffort": "high",
            "restore_baseline": {
                "version": 1,
                "cwd": cwd,
                "fingerprint": "fp-dsh",
                "transcript": null,
                "facts": {
                    "id": "dsh-native-1",
                    "provider": "Dsh",
                    "dsh_created": 42,
                    "confirmed": true,
                    "model": "deepseek-reasoner",
                    "effort": "high"
                }
            }
        });
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, metadata_json, resume_state, restore_state, validated_at, created_at, updated_at)
             VALUES ('bind-dsh', 'session', 'dsh', 'dsh-native-1', ?1, 'available', 'none', 10, 10, 10)",
            [serde_json::to_string(&dsh_meta)?],
        )?;
        write_conversation_selection(
            &db,
            ConversationSelection {
                card: "session",
                native: "dsh-native-1",
                provider: SelectionProvider::Dsh { created: 42 },
                binding: "bind-dsh",
                run: "run-dsh",
                generation: "gen-1",
                cwd: cwd_path,
                model: "deepseek-chat",
                effort: None,
            },
        )?;
        let updated_dsh = dsh_binding(&db, "session")?.unwrap();
        assert_eq!(updated_dsh.metadata["model"], "deepseek-chat");
        assert!(updated_dsh.metadata.get("agentEffort").is_none());
        assert!(updated_dsh.metadata["restore_baseline"]["facts"]["effort"].is_null());

        // 2. Codex --yolo (Unrestricted + Never) persists model & effort selection.
        db.execute("UPDATE sessions SET kind = 'codex' WHERE id = 'session'", [])?;
        db.execute(
            "INSERT INTO session_runs (id, session_id, ordinal, runtime_generation, profile, status, started_at)
             VALUES ('run-codex', 'session', 2, 'gen-1', 'codex', 'running', 20)",
            [],
        )?;
        let codex_meta = json!({
            "provider": "codex",
            "cwd": cwd,
            "model": "gpt-5.4",
            "reasoningEffort": "high",
            "restore_baseline": {
                "version": 1,
                "cwd": cwd,
                "fingerprint": "fp-codex",
                "transcript": null,
                "facts": {
                    "id": "codex-native-1",
                    "provider": "Codex",
                    "confirmed": true,
                    "source": "Reply",
                    "network": true,
                    "read_scope": "Unrestricted",
                    "model": "gpt-5.4",
                    "effort": "high",
                    "permission": {
                        "Codex": {
                            "sandbox": "Unrestricted",
                            "approval": "Never",
                            "reviewer": "User",
                            "plan": false
                        }
                    }
                }
            }
        });
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, metadata_json, resume_state, restore_state, validated_at, created_at, updated_at)
             VALUES ('bind-codex', 'session', 'codex', 'codex-native-1', ?1, 'available', 'none', 20, 20, 20)",
            [serde_json::to_string(&codex_meta)?],
        )?;
        write_conversation_selection(
            &db,
            ConversationSelection {
                card: "session",
                native: "codex-native-1",
                provider: SelectionProvider::Codex,
                binding: "bind-codex",
                run: "run-codex",
                generation: "gen-1",
                cwd: cwd_path,
                model: "gpt-5.4",
                effort: Some("low"),
            },
        )?;
        let updated_codex = codex_binding(&db, "session")?.unwrap();
        assert_eq!(updated_codex.metadata["reasoningEffort"], "low");
        assert_eq!(updated_codex.metadata["restore_baseline"]["facts"]["effort"], "low");

        // 3. Claude persists effort updates into metadata and restore_baseline.
        db.execute("UPDATE sessions SET kind = 'claude-code' WHERE id = 'session'", [])?;
        db.execute(
            "INSERT INTO session_runs (id, session_id, ordinal, runtime_generation, profile, status, started_at)
             VALUES ('run-claude', 'session', 3, 'gen-1', 'claude-code', 'running', 30)",
            [],
        )?;
        let claude_meta = json!({
            "provider": "claude-code",
            "cwd": cwd,
            "model": "matou-role/sonnet",
            "effort": "high",
            "restore_baseline": {
                "version": 1,
                "cwd": cwd,
                "fingerprint": "fp-claude",
                "transcript": true,
                "facts": {
                    "id": "claude-native-1",
                    "provider": "Claude",
                    "confirmed": false,
                    "route": "anthropic",
                    "token_source": "env",
                    "model": "matou-role/sonnet",
                    "effort": "high"
                }
            }
        });
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, metadata_json, resume_state, restore_state, validated_at, created_at, updated_at)
             VALUES ('bind-claude', 'session', 'claude-code', 'claude-native-1', ?1, 'available', 'none', 30, 30, 30)",
            [serde_json::to_string(&claude_meta)?],
        )?;
        write_conversation_selection(
            &db,
            ConversationSelection {
                card: "session",
                native: "claude-native-1",
                provider: SelectionProvider::Claude,
                binding: "bind-claude",
                run: "run-claude",
                generation: "gen-1",
                cwd: cwd_path,
                model: "matou-role/sonnet",
                effort: Some("low"),
            },
        )?;
        let updated_claude = claude_binding(&db, "session")?.unwrap();
        assert_eq!(updated_claude.metadata["effort"], "low");
        assert_eq!(updated_claude.metadata["restore_baseline"]["facts"]["effort"], "low");

        // A newer unvalidated 'unknown' seed row must never shadow a validated
        // resumable Claude binding on the same card.
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, metadata_json, resume_state, restore_state, created_at, updated_at)
             VALUES ('pending:session', 'session', 'claude-code', 'pending-session', '{}', 'unknown', 'none', 99, 99)",
            [],
        )?;
        let selected = claude_binding(&db, "session")?.unwrap();
        assert_eq!(selected.id, "bind-claude");
        assert!(selected.resumable);
        Ok(())
    }
}
