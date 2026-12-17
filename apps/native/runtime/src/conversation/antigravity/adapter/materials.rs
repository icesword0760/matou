use super::*;
use crate::protocol::OperationOutcome;
use agent_client_protocol::v1::schema::{AuthMethod, AuthenticateRequest, ImageContent};
use serde_json::Value;

/// The ACP image flag describes transport only. Only bind a receiver when
/// this launch already uses an explicit API key provider. Never change an
/// interactive login, copy a key into a protocol message, or follow a model URL.
pub(super) fn gemini_receiver(launch: &AcpAgentConfig, catalog: Option<&std::path::Path>) -> Option<String> {
    let root = catalog?;
    let env = launch.environment();
    let get = |name: &str| env.iter().find(|(k, _)| if cfg!(windows) {
        k.eq_ignore_ascii_case(name)
    } else {
        k.as_str() == name
    }).map(|(_, v)| v.as_str());
    if get("GEMINI_API_KEY")?.trim().is_empty()
        || root != std::path::Path::new(get("HOME")?).join(".gemini/antigravity-cli")
        || launch.arguments().iter().any(|v| matches!(v.as_str(), "--app-data-dir" | "--settings" | "--agent"))
    {
        return None;
    }
    let settings: Value = serde_json::from_slice(&std::fs::read(root.join("settings.json")).ok()?).ok()?;
    if settings["modelProvider"] != "gemini" || !settings["customModelsConfig"].is_null() {
        return None;
    }
    super::super::gemini_endpoint(get("GOOGLE_GEMINI_BASE_URL"))
}

pub(super) async fn confirm_receiver(
    connection: &ConnectionTo<Agent>,
    initialized: &InitializeResponse,
    endpoint: Option<String>,
) -> Option<String> {
    let endpoint = endpoint?;
    if !initialized.agent_capabilities.prompt_capabilities.image
        || initialized.agent_info.as_ref()?.name != "Antigravity ACP Server"
        || !initialized.auth_methods.iter().any(|m| {
            matches!(m, AuthMethod::Agent(_)) && m.id().0.as_ref() == "gemini-api-key"
        })
    {
        return None;
    }
    // The client process confirms the selected method using its own inherited
    // environment. This local handshake does not create a session or a prompt.
    let request = AuthenticateRequest::new("gemini-api-key");
    tokio::time::timeout(Duration::from_secs(2), connection.send_request(request).block_task())
        .await.ok()?.ok()?;
    Some(endpoint)
}

// The callback belongs to exactly one SDK request. Retain no user data here.
pub(super) struct MaterialTicket {
    op: String,
    unclaimed: AtomicBool,
    result: OnceLock<OperationOutcome>,
}

impl ConnectionThread {
    pub(super) fn cancel_unclaimed_material(&self) {
        if let Some(t) = &self.material
            && t.unclaimed.swap(false, Ordering::AcqRel)
        {
            let _ = t.result.set(OperationOutcome::Rejected);
        }
    }
}

pub(super) struct MaterialPrompt {
    ticket: Arc<MaterialTicket>,
    session: String,
    requests_seen: u64,
    grant_is_current: Box<dyn Fn() -> bool + Send>,
    blocks: Vec<ContentBlock>,
    display: String,
    positions: Option<Vec<(String, usize)>>,
}

fn unavailable() -> AdapterError {
    AdapterError::unsupported("ACP materials")
}

impl AntigravityAdapter {
    pub(super) fn send_materials(
        &mut self,
        op: &CheckedOperation,
    ) -> Result<DispatchAck, AdapterError> {
        let session = self.session.as_ref().ok_or_else(unavailable)?;
        let worker = self.worker.as_ref().ok_or_else(unavailable)?;
        op.check_connection(&session.meta)?;
        if !self.supports_materials()
            || (op.has_image() && !worker.images)
            || (!op.has_image() && self.workspace_input().is_none())
            || !session.is_opened()
            || session.has_active_operations()
            || self.interactions.has_pending()
            || self.cancel.is_some()
            || worker.material.as_ref().is_some_and(|t| t.op == op.op_id())
            || matches!(
                self.config_status(),
                Some((_, _, ConfigOutcome::Pending | ConfigOutcome::Unknown))
            )
        {
            return Err(unavailable());
        }
        // Bracket materialization so a replacement cannot authorize blocks
        // prepared from a different snapshot.
        op.check_material_scope(&self.material_scope())?;
        let authorized = op.material_grant_check()?;
        let revoked = session.revoked.clone();
        let grant_is_current = move || !revoked.load(Ordering::Acquire) && authorized();
        let raw = op.material_blocks(&session.meta)?;
        let positions = op.image_positions(&raw);
        let (blocks, display) = content(raw)?;
        if !grant_is_current() {
            return Err(unavailable());
        }
        let ticket = Arc::new(MaterialTicket {
            op: op.op_id().to_owned(),
            unclaimed: AtomicBool::new(true),
            result: OnceLock::new(),
        });
        self.queue(BridgeCommand::Materials(MaterialPrompt {
            ticket: ticket.clone(),
            session: session.id().to_owned(),
            requests_seen: worker.requests_seen,
            grant_is_current: Box::new(grant_is_current),
            blocks,
            display,
            positions,
        }))
        .map_err(|_| unavailable())?;
        self.worker.as_mut().expect("connected").material = Some(ticket);
        self.session.as_mut().expect("connected").prompt_pending = true;
        // Only the matching NativeMaterials ack(false) enters asynchronous readback.
        Ok(op.ack(false, None))
    }

    pub(crate) fn material_result(&self, op: &CheckedOperation) -> Option<OperationOutcome> {
        let live = &self.session.as_ref()?.meta;
        op.check_target(live, "owner", &CheckedAction::NativeMaterials)
            .ok()?;
        let ticket = self.worker.as_ref()?.material.as_ref()?;
        if ticket.op != op.op_id() || live.generation != self.spec.generation {
            return None;
        }
        ticket.result.get().copied().or_else(|| {
            self.terminal_error
                .as_ref()
                .map(|_| OperationOutcome::Unknown)
        })
    }
}

fn content(value: Value) -> Result<(Vec<ContentBlock>, String), AdapterError> {
    let Value::Array(items) = value else {
        return Err(unavailable());
    };
    let mut blocks = Vec::with_capacity(items.len());
    let mut display = String::new();
    let mut has_image = false;
    let mut has_text = false;
    for item in items {
        let Value::Object(mut fields) = item else {
            return Err(unavailable());
        };
        match fields.remove("type").as_ref().and_then(Value::as_str) {
            Some("text") if fields.len() == 1 => {
                let Some(Value::String(text)) = fields.remove("text") else {
                    return Err(unavailable());
                };
                // An image may precede the first text. Never send a possible
                // slash command through this literal prompt path.
                if text.is_empty() || !has_text && text.trim_start().starts_with('/') {
                    return Err(unavailable());
                }
                has_text |= !text.trim().is_empty();
                let text = super::quote_goal(text);
                display.push_str(&text);
                blocks.push(ContentBlock::Text(TextContent::new(text)));
            }
            Some("image") if fields.len() == 2 => {
                let (Some(Value::String(data)), Some(Value::String(mime))) =
                    (fields.remove("data"), fields.remove("mimeType"))
                else {
                    return Err(unavailable());
                };
                // Write::blocks already decoded, bounded and validated the actual raster.
                if data.is_empty()
                    || !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp")
                {
                    return Err(unavailable());
                }
                has_image = true;
                display.push_str("[图片]");
                blocks.push(ContentBlock::Image(ImageContent::new(data, mime)));
            }
            _ => return Err(unavailable()),
        }
    }
    if !has_image && !has_text {
        return Err(unavailable());
    }
    Ok((blocks, display))
}

impl MaterialPrompt {
    pub(super) fn publish(
        self,
        connection: &ConnectionTo<Agent>,
        id: Option<&str>,
        requests: u64,
        events: &Sender<WireEvent>,
    ) -> Result<(), AdapterError> {
        let ticket = self.ticket;
        let request = PromptRequest::new(self.session.clone(), self.blocks)
            .to_untyped_message()
            .map_err(worker_gone)?;
        let prepared = connection.prepare_request(request);
        let output = events.clone();
        if id != Some(&self.session)
            || self.requests_seen != requests
            || !ticket.unclaimed.swap(false, Ordering::AcqRel)
            || !(self.grant_is_current)()
        {
            let _ = ticket.result.set(OperationOutcome::Rejected);
            return events.send(WireEvent::MaterialNotSent).map_err(worker_gone);
        }
        prepared
            .on_receiving_result(async move |result: Result<Value, AcpError>| {
                let reason = prompt_result(result, &self.session);
                // A cancelled/refused turn still reached the agent. Transport failures
                // and errors after publication never prove zero delivery.
                let _ = ticket.result.set(if reason.is_ok() {
                    OperationOutcome::Accepted
                } else {
                    OperationOutcome::Unknown
                });
                let _ = output.send(WireEvent::PromptFinished(reason));
                Ok(())
            })
            .map_err(worker_gone)?;
        events
            .send(WireEvent::PromptStarted(self.display, self.positions))
            .map_err(worker_gone)
    }
}
