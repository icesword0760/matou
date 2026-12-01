use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::sessions::InterfaceLocale;

// Catalog takeover can reactivate an existing row before any new hook arrives.
// Expiring the old rows in that same transaction can give them the same timestamp.
pub(crate) const CURRENT_BINDING: &str = "SELECT binding.id FROM provider_bindings AS binding
    WHERE binding.session_id = sessions.id AND binding.provider = sessions.kind
    ORDER BY CASE WHEN json_valid(binding.metadata_json) THEN
        json_type(binding.metadata_json, '$.catalogRollback') IS NOT NULL ELSE 0 END DESC,
        binding.updated_at DESC, (binding.resume_state = 'expired') ASC,
        binding.created_at DESC, binding.id DESC LIMIT 1";

pub(crate) const BINDING_COLUMNS: &str = "provider.id AS fork_binding_id,
    provider.provider_session_id, provider.metadata_json AS provider_metadata_json,
    provider.resume_state, provider.restore_state, provider.restore_error,
    provider.validated_at, provider.invalidated_at, provider.user_exited_at";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ForkDisabledReason {
    Restoring,
    ReplyInProgress,
    NeedsInput,
    NeedsFirstReply,
    HistoryMissing,
    HistoryUnverified,
    NoAvailableModel,
    ParentUnavailable,
    SourceUnavailable,
    SourceChanged,
    SourceEnded,
    UnsupportedType,
}

impl ForkDisabledReason {
    pub fn from_value(value: &Value) -> Option<Self> {
        Self::deserialize(value).ok()
    }

    pub fn message(self, locale: InterfaceLocale, parent: bool) -> &'static str {
        use ForkDisabledReason::*;
        let (zh, en) = match (self, parent) {
            (Restoring, false) => (
                "当前会话正在恢复，完成后即可创建分支",
                "This session is restoring. Try again when it's ready.",
            ),
            (Restoring, true) => (
                "父会话正在恢复，完成后即可创建兄弟分支",
                "The parent session is restoring. Try again when it's ready.",
            ),
            (ReplyInProgress, false) => (
                "等当前回复完成后即可创建分支",
                "You can fork once the current reply finishes.",
            ),
            (ReplyInProgress, true) => (
                "等父会话当前回复完成后即可创建兄弟分支",
                "Wait for the parent session's current reply to finish before forking.",
            ),
            (NeedsInput, false) => (
                "请先处理当前会话中的确认请求，再等回复完成",
                "Respond to the prompt in this session, then wait for the reply to finish.",
            ),
            (NeedsInput, true) => (
                "请先处理父会话中的确认请求，再等回复完成",
                "Respond to the prompt in the parent session, then wait for the reply to finish.",
            ),
            (NeedsFirstReply, false) => (
                "发送一条消息并等待首轮回复完成，即可创建分支",
                "Send a message and wait for the first reply to finish before forking.",
            ),
            (NeedsFirstReply, true) => (
                "父会话完成首轮回复后即可创建兄弟分支",
                "Wait for the parent session to finish its first reply before forking.",
            ),
            (HistoryMissing, false) => (
                "找不到原会话历史，无法创建分支",
                "The original conversation history could not be found.",
            ),
            (HistoryMissing, true) => (
                "找不到父会话历史，无法创建兄弟分支",
                "The parent session's conversation history could not be found.",
            ),
            (HistoryUnverified, false) => (
                "无法验证原会话历史，暂不能创建分支",
                "Could not verify the original conversation history for forking.",
            ),
            (HistoryUnverified, true) => (
                "无法验证父会话历史，暂不能创建兄弟分支",
                "Could not verify the parent session's history for forking.",
            ),
            (NoAvailableModel, _) => (
                "原会话历史仍可用，请先选择可用模型后重试",
                "The conversation history is available. Choose an available model and try again.",
            ),
            (ParentUnavailable, _) => (
                "父会话已归档或不在当前画布，无法创建兄弟分支",
                "The parent session is archived or unavailable in this canvas.",
            ),
            (SourceUnavailable, _) => (
                "当前会话已归档或不在当前画布，无法创建分支",
                "This session is archived or unavailable in this canvas.",
            ),
            (SourceChanged, false) => (
                "当前会话已切换对话，请重新打开分支弹窗",
                "This session switched conversations. Reopen the fork dialog.",
            ),
            (SourceChanged, true) => (
                "父会话已切换对话，请重新打开分支弹窗",
                "The parent session switched conversations. Reopen the fork dialog.",
            ),
            (SourceEnded, false) => (
                "当前会话已结束或更换对话，无法从这段历史创建分支",
                "This session ended or switched conversations. Its previous history cannot be forked.",
            ),
            (SourceEnded, true) => (
                "父会话已结束或更换对话，无法从这段历史创建兄弟分支",
                "The parent session ended or switched conversations. Its previous history cannot be forked.",
            ),
            (UnsupportedType, _) => (
                "该会话类型不支持创建分支",
                "This session type does not support forking.",
            ),
        };
        locale.text(zh, en)
    }
}

impl std::fmt::Display for ForkDisabledReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message(InterfaceLocale::English, false))
    }
}

impl std::error::Error for ForkDisabledReason {}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestoreFailure {
    Startup,
    HistoryMissing,
    IdentityMismatch,
    Unknown,
}

impl RestoreFailure {
    pub fn classify(error: &str) -> Self {
        let error = error
            .strip_prefix("provider fork rebuild failed: ")
            .or_else(|| error.strip_prefix("Fork CLI could not start: "))
            .unwrap_or(error);
        let detail = error
            .strip_prefix("provider process could not start: ")
            .unwrap_or(error);
        if matches!(
            detail,
            "SESSION_NOT_FOUND"
                | "provider session not found"
                | "Antigravity session history is unavailable in this working directory"
        ) || detail.eq_ignore_ascii_case("No conversation found")
            || detail.starts_with("No conversation found with session ID: ")
        {
            Self::HistoryMissing
        } else if matches!(
            detail,
            "IDENTITY_MISMATCH"
                | "The context returned by the AI session does not match the session being restored; try restoring again"
                | "AI 会话返回的上下文与待恢复会话不一致，请重试恢复"
        ) {
            Self::IdentityMismatch
        } else if detail == "模型已不可用"
            || detail.strip_suffix(": 模型已不可用").is_some_and(|role| {
                role.split_once(" · ").is_some_and(|(role, provider)| {
                    matches!(role, "opus" | "sonnet" | "haiku" | "fable") && !provider.is_empty()
                })
            })
            || matches!(
                detail,
                "The provider configuration bound to this session does not exist"
                    | "会话绑定的供应商配置不存在"
                    | "Subscription launch service is unavailable"
                    | "该订阅账号需要重新登录"
                    | "Sign in to this subscription account again in Settings."
                    | "还没有可用的订阅账号，请先在设置里添加并启用"
                    | "No subscription account is available. Add and enable one in Settings."
                    | "订阅账号的模型信息缺失，请刷新账号或重新登录"
                    | "Model information is missing for this subscription account. Refresh the account or sign in again."
            )
            || (error != detail
                && (detail.starts_with("Codex CLI (") && detail.contains(" was not found.")
                    || detail.starts_with("未检测到 Codex（命令：")))
        {
            Self::Startup
        } else {
            Self::Unknown
        }
    }

    pub fn from_metadata(metadata: &Value, error: Option<&str>) -> Self {
        match metadata.get("restoreFailure") {
            Some(reason) => Self::deserialize(reason).unwrap_or(Self::Unknown),
            None => error.map_or(Self::Unknown, Self::classify),
        }
    }
}

#[derive(Clone)]
pub struct ForkBinding {
    pub id: String,
    pub provider_session_id: String,
    pub metadata: Value,
    pub restore_state: String,
    pub resume_state: String,
    pub history_verified: bool,
    pub invalidated: bool,
    pub user_exited: bool,
    pub failure: RestoreFailure,
}

pub(crate) fn read_binding(row: &Row<'_>) -> rusqlite::Result<Option<ForkBinding>> {
    let Some(id) = row.get::<_, Option<String>>("fork_binding_id")? else {
        return Ok(None);
    };
    let metadata: String = row.get("provider_metadata_json")?;
    let metadata = serde_json::from_str(&metadata).unwrap_or(Value::Null);
    let error: Option<String> = row.get("restore_error")?;
    Ok(Some(ForkBinding {
        id,
        provider_session_id: row.get("provider_session_id")?,
        restore_state: row.get("restore_state")?,
        resume_state: row.get("resume_state")?,
        history_verified: row.get::<_, Option<i64>>("validated_at")?.is_some(),
        invalidated: row.get::<_, Option<i64>>("invalidated_at")?.is_some(),
        user_exited: row.get::<_, Option<i64>>("user_exited_at")?.is_some(),
        failure: RestoreFailure::from_metadata(&metadata, error.as_deref()),
        metadata,
    }))
}

pub fn current(
    db: &Connection,
    session_id: &str,
) -> Result<Option<(String, String, String, Option<ForkBinding>)>> {
    Ok(db.query_row(
        &format!("SELECT sessions.kind, sessions.cwd, sessions.work_status, {BINDING_COLUMNS}
            FROM sessions LEFT JOIN provider_bindings AS provider ON provider.id = ({CURRENT_BINDING})
            WHERE sessions.id = ? AND sessions.archived_at IS NULL"),
        [session_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, read_binding(row)?)),
    ).optional()?)
}

pub fn binding_can_fork(metadata: &Value) -> bool {
    match metadata.get("canFork") {
        Some(value) => value == true,
        None => metadata["observedUserPrompt"] == true && metadata["observedNormalStop"] == true,
    }
}

pub fn disabled_reason(
    kind: &str,
    work_status: &str,
    binding: Option<&ForkBinding>,
) -> Option<ForkDisabledReason> {
    use ForkDisabledReason::*;
    let first_turn = || match work_status {
        "running" => ReplyInProgress,
        "needs-input" => NeedsInput,
        _ => NeedsFirstReply,
    };
    if !matches!(kind, "claude-code" | "codex" | "antigravity") {
        return Some(UnsupportedType);
    }
    let Some(binding) = binding else {
        return Some(first_turn());
    };
    if binding.user_exited || binding.resume_state == "expired" {
        return Some(SourceEnded);
    }
    if binding.restore_state == "restoring" {
        return Some(Restoring);
    }
    if binding.restore_state == "failed" {
        match binding.failure {
            RestoreFailure::HistoryMissing => return Some(HistoryMissing),
            RestoreFailure::IdentityMismatch | RestoreFailure::Unknown => {
                return Some(HistoryUnverified);
            }
            RestoreFailure::Startup => {}
        }
        if !binding.history_verified || !binding_can_fork(&binding.metadata) {
            return Some(HistoryUnverified);
        }
    } else {
        if binding.invalidated || binding.resume_state == "failed" {
            return Some(HistoryUnverified);
        }
        if !binding_can_fork(&binding.metadata) {
            return Some(first_turn());
        }
        if !binding.history_verified
            || !matches!(binding.resume_state.as_str(), "available" | "resumed")
        {
            return Some(HistoryUnverified);
        }
    }
    binding
        .provider_session_id
        .trim()
        .is_empty()
        .then_some(HistoryMissing)
}

pub(crate) fn unbound_restore(
    db: &Connection,
    session_id: &str,
    kind: &str,
    work_status: &str,
) -> Result<Option<Value>> {
    if kind != "codex" || !matches!(work_status, "error" | "starting") {
        return Ok(None);
    }
    Ok(crate::sessions::unbound_codex_restore(db, session_id)?.filter(|previous| {
        matches!(previous["restoreState"].as_str(), Some("failed" | "restoring"))
    }))
}

pub(crate) fn unbound_restore_reason(previous: &Value) -> ForkDisabledReason {
    if previous["restoreState"] == "restoring" {
        ForkDisabledReason::Restoring
    } else if previous["restoreError"].as_str().map(RestoreFailure::classify)
        == Some(RestoreFailure::HistoryMissing)
    {
        ForkDisabledReason::HistoryMissing
    } else {
        ForkDisabledReason::HistoryUnverified
    }
}

pub fn accepted_binding(
    db: &Connection,
    session: &str,
    provider: &str,
    id: &str,
    continuing: bool,
) -> Result<(String, ForkBinding)> {
    use ForkDisabledReason::*;
    let (kind, cwd, status, binding) = current(db, session)?.ok_or(SourceUnavailable)?;
    let mut binding = binding
        .filter(|binding| kind == provider && binding.provider_session_id == id)
        .ok_or(HistoryUnverified)?;
    // An accepted Codex lease can resume while the same, already validated
    // conversation is independently restoring in its own foreground card.
    if continuing && binding.restore_state == "restoring" {
        binding.restore_state = "none".into();
    }
    if let Some(reason) = disabled_reason(&kind, &status, Some(&binding)) {
        return Err(reason.into());
    }
    Ok((cwd, binding))
}

pub fn stored_failure(reason: ForkDisabledReason, detail: &str) -> String {
    format!(
        "{} {detail}",
        serde_json::to_value(reason).expect("serialize Fork reason")
    )
}

pub fn read_stored_failure(error: &str) -> Option<(ForkDisabledReason, &str)> {
    let (code, detail) = error.split_once(' ')?;
    serde_json::from_str(code)
        .ok()
        .map(|reason| (reason, detail))
}
