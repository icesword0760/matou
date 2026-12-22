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

    // Take the reply boundary inside SDK dispatch so later updates cannot be
    // mistaken for replay, even if the peer sends them in the same pipe write.
    connection
        .prepare_request(request)
        .on_receiving_result(async move |result| {
            let opened = result
                .map_err(|error| failure(error_code, error, false))
                .and_then(|response| check_session_response(kind, session_id, response));
            if let Ok(session) = &opened {
                mark_opened(session);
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
    if opened.kind == OpenKind::New
        && let Some((want_model, want_effort)) = initial_selection
    {
        if let Some(target_model) = want_model.as_deref()
            && opened
                .settings
                .as_ref()
                .is_some_and(|s| s.model.current != target_model && s.model.values.iter().any(|v| v == target_model))
        {
            apply_initial_option(connection, &mut opened, "model", target_model, timeout).await;
        }
        if let Some(target_effort) = want_effort.as_deref()
            && opened.settings.as_ref().and_then(|s| s.effort.as_ref()).is_some_and(|e| {
                e.current != target_effort && e.values.iter().any(|v| v == target_effort)
            })
        {
            apply_initial_option(connection, &mut opened, "thought_level", target_effort, timeout).await;
        }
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
    if let Ok(Ok(Some(reply))) = tokio::time::timeout(timeout, rx).await
        && let Some(parsed) = super::config::Settings::parse(&reply)
    {
        opened.facts.model = Some(parsed.model.current.clone());
        opened.facts.effort = parsed.effort.as_ref().map(|e| e.current.clone());
        opened.settings = Some(parsed);
    }
}

fn check_session_response(
    kind: OpenKind,
    requested_id: Option<String>,
    response: Value,
) -> Result<OpenedSession, AdapterError> {
    let facts = crate::conversation::restore::RestoreFacts::ag(&response);
    let mode_selectable = super::config::mode_selectable(&response);
    let auto_available = mode_selectable
        && response["modes"]["availableModes"]
            .as_array()
            .is_some_and(|entries| entries.iter().filter(|item| item["id"] == "auto").count() == 1)
        && response["configOptions"].as_array().is_some_and(|options| {
            options.iter().any(|entry| {
                entry["id"] == "mode"
                    && entry["options"]
                        .as_array()
                        .is_some_and(|items| items.iter().any(|item| item["value"] == "auto"))
            })
        });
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
        revoked: Default::default(),
        settings,
    })
}
