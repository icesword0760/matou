//! Reduce authenticated Antigravity hook and statusline observations for one run.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::{
    antigravity_launch::{LaunchMode, PermissionMode, valid_conversation_id},
    dsh_events::js_whitespace,
    provider_hook::HookNotification,
};

pub const FORK_COMMAND: &str = "/fork\r";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum WorkStatus {
    Starting,
    Idle,
    Running,
    NeedsInput,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Hook,
    Statusline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryFailure {
    IdentityMismatch,
    ForkTimeout,
    Exited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryState {
    Fresh,
    AwaitingIdentity,
    Confirmed,
    Failed(RecoveryFailure),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Identity<'a> {
    pub conversation_id: &'a str,
    pub cwd: Option<&'a str>,
    pub model: Option<&'a str>,
    pub permission: Option<PermissionMode>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub event_type: &'static str,
    pub title: &'static str,
    pub subtitle: String,
    pub body: String,
    pub sound: bool,
    pub cooldown_key: &'static str,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticEvent {
    pub kind: &'static str,
    pub provider_event_id: Option<String>,
    pub occurred_at: f64,
    pub payload: Value,
}

#[derive(Debug, PartialEq)]
pub struct Update<'a> {
    pub event_name: Option<&'a str>,
    pub source: Source,
    /// Forward accepted HUD data to the existing HUD projection.
    pub payload: &'a Map<String, Value>,
    pub identity: Option<Identity<'a>>,
    pub work_status: Option<WorkStatus>,
    pub permission_changed: Option<PermissionMode>,
    pub notification: Option<Notification>,
    pub semantic_events: Vec<SemanticEvent>,
    pub transcript_path: Option<&'a str>,
    pub title_candidate: Option<String>,
}

#[derive(Debug, PartialEq)]
pub enum Outcome<'a> {
    Ignored,
    SendForkCommand,
    IdentityMismatch { expected: String, actual: &'a str },
    Observed(Update<'a>),
}

pub struct Run {
    run_id: String,
    mode: LaunchMode,
    recovery: RecoveryState,
    retired: bool,
    conversation: Option<String>,
    bound_cwd: Option<String>,
    bound_model: Option<String>,
    status_window: Option<u64>,
    bound_permission: Option<PermissionMode>,
    slash_sent: bool,
    work_status: WorkStatus,
    last_agent_state: Option<String>,
    error_latched: bool,
    launch_permission: PermissionMode,
    permission: PermissionMode,
    observed_cycle_mode: bool,
    observed_prompt: bool,
    observed_stop: bool,
    inherited_fork: bool,
}

impl Run {
    pub fn new(run_id: impl Into<String>, mode: LaunchMode, permission: PermissionMode) -> Self {
        let recovery = if mode == LaunchMode::Fresh {
            RecoveryState::Fresh
        } else {
            RecoveryState::AwaitingIdentity
        };
        Self {
            run_id: run_id.into(),
            mode,
            recovery,
            retired: false,
            conversation: None,
            bound_cwd: None,
            bound_model: None,
            status_window: None,
            bound_permission: None,
            slash_sent: false,
            work_status: WorkStatus::Starting,
            last_agent_state: None,
            error_latched: false,
            launch_permission: permission,
            permission,
            observed_cycle_mode: false,
            observed_prompt: false,
            observed_stop: false,
            inherited_fork: false,
        }
    }

    pub fn conversation_id(&self) -> Option<&str> {
        self.conversation.as_deref()
    }

    pub(crate) fn untouched(&self) -> bool {
        self.mode == LaunchMode::Fresh && self.conversation.is_none() && !self.observed_prompt && !self.observed_stop && !self.retired
    }

    pub fn work_status(&self) -> WorkStatus {
        self.work_status
    }

    pub fn recovery_state(&self) -> RecoveryState {
        self.recovery
    }

    pub fn can_fork(&self) -> bool {
        self.conversation.is_some()
            && (self.inherited_fork || self.observed_prompt && self.observed_stop)
    }

    /// Ordinary restore remains pending until a definitive event arrives. A
    /// fork has a bounded identity handshake and can be retried in a new run.
    pub fn deadline_elapsed(&mut self) -> RecoveryState {
        if self.recovery == RecoveryState::AwaitingIdentity
            && matches!(self.mode, LaunchMode::Fork(_))
        {
            self.fail(RecoveryFailure::ForkTimeout);
        }
        self.recovery
    }

    pub fn retire(&mut self) {
        if self.recovery == RecoveryState::AwaitingIdentity {
            self.fail(RecoveryFailure::Exited);
        }
        self.retired = true;
    }

    fn fail(&mut self, failure: RecoveryFailure) {
        self.recovery = RecoveryState::Failed(failure);
        self.retired = true;
    }

    /// The caller authenticates the observation and passes the owning run ID.
    /// `now_ms` supplies the fallback timestamp for hooks without one.
    pub fn ingest<'a>(
        &mut self,
        run_id: &str,
        source: Source,
        raw: &'a Value,
        now_ms: i64,
    ) -> Outcome<'a> {
        if self.retired || run_id != self.run_id {
            return Outcome::Ignored;
        }
        let Some(envelope) = raw.as_object() else {
            return Outcome::Ignored;
        };
        let payload = envelope
            .get("data")
            .and_then(Value::as_object)
            .unwrap_or(envelope);
        let event_name = text(envelope.get("event"))
            .or_else(|| first_text(payload, &["hook_event_name", "hookEventName"]));
        let is_statusline = source == Source::Statusline || event_name.is_none();
        let source = if is_statusline {
            Source::Statusline
        } else {
            Source::Hook
        };
        let id = first_text(
            payload,
            &[
                "session_id",
                "sessionId",
                "conversationId",
                "conversation_id",
            ],
        );
        if id.is_some_and(|id| !valid_conversation_id(id)) {
            return Outcome::Ignored;
        }
        let agent_state = first_text(payload, &["agent_state"]);
        let confirms = event_name != Some("SessionEnd");
        if self.recovery == RecoveryState::AwaitingIdentity {
            let Some(id) = id.filter(|_| confirms) else {
                return Outcome::Ignored;
            };
            match &self.mode {
                LaunchMode::Resume(expected) if expected != id => {
                    let expected = expected.clone();
                    self.fail(RecoveryFailure::IdentityMismatch);
                    return Outcome::IdentityMismatch {
                        expected,
                        actual: id,
                    };
                }
                LaunchMode::Fork(parent) if parent == id => {
                    if is_statusline && agent_state == Some("idle") && !self.slash_sent {
                        self.slash_sent = true;
                        return Outcome::SendForkCommand;
                    }
                    return Outcome::Ignored;
                }
                LaunchMode::Fork(_) if !self.slash_sent => return Outcome::Ignored,
                _ => {}
            }
            self.recovery = RecoveryState::Confirmed;
        }
        // The child run can still receive late observations from the parent.
        if matches!(&self.mode, LaunchMode::Fork(parent) if Some(parent.as_str()) == id) {
            return Outcome::Ignored;
        }
        if !confirms && id.is_some() && id != self.conversation.as_deref() {
            return Outcome::Ignored;
        }

        let reported_permission = observe_permission(
            payload,
            is_statusline,
            self.permission,
            &mut self.observed_cycle_mode,
        );
        let permission_changed =
            reported_permission.filter(|permission| *permission != self.permission);
        let follows_native_auto = self.launch_permission == PermissionMode::Default
            && matches!(self.permission, PermissionMode::Default | PermissionMode::Auto)
            && matches!(self.bound_permission, None | Some(PermissionMode::Default));
        if let Some(permission) = permission_changed {
            self.permission = permission;
        }

        let identity = id.filter(|_| confirms).and_then(|conversation_id| {
            let model = payload.get("model");
            let identity = Identity {
                conversation_id,
                cwd: first_text(payload, &["cwd"]),
                model: text(model).or_else(|| text(model.and_then(|model| model.get("id")))),
                permission: reported_permission.map(|permission| {
                    // Preserve native defaults on restore when Auto was only observed.
                    if permission == PermissionMode::Auto && follows_native_auto {
                        PermissionMode::Default
                    } else {
                        permission
                    }
                }),
            };
            let lifecycle = !is_statusline
                && match event_name {
                    Some("PostToolUse" | "PostToolUseFailure") => false,
                    Some("PreToolUse") => self.work_status != WorkStatus::Running,
                    _ => true,
                };
            let changed = self.bind_identity(&identity);
            // A SessionStart may have confirmed the model before the first
            // statusline supplies its window. Persist that evidence once.
            let window = (is_statusline && identity.model.is_some()
                && raw["matouAgyTransport"] == crate::antigravity_launch::endpoint_hash(crate::antigravity_launch::OFFICIAL))
                .then(|| {
                    payload
                        .get("context_window")?
                        .get("context_window_size")?
                        .as_u64()
                })
                .flatten();
            let new_window = window.is_some() && window != self.status_window;
            if new_window {
                self.status_window = window;
            }
            (changed || lifecycle || new_window).then_some(identity)
        });

        let previous_state = self.last_agent_state.as_deref();
        let hook_notification = if event_name == Some("Notification") {
            HookNotification::parse(payload)
        } else {
            None
        };
        let notification = notification(
            payload,
            event_name,
            previous_state,
            hook_notification.as_ref(),
        );
        let stopped_with_error = stop_error(payload);
        let work_status = if is_statusline {
            let work_status = match agent_state.filter(|state| Some(*state) != previous_state) {
                Some("initializing" | "authenticating") if previous_state.is_none() => {
                    Some(WorkStatus::Starting)
                }
                Some("working") => {
                    self.error_latched = false;
                    Some(WorkStatus::Running)
                }
                Some("tool_use") => Some(WorkStatus::NeedsInput),
                Some("idle") if !self.error_latched => Some(WorkStatus::Idle),
                _ => None,
            };
            if let Some(state) = agent_state {
                self.last_agent_state = Some(state.to_owned());
            }
            work_status
        } else {
            match event_name {
                Some("PreInvocation" | "PreToolUse") => {
                    self.error_latched = false;
                    Some(WorkStatus::Running)
                }
                Some("Stop") => {
                    self.error_latched = stopped_with_error;
                    Some(if stopped_with_error {
                        WorkStatus::Error
                    } else {
                        WorkStatus::Idle
                    })
                }
                Some("Notification")
                    if !self.error_latched
                        && hook_notification.is_some_and(|notice| notice.is_interaction) =>
                {
                    Some(WorkStatus::NeedsInput)
                }
                _ => None,
            }
        };
        if let Some(status) = work_status {
            self.work_status = status;
        }
        if !is_statusline && id.is_some() {
            self.observed_prompt |=
                matches!(event_name, Some("PreInvocation" | "UserPromptSubmit"));
            self.observed_stop |= event_name == Some("Stop");
        }
        let occurred_at = envelope
            .get("timestamp")
            .and_then(Value::as_f64)
            .or_else(|| payload.get("timestamp").and_then(Value::as_f64))
            .unwrap_or(now_ms as f64);
        Outcome::Observed(Update {
            event_name,
            source,
            payload,
            identity,
            work_status,
            permission_changed,
            notification,
            semantic_events: if is_statusline {
                Vec::new()
            } else {
                semantic_events(payload, event_name, occurred_at)
            },
            transcript_path: (!is_statusline)
                .then(|| first_text(payload, &["transcriptPath"]))
                .flatten(),
            title_candidate: (!is_statusline && event_name == Some("Stop"))
                .then(|| self.conversation.clone())
                .flatten(),
        })
    }

    fn bind_identity(&mut self, identity: &Identity<'_>) -> bool {
        let mut changed = self.conversation.as_deref() != Some(identity.conversation_id);
        if changed {
            self.inherited_fork =
                self.conversation.is_none() && matches!(self.mode, LaunchMode::Fork(_));
            self.conversation = Some(identity.conversation_id.to_owned());
            self.observed_prompt = false;
            self.observed_stop = false;
            self.bound_cwd = None;
            self.bound_model = None;
            self.status_window = None;
            self.bound_permission = None;
        }
        for (reported, bound) in [
            (identity.cwd, &mut self.bound_cwd),
            (identity.model, &mut self.bound_model),
        ] {
            if let Some(reported) = reported.filter(|value| Some(*value) != bound.as_deref()) {
                *bound = Some(reported.to_owned());
                changed = true;
            }
        }
        if let Some(permission) = identity
            .permission
            .filter(|permission| Some(*permission) != self.bound_permission)
        {
            self.bound_permission = Some(permission);
            changed = true;
        }
        changed
    }
}

fn text(value: Option<&Value>) -> Option<&str> {
    let value = value?.as_str()?.trim_matches(js_whitespace);
    (!value.is_empty()).then_some(value)
}

fn first_text<'a>(payload: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| text(payload.get(*key)))
}

fn reported_mode(mode: &str) -> Option<PermissionMode> {
    Some(match mode {
        "default" | "ask" => PermissionMode::Ask,
        "auto" => PermissionMode::Auto,
        "accept-edits" | "acceptEdits" => PermissionMode::AcceptEdits,
        "plan" | "planmode" => PermissionMode::Plan,
        "bypassPermissions" | "bypass-permissions" | "bypass" => PermissionMode::BypassPermissions,
        _ => return None,
    })
}

pub(crate) fn observe_permission(
    payload: &Map<String, Value>,
    is_statusline: bool,
    current: PermissionMode,
    observed_cycle_mode: &mut bool,
) -> Option<PermissionMode> {
    const CYCLE_KEYS: &[&str] = &["cycle_mode", "cycleMode"];
    let explicit =
        first_text(payload, &["permission_mode", "permissionMode"]).and_then(reported_mode);
    let reported = match first_text(payload, CYCLE_KEYS) {
        Some("default") => explicit.or(Some(PermissionMode::Ask)),
        Some(cycle) => reported_mode(cycle),
        None => explicit.or_else(|| {
            let default_cycle = match CYCLE_KEYS.iter().find_map(|key| payload.get(*key)) {
                Some(value) => value.is_null() || value.is_string(),
                None => {
                    *observed_cycle_mode
                        && ["model", "context_window", "agent_state"]
                            .iter()
                            .any(|key| payload.contains_key(*key))
                }
            };
            (is_statusline && default_cycle).then_some(PermissionMode::Ask)
        }),
    }?;
    *observed_cycle_mode |= is_statusline;
    // Cycle mode can change independently of these launch-time permissions.
    Some(match current {
        PermissionMode::Turbo | PermissionMode::BypassPermissions => current,
        _ => reported,
    })
}

fn stop_error(payload: &Map<String, Value>) -> bool {
    first_text(payload, &["terminationReason"]) == Some("ERROR")
        || text(payload.get("error")).is_some()
}

fn semantic_events(
    payload: &Map<String, Value>,
    event_name: Option<&str>,
    occurred_at: f64,
) -> Vec<SemanticEvent> {
    let event = |kind, provider_event_id, payload| SemanticEvent {
        kind,
        provider_event_id,
        occurred_at,
        payload,
    };
    match event_name {
        Some("PreToolUse" | "PostToolUse") => {
            let call = payload.get("toolCall");
            let Some(id) = text(call.and_then(|call| call.get("id")))
                .or_else(|| text(payload.get("toolUseId")))
            else {
                return Vec::new();
            };
            let Some(name) = text(call.and_then(|call| call.get("name")))
                .or_else(|| text(payload.get("toolName")))
            else {
                return Vec::new();
            };
            let args = call
                .and_then(|call| call.get("args"))
                .and_then(Value::as_object)
                .or_else(|| payload.get("toolInput").and_then(Value::as_object));
            let finished = event_name == Some("PostToolUse");
            let kind = if finished {
                "agent.tool-finished"
            } else {
                "agent.tool-started"
            };
            let mut tool = json!({"toolName": name, "input": args.cloned().unwrap_or_default()});
            if let Some(error) = payload.get("error").filter(|_| finished) {
                tool["error"] = error.clone();
            }
            let mut events = vec![event(kind, Some(id.to_owned()), tool)];
            if finished
                && matches!(
                    name,
                    "write_file"
                        | "edit_file"
                        | "replace_file_content"
                        | "multi_replace_file_content"
                )
                && let Some(path) = args
                    .and_then(|args| first_text(args, &["Path", "TargetFile", "file_path", "path"]))
            {
                events.push(event(
                    "file.changed",
                    Some(format!("{id}:file:{path}")),
                    json!({"path": path, "toolName": name}),
                ));
            }
            events
        }
        Some("Stop") => {
            let terminal = if stop_error(payload) {
                "error"
            } else {
                "waiting"
            };
            let mut details = json!({"terminalState": terminal});
            for key in ["terminationReason", "error"] {
                if let Some(value) = text(payload.get(key)) {
                    details[key] = json!(value);
                }
            }
            let id = text(payload.get("conversationId"))
                .map(str::to_owned)
                .or_else(|| fallback_id(payload));
            vec![event(
                "agent.message",
                id.map(|id| format!("stop:{id}")),
                details,
            )]
        }
        _ => Vec::new(),
    }
}

#[cfg(unix)]
fn fallback_id(payload: &Map<String, Value>) -> Option<String> {
    use sha2::{Digest, Sha256};
    let mut canonical = Value::Object(payload.clone());
    canonical.sort_all_objects();
    Some(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&canonical).ok()?)
    ))
}

#[cfg(not(unix))]
fn fallback_id(_payload: &Map<String, Value>) -> Option<String> {
    None
}

fn notification(
    payload: &Map<String, Value>,
    event_name: Option<&str>,
    previous_state: Option<&str>,
    hook_notification: Option<&HookNotification<'_>>,
) -> Option<Notification> {
    let path = first_text(payload, &["cwd"]).unwrap_or_default();
    let project = path.rsplit(['/', '\\']).find(|part| !part.is_empty());
    let notice = |event_type, subtitle, body: &str, limit, cooldown_key| Notification {
        event_type,
        title: "Antigravity",
        subtitle,
        body: compact(body, limit),
        sound: true,
        cooldown_key,
    };
    match event_name {
        Some("Stop") if stop_error(payload) => Some(notice(
            "error",
            project
                .map(|name| format!("Error in {name}"))
                .unwrap_or_else(|| "Error".into()),
            text(payload.get("error")).unwrap_or("Antigravity session encountered an error"),
            200,
            "Stop",
        )),
        Some("Stop") if first_text(payload, &["terminationReason"]) == Some("USER_CANCELED") => {
            None
        }
        Some("Stop") => {
            let fallback = project
                .map(|name| format!("Antigravity session completed in {name}"))
                .unwrap_or_else(|| "Antigravity session completed".into());
            Some(notice(
                "completed",
                project
                    .map(|name| format!("Completed in {name}"))
                    .unwrap_or_else(|| "Completed".into()),
                first_text(
                    payload,
                    &["last_assistant_message", "lastAssistantMessage", "result"],
                )
                .unwrap_or(&fallback),
                200,
                "Stop",
            ))
        }
        Some("PermissionRequest") => {
            let tool = first_text(payload, &["tool_name", "toolName"]).unwrap_or("operation");
            let detail = first_text(payload, &["message", "description"]).or_else(|| {
                [
                    ("tool_input", "command"),
                    ("tool_input", "file_path"),
                    ("toolInput", "command"),
                    ("toolInput", "filePath"),
                ]
                .into_iter()
                .find_map(|(outer, inner)| {
                    text(payload.get(outer).and_then(|input| input.get(inner)))
                })
            });
            let body = detail
                .map(|detail| format!("{tool}: {detail}"))
                .unwrap_or_else(|| format!("{tool} requires approval"));
            Some(notice(
                "permission",
                "Permission".into(),
                &body,
                180,
                "Notification",
            ))
        }
        Some("Notification") => {
            let notification = hook_notification?;
            let (kind, subtitle) = notification.kind.labels();
            Some(notice(
                kind,
                subtitle.into(),
                &notification.body("Antigravity"),
                180,
                "Notification",
            ))
        }
        None if previous_state != Some("tool_use")
            && first_text(payload, &["agent_state", "agentState"]) == Some("tool_use") =>
        {
            Some(notice(
                "permission",
                "Permission".into(),
                "Antigravity requires approval",
                180,
                "Notification",
            ))
        }
        _ => None,
    }
}

pub(crate) fn compact(value: &str, limit: usize) -> String {
    let flat = value
        .split(js_whitespace)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if flat.encode_utf16().count() <= limit {
        return flat;
    }
    let mut units = 0;
    let mut result: String = flat
        .chars()
        .take_while(|character| {
            units += character.len_utf16();
            units < limit
        })
        .collect();
    result.push('…');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_hooks_use_explicit_types_and_preserve_custom_notices() {
        let mut run = Run::new("run", LaunchMode::Fresh, PermissionMode::Default);
        let stop = json!({"hookEventName": "Stop"});
        for (payload, notice, status) in [
            (json!({"notification_type": " IDLE_PROMPT "}), None, None),
            (json!({"notificationType": " Auth_Success "}), None, None),
            (
                json!({"message": " Claude is waiting for your input "}),
                None,
                None,
            ),
            (
                json!({"notificationType": "Permission_Prompt", "message": ""}),
                Some(("permission", "Permission", "Antigravity requires approval")),
                Some(WorkStatus::NeedsInput),
            ),
            (
                json!({"notification_type": "elicitation_dialog", "message": "请选择一个选项"}),
                Some(("waiting", "Waiting", "请选择一个选项")),
                Some(WorkStatus::NeedsInput),
            ),
            (
                json!({"notification_type": "elicitation_dialog"}),
                Some(("waiting", "Waiting", "Antigravity needs your input")),
                Some(WorkStatus::NeedsInput),
            ),
            (
                json!({"notification_type": "custom", "message": "Claude is waiting for your input"}),
                Some(("waiting", "Waiting", "Claude is waiting for your input")),
                None,
            ),
            (
                json!({"notification_type": 123, "notification": {"message": "Awaiting"}}),
                Some(("waiting", "Waiting", "Awaiting")),
                None,
            ),
        ] {
            run.ingest("run", Source::Hook, &stop, 1);
            assert_eq!(run.work_status(), WorkStatus::Idle);
            let raw = json!({"event": "Notification", "data": payload});
            let Outcome::Observed(update) = run.ingest("run", Source::Hook, &raw, 2) else {
                panic!("expected a hook observation for {raw}");
            };
            assert_eq!(update.work_status, status, "{raw}");
            assert_eq!(
                update.notification.as_ref().map(|notice| (
                    notice.event_type,
                    notice.subtitle.as_str(),
                    notice.body.as_str(),
                )),
                notice,
                "{raw}"
            );
            assert_eq!(run.work_status(), status.unwrap_or(WorkStatus::Idle));
        }
    }
}
