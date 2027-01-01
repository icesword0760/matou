use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use agent_client_protocol::{
    Agent, JsonRpcMessage, UntypedMessage,
    v1::{
        ConnectionTo,
        schema::{
            AgentCapabilities, LoadSessionRequest, LoadSessionResponse, NewSessionRequest,
            NewSessionResponse, ResumeSessionRequest, ResumeSessionResponse, SessionId,
            SetSessionConfigOptionRequest,
        },
    },
};
use serde_json::Value;
use tokio::sync::oneshot;

use crate::conversation::AdapterError;

use super::adapter::failure;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OpenKind {
    New,
    Load,
    Resume,
}

pub(super) struct OpenedSession {
    pub facts: crate::conversation::restore::RestoreFacts,
    pub id: String,
    pub kind: OpenKind,
    pub revoked: Arc<AtomicBool>,
    pub mode_selectable: bool,
    pub auto_available: bool,
    pub available_modes: Vec<String>,
    pub settings: Option<super::config::Settings>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AcpDiagnostic {
    pub method: String,
    pub params: Value,
}

impl From<UntypedMessage> for AcpDiagnostic {
    fn from(message: UntypedMessage) -> Self {
        let (method, params) = message.into_parts();
        Self { method, params }
    }
}

pub(super) async fn open_session(
    connection: &ConnectionTo<Agent>,
    capabilities: &AgentCapabilities,
    cwd: PathBuf,
    session_id: Option<String>,
    initial_selection: Option<(Option<String>, Option<String>)>,
    initial_mode: Option<String>,
    bypass_permissions: bool,
    initial_mode_expected: &std::sync::Mutex<super::adapter::InitialModeExpectation>,
    timeout: Duration,
    mark_opened: impl FnOnce(&OpenedSession) + Send + 'static,
) -> Result<OpenedSession, AdapterError> {
    let (request, kind) = match &session_id {
        None => (
            NewSessionRequest::new(cwd).to_untyped_message(),
            OpenKind::New,
        ),
        Some(id) if capabilities.session_capabilities.resume.is_some() => (
            ResumeSessionRequest::new(SessionId::new(id.clone()), cwd).to_untyped_message(),
            OpenKind::Resume,
        ),
        Some(id) if capabilities.load_session => (
            LoadSessionRequest::new(SessionId::new(id.clone()), cwd).to_untyped_message(),
            OpenKind::Load,
        ),
        Some(_) => {
            return Err(failure(
                "recovery_failed",
                "ACP agent exposes neither session/resume nor session/load",
                false,
            ));
        }
    };
    let recovery = kind != OpenKind::New;
    let error_code = if recovery {
        "recovery_failed"
    } else {
        "session_failed"
    };
    let request = request.map_err(|error| failure(error_code, error, false))?;
    let (send, receive) = oneshot::channel();

    let mark_opened = Arc::new(std::sync::Mutex::new(Some(mark_opened)));
    let mark_on_reply = Arc::clone(&mark_opened);

    // Take the reply boundary inside SDK dispatch so later updates cannot be
    // mistaken for replay, even if the peer sends them in the same pipe write.
    // For sessions with initial options, defer marking opened until initial
    // model/effort/mode setup finishes so those config_option_update
    // notifications do not revoke the newly opened session.
    let should_apply_mode = !bypass_permissions && initial_mode.is_some();
    let defer_mark = (kind == OpenKind::New && initial_selection.is_some()) || should_apply_mode;
    connection
        .prepare_request(request)
        .on_receiving_result(async move |result| {
            let opened = result
                .map_err(|error| failure(error_code, error, false))
                .and_then(|response| {
                    check_session_response(kind, session_id, response, bypass_permissions)
                });
            if !defer_mark
                && let Ok(session) = &opened
                && let Some(callback) = mark_on_reply.lock().unwrap().take()
            {
                callback(session);
            }
            let _ = send.send(opened);
            Ok(())
        })
        .map_err(|error| failure(error_code, error, true))?;

    let mut opened = tokio::time::timeout(timeout, receive)
        .await
        .map_err(|_| {
            failure(
                if recovery {
                    "recovery_failed"
                } else {
                    "session_timeout"
                },
                "ACP session response timed out",
                true,
            )
        })?
        .map_err(|_| failure(error_code, "ACP session response was lost", true))??;
    if opened.kind == OpenKind::New {
        if let Some((want_model, want_effort)) = initial_selection {
            if let Some(target_model) = want_model.as_deref()
                && opened.settings.as_ref().is_some_and(|s| {
                    s.model.current != target_model
                        && s.model.values.iter().any(|v| v == target_model)
                })
            {
                apply_initial_option(connection, &mut opened, "model", target_model, timeout).await;
            }
            if let Some(target_effort) = want_effort.as_deref()
                && opened
                    .settings
                    .as_ref()
                    .and_then(|s| s.effort.as_ref())
                    .is_some_and(|e| {
                        e.current != target_effort && e.values.iter().any(|v| v == target_effort)
                    })
            {
                apply_initial_option(
                    connection,
                    &mut opened,
                    "thought_level",
                    target_effort,
                    timeout,
                )
                .await;
            }
        }
    }
    if !bypass_permissions
        && let Some(target_mode) = initial_mode.as_deref()
        && opened.mode_selectable
        && opened.available_modes.iter().any(|m| m == target_mode)
        && opened
            .facts
            .permission
            .and_then(|p| p.permission_mode_id(crate::conversation::ProviderId::Antigravity))
            != Some(target_mode)
    {
        if let Ok(mut guard) = initial_mode_expected.lock() {
            guard.arm(target_mode);
        }
        apply_initial_option(connection, &mut opened, "mode", target_mode, timeout).await;
    }
    if let Some(callback) = mark_opened.lock().unwrap().take() {
        callback(&opened);
    }
    Ok(opened)
}

async fn apply_initial_option(
    connection: &ConnectionTo<Agent>,
    opened: &mut OpenedSession,
    option_id: &str,
    value: &str,
    timeout: Duration,
) {
    let Ok(request) =
        SetSessionConfigOptionRequest::new(opened.id.clone(), option_id.to_owned(), value)
            .to_untyped_message()
    else {
        return;
    };
    let (tx, rx) = oneshot::channel();
    if connection
        .prepare_request(request)
        .on_receiving_result(async move |result| {
            let _ = tx.send(result.ok());
            Ok(())
        })
        .is_err()
    {
        return;
    }
    if let Ok(Ok(Some(reply))) = tokio::time::timeout(timeout, rx).await {
        if let Some(parsed) = super::config::Settings::parse(&reply) {
            opened.facts.model = Some(parsed.model.current.clone());
            opened.facts.effort = parsed.effort.as_ref().map(|e| e.current.clone());
            opened.settings = Some(parsed);
        }
        if option_id == "mode"
            && let Some(mode) = super::config::confirmed_mode(&reply, false)
        {
            use crate::protocol::{AgMode, PermissionFact};
            opened.facts.permission = match mode {
                "auto" => Some(PermissionFact::Antigravity(AgMode::Auto)),
                "accept-edits" => Some(PermissionFact::Antigravity(AgMode::AcceptEdits)),
                "plan" => Some(PermissionFact::Antigravity(AgMode::Plan)),
                "default" => Some(PermissionFact::Antigravity(AgMode::Default)),
                _ => opened.facts.permission,
            };
        }
    }
}

fn check_session_response(
    kind: OpenKind,
    requested_id: Option<String>,
    response: Value,
    bypass_permissions: bool,
) -> Result<OpenedSession, AdapterError> {
    let mut facts = crate::conversation::restore::RestoreFacts::ag(&response);
    if bypass_permissions {
        facts.permission = Some(crate::protocol::PermissionFact::Antigravity(
            crate::protocol::AgMode::BypassPermissions,
        ));
    }
    let mode_selectable = super::config::mode_selectable(&response);
    let available_modes = if mode_selectable {
        super::config::available_modes(&response)
    } else {
        Vec::new()
    };
    let auto_available = available_modes.iter().any(|m| m == "auto");
    let settings = super::config::Settings::parse(&response);
    if let Some(id) = requested_id {
        // Standard ACP replies omit sessionId. Check it if a vendor includes it.
        if let Some(reported) = response.get("sessionId")
            && reported.as_str() != Some(id.as_str())
        {
            return Err(failure(
                "recovery_failed",
                "ACP replied with a different session ID",
                false,
            ));
        }
        match kind {
            OpenKind::Resume => {
                serde_json::from_value::<ResumeSessionResponse>(response).map(|_| ())
            }
            OpenKind::Load => serde_json::from_value::<LoadSessionResponse>(response).map(|_| ()),
            OpenKind::New => unreachable!("new does not carry a requested session ID"),
        }
        .map_err(|error| failure("recovery_failed", error, false))?;
        return Ok(OpenedSession {
            id,
            facts,
            kind,
            mode_selectable,
            auto_available,
            available_modes,
            settings,
            revoked: Default::default(),
        });
    }
    let response = serde_json::from_value::<NewSessionResponse>(response)
        .map_err(|error| failure("invalid_session_id", error, false))?;
    if response.session_id.0.trim().is_empty() {
        return Err(failure(
            "invalid_session_id",
            "ACP returned an empty session ID",
            false,
        ));
    }
    Ok(OpenedSession {
        facts,
        id: response.session_id.0.to_string(),
        kind,
        mode_selectable,
        auto_available,
        available_modes,
        revoked: Default::default(),
        settings,
    })
}
