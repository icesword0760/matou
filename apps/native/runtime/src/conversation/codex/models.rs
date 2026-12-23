use super::*;
use crate::protocol::{ModelOptions, OperationOutcome};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Settings {
    pub(super) provider: Option<String>,
    pub(super) thread_model: Option<String>,
    // No value means the client didn't confirm the effective tier. An
    // explicit null on start/resume and "default" both mean standard speed.
    tier: Option<String>,
    pub(super) revision: u64,
    pub(super) grant_revision: u64,
    pub(super) account_revision: Uuid,
    pending: Option<SettingsRead>,
    choices: Vec<Choice>,
    current: Option<Current>,
    source: String,
    result: Option<(String, String, CheckedAction, OperationOutcome)>,
}

#[derive(Default)]
pub(super) struct ModelPages {
    pub(super) entries: Vec<Value>,
    cursors: HashSet<String>,
}

impl ModelPages {
    pub(super) fn append(&mut self, page: &Value) -> Result<Option<Value>, AdapterError> {
        for model in catalog_entries(page, "data")? {
            if model["hidden"] != true {
                field(model, "model")?;
            }
            // Keep hidden entries distinct from absent custom models.
            self.entries.push(model.clone());
        }
        match &page["nextCursor"] {
            Value::Null => Ok(None),
            Value::String(next) if self.cursors.insert(next.clone()) && self.cursors.len() < 32 => {
                Ok(Some(Value::String(next.clone())))
            }
            _ => Err(failure(
                "invalid_catalog",
                "Invalid model catalog pagination",
                false,
            )),
        }
    }
}

struct SettingsRead {
    id: RequestId,
    account: Uuid,
    deadline: Instant,
    pages: ModelPages,
    reading_thread: bool,
    provider: Option<String>,
}

struct Choice {
    model: String,
    efforts: Vec<String>,
    fast: bool,
    default: Option<String>,
}

struct Current {
    model: String,
    effort: Option<String>,
}

fn unavailable() -> AdapterError {
    AdapterError::unsupported("codex_settings")
}
fn token(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| {
            !s.is_empty()
                && !s.starts_with('/')
                && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        })
        .map(str::to_owned)
}

impl Settings {
    pub(super) fn read_pending(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.account == self.account_revision && Instant::now() < p.deadline)
    }

    pub(super) fn awaiting(&self, id: &RequestId) -> bool {
        self.pending.as_ref().is_some_and(|read| &read.id == id)
    }

    pub(super) fn invalidate(&mut self) {
        self.pending = None;
        self.revision += 1;
        self.current = None;
        self.result = None;
    }
    pub(super) fn observe_tier(&mut self, settings: &Value) {
        self.tier = match settings.get("serviceTier") {
            Some(Value::Null) => Some("default".into()),
            Some(value) => token(value),
            None => None,
        };
    }

    pub(super) fn account_changed(&mut self) {
        self.tier = None;
        self.account_revision = Uuid::new_v4();
        self.thread_model = None;
        self.choices.clear();
        self.invalidate();
    }
    fn install(&mut self, current: Current) {
        self.source = format!("codex:{}", Uuid::new_v4());
        self.current = Some(current);
    }
}

/// Candidate account facts only. Thread.modelProvider cannot certify an account.
/// Never retain the raw reply, email, display name or any credential.
pub struct AccountCandidate {
    pub user_id: String,
    pub workspace_id: String,
    pub backend_origin: String,
    pub routing_override: String,
    pub connection: EventMeta,
    revision: Uuid,
}

impl CodexAdapter {
    pub fn account_candidate_current(&self, c: &AccountCandidate) -> bool {
        self.terminal_error.is_none()
            && self.settings.account_revision == c.revision
            && self.live_meta().is_some_and(|m| {
                m.card_id == c.connection.card_id
                    && m.session_id == c.connection.session_id
                    && m.generation == c.connection.generation
                    && m.provider == c.connection.provider
            })
    }

    pub fn read_account_identity(&mut self) -> Result<Option<AccountCandidate>, AdapterError> {
        self.settings.account_revision = Uuid::new_v4();
        self.settings_ready()?;
        let revision = self.settings.account_revision;
        let id = RequestId::Text(format!("account:{}", Uuid::new_v4()));
        self.write(&CodexOutbound::Request {
            id: id.clone(),
            method: "account/read".into(),
            params: json!({"refreshToken":false}),
        })?;
        let reply = self
            .await_response(id, "account/read", self.control_timeout, "account_timeout")
            .map_err(|_| unavailable())?;
        self.settings_ready()?;
        if revision != self.settings.account_revision || reply["account"]["type"] != "chatgpt" {
            return Ok(None);
        }
        let routing = &reply["workspaceRouting"];
        let (Some(user_id), Some(workspace_id), Some(backend_origin), Some(routing_override)) = (
            token(&reply["userId"]),
            token(&routing["chatgptAccountId"]),
            token(&routing["backendOrigin"]),
            token(&routing["accountRoutingOverride"]),
        ) else {
            return Ok(None);
        };
        Ok(Some(AccountCandidate {
            user_id,
            workspace_id,
            backend_origin,
            routing_override,
            connection: self.live_meta().ok_or_else(unavailable)?,
            revision,
        }))
    }

    fn settings_ready(&mut self) -> Result<(), AdapterError> {
        self.thread()?;
        if self.terminal_error.is_some()
            || !self.drain_available()?
            || self.requests.has_pending()
            || self.start_unconfirmed
            || self.stream.root.is_some()
        {
            return Err(unavailable());
        }
        Ok(())
    }

    fn read_current(&mut self) -> Result<Current, AdapterError> {
        let id = self.thread()?.to_owned();
        let revision = self.settings.revision;
        let reply = self.rpc(
            "thread/read",
            json!({"threadId":id,"includeTurns":false}),
            self.control_timeout,
            "settings_timeout",
        )?;
        self.settings_ready()?;
        if revision != self.settings.revision {
            return Err(unavailable());
        }
        self.thread_settings(&reply)
    }

    fn thread_settings(&self, reply: &Value) -> Result<Current, AdapterError> {
        let t = &reply["thread"];
        if t["id"] != self.thread()?
            || t["status"]["type"] != "idle"
            || self.settings.provider.is_none()
            || t["modelProvider"].as_str() != self.settings.provider.as_deref()
        {
            return Err(unavailable());
        }
        Ok(Current {
            model: token(&t["model"]).ok_or_else(unavailable)?,
            effort: match t.get("reasoningEffort") {
                Some(Value::Null) => None,
                Some(value) => Some(token(value).ok_or_else(unavailable)?),
                None => return Err(unavailable()),
            },
        })
    }

    pub(super) fn refresh_settings(&mut self) -> Result<(), AdapterError> {
        self.settings.invalidate();
        self.models.clear();
        self.settings_ready()?;
        let revision = self.settings.revision;
        let entries = self.fetch_models()?;
        let current = self.read_current()?;
        if revision != self.settings.revision {
            return Err(unavailable());
        }
        self.install_settings(entries, current)
    }

    pub(super) fn start_settings_read(&mut self) -> Result<(), AdapterError> {
        self.settings_ready()?;
        if self.settings.read_pending() {
            return Ok(());
        }
        self.settings.invalidate();
        self.models.clear();
        let id = self.request("model/list", json!({}))?;
        self.settings.pending = Some(SettingsRead {
            id,
            account: self.settings.account_revision,
            deadline: Instant::now() + Duration::from_secs(20),
            pages: ModelPages::default(),
            reading_thread: false,
            provider: None,
        });
        Ok(())
    }

    // No synchronous RPC from the receive loop. A settings or account
    // invalidation cancels the entire read, including the final thread check.
    pub(super) fn settings_response(&mut self, result: Option<Value>) -> Result<(), AdapterError> {
        let mut read = self.settings.pending.take().ok_or_else(unavailable)?;
        let reply = result.ok_or_else(unavailable)?;
        if Instant::now() >= read.deadline
            || read.account != self.settings.account_revision
            || self.terminal_error.is_some()
            || self.start_unconfirmed
            || self.requests.has_pending()
            || self.stream.root.is_some()
        {
            return Err(unavailable());
        }
        if read.reading_thread {
            let current = self.thread_settings(&reply)?;
            // On startup a subscription can first return a fallback catalog
            // without the live model. Ask once for the thread's own provider.
            // A hidden model is never made selectable by this fallback.
            if read.provider.is_none()
                && self.subscription.is_some()
                && let Some(provider) = self.settings.provider.clone()
                && self.settings.thread_model.as_ref() == Some(&current.model)
                && !read
                    .pages
                    .entries
                    .iter()
                    .any(|m| m["model"] == current.model)
            {
                read.id = self.request(
                    "model/list",
                    json!({"modelProvider":provider,"includeHidden":true}),
                )?;
                read.provider = Some(provider);
                read.pages = ModelPages::default();
                read.reading_thread = false;
                self.settings.pending = Some(read);
                return Ok(());
            }
            return self.install_settings(read.pages.entries, current);
        }
        read.id = if let Some(cursor) = read.pages.append(&reply)? {
            let mut params = json!({"cursor":cursor});
            if let Some(provider) = &read.provider {
                params["modelProvider"] = json!(provider);
                params["includeHidden"] = json!(true);
            }
            self.request("model/list", params)?
        } else {
            read.reading_thread = true;
            self.request(
                "thread/read",
                json!({"threadId":self.thread()?, "includeTurns":false}),
            )?
        };
        self.settings.pending = Some(read);
        Ok(())
    }

    fn install_settings(
        &mut self,
        entries: Vec<Value>,
        current: Current,
    ) -> Result<(), AdapterError> {
        let mut choices = Vec::new();
        for entry in &entries {
            if entry["hidden"] != false {
                continue;
            }
            let model = token(&entry["model"]).ok_or_else(unavailable)?;
            if choices.iter().any(|c: &Choice| c.model == model) {
                return Err(unavailable());
            }
            let mut efforts = Vec::new();
            for item in entry["supportedReasoningEfforts"]
                .as_array()
                .ok_or_else(unavailable)?
            {
                let effort = token(&item["reasoningEffort"]).ok_or_else(unavailable)?;
                if efforts.contains(&effort) {
                    return Err(unavailable());
                }
                efforts.push(effort)
            }
            let default = token(&entry["defaultReasoningEffort"]).filter(|e| efforts.contains(e));
            choices.push(Choice {
                model,
                efforts,
                fast: entry["serviceTiers"]
                    .as_array()
                    .is_some_and(|tiers| tiers.iter().any(|tier| tier["id"] == "priority")),
                default,
            });
        }
        if !choices.iter().any(|c| c.model == current.model) {
            // A custom provider can use a model outside the built-in list.
            // Require the idle readback to confirm the launch model. A hidden
            // entry is not a missing entry, and no other choices are implied.
            let launch_model = self.settings.thread_model.as_ref().or(self.model.as_ref());
            if self.settings.provider.as_deref().is_none_or(|p| p.trim().eq_ignore_ascii_case("openai"))
                || launch_model != Some(&current.model)
                || self.model.as_ref().is_some_and(|m| m != &current.model)
                || entries.iter().any(|e| e["model"] == current.model)
            {
                return Err(unavailable());
            }
            choices = vec![Choice {
                model: current.model.clone(),
                efforts: Vec::new(),
                fast: false,
                default: None,
            }];
        }
        self.models = choices.iter().map(|c| c.model.clone()).collect();
        self.settings.choices = choices;
        self.settings.install(current);
        Ok(())
    }

    pub(super) fn options(&self, option: &str) -> Option<ModelOptions> {
        // Reading the last verified menu is safe during a turn. Writes still
        // require an idle stream in execute_checked and settings_ready.
        if self.terminal_error.is_some() || self.start_unconfirmed {
            return None;
        }
        let cur = self.settings.current.as_ref()?;
        let choice = self
            .settings
            .choices
            .iter()
            .find(|c| c.model == cur.model)?;
        let (current, values) = match option {
            "model" => (
                cur.model.clone(),
                self.settings
                    .choices
                    .iter()
                    .filter(|c| c.model == cur.model || c.default.is_some())
                    .map(|c| c.model.clone())
                    .collect(),
            ),
            // Only an explicit null reaches None. The string boundary uses ""
            // for Not set. It is never a choice and cannot be written back.
            "effort" => (
                cur.effort.clone().unwrap_or_default(),
                choice.efforts.clone(),
            ),
            "serviceTier" if choice.fast => (
                self.settings.tier.clone()?,
                vec!["default".into(), "priority".into()],
            ),
            _ => return None,
        };
        if values.is_empty() || (!current.is_empty() && !values.contains(&current)) {
            return None;
        }
        Some(ModelOptions {
            source: format!("{}:{option}", self.settings.source),
            option: option.into(),
            current,
            values,
        })
    }

    pub(super) fn apply_setting(
        &mut self,
        op: &CheckedOperation,
        live: &EventMeta,
        option: &str,
        value: &str,
    ) -> Result<DispatchAck, AdapterError> {
        use OperationOutcome::*;
        let choices = self.options(option).ok_or_else(unavailable)?;
        if choices.source != op.source()
            || choices.current == value
            || !choices.values.iter().any(|v| v == value)
        {
            return Err(unavailable());
        }
        let tier_only = option == "serviceTier";
        let (model, effort) = if tier_only {
            let current = self.settings.current.as_ref().ok_or_else(unavailable)?;
            (current.model.clone(), current.effort.clone())
        } else if option == "model" {
            let default = self
                .settings
                .choices
                .iter()
                .find(|c| c.model == value)
                .and_then(|c| c.default.clone())
                .ok_or_else(unavailable)?;
            (value.to_owned(), Some(default))
        } else {
            (
                self.settings
                    .current
                    .as_ref()
                    .ok_or_else(unavailable)?
                    .model
                    .clone(),
                Some(value.to_owned()),
            )
        };
        let previous = self.settings.current.take();
        self.settings.invalidate();
        let revision = self.settings.revision;
        self.settings.grant_revision += 1;
        let grants = self.settings.grant_revision;
        let turns = self.stream.turns_started;
        let permission = self.permission;
        let policy = if tier_only {
            self.approval.unchanged()
        } else {
            effort
                .as_deref()
                .and_then(|e| self.approval.model_choice(&model, e))
        };
        let account = self.settings.account_revision;
        let method = "thread/settings/update";
        let unknown = || failure(DELIVERY_UNKNOWN, "Codex setting unconfirmed", false);
        let changes = if tier_only {
            // Leave the model, effort and approval scope untouched.
            let tier = (value != "default").then_some(value);
            json!({"threadId":live.session_id,"serviceTier":tier})
        } else {
            json!({"threadId":live.session_id,"model":model,"effort":effort})
        };
        let id = self
            .request(method, changes)
            .map_err(|_| unknown())?;
        let native = Some(self.next_rpc.to_string());
        let reply = self.await_response(id, method, self.control_timeout, DELIVERY_UNKNOWN);
        let outcome = match reply {
            Err(e) if e.code == "rpc_rejected" => {
                // A definitive refusal leaves the verified setting intact unless
                // a concurrent notification revoked it. Rotate the menu source
                // so the failed request cannot be replayed with its old key.
                if revision == self.settings.revision && let Some(current) = previous {
                    self.settings.install(current);
                }
                Rejected
            }
            Ok(v) if v == json!({}) => {
                // Never let the legacy launch override silently undo this change on turn/start.
                if !tier_only {
                    self.model = None;
                }
                // `thread/settings/updated` has no RPC id and can arrive slightly after
                // the `{}` acknowledgement. When an approval baseline is active, drain
                // until that matching settings notice arrives so a trailing notification
                // in `poll()` cannot wipe `self.approval` after we return `Applied`.
                if policy.is_some() {
                    let fence_deadline =
                        Instant::now() + self.control_timeout.min(Duration::from_millis(500));
                    while self.settings.grant_revision == grants
                        && account == self.settings.account_revision
                        && !self.shutdown_signal.requested()
                    {
                        let remaining = fence_deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            break;
                        }
                        match self.read(self.shutdown_signal.wait_slice(remaining)?)? {
                            Some(frame) => self.route(frame)?,
                            None => continue,
                        }
                    }
                }
                let before = self.settings.revision;
                let mut read = self.read_current();
                // The notification may follow the ack and race the read. Repeat
                // only the metadata read once, never the settings write.
                if read.is_err()
                    && account == self.settings.account_revision
                    && before != self.settings.revision
                    && self.settings_ready().is_ok()
                {
                    read = self.read_current();
                }
                if let Ok(current) = read
                    && account == self.settings.account_revision
                {
                    let result = if current.model != model {
                        Mismatch
                    } else if tier_only {
                        // thread/read alone doesn't contain speed. Require
                        // a new settings receipt from this live thread.
                        match self.settings.tier.as_deref() {
                            None => Unknown,
                            _ if self.settings.grant_revision != grants + 1 => Unknown,
                            Some(t) if t == value && current.effort == effort => Applied,
                            _ => Mismatch,
                        }
                    } else if current.effort.is_none() {
                        Unknown
                    } else if current.effort == effort {
                        Applied
                    } else {
                        Mismatch
                    };
                    if result == Applied && self.settings.grant_revision == grants + 1
                        && self.permission.is_some() && self.permission == permission
                        && self.stream.turns_started == turns && !self.shutdown_signal.requested()
                        && let Some(policy) = policy
                        && let Some(notice) = self.process.as_ref().and_then(AppServer::observations)
                            .and_then(|o| o.settings.as_ref())
                        && policy.confirms(&live.session_id, notice)
                    {
                        self.approval = policy;
                        if let Some(facts) = &mut self.facts {
                            facts.model = Some(current.model.clone());
                            facts.effort = current.effort.clone();
                        }
                    }
                    self.settings.install(current);
                    result
                } else {
                    Unknown
                }
            }
            _ => return Err(unknown()),
        };
        self.settings.result = Some((
            op.op_id().into(),
            op.source().into(),
            op.action().clone(),
            outcome,
        ));
        Ok(op.ack(outcome != Rejected, native))
    }

    pub(super) fn setting_result(&self, op: &CheckedOperation) -> OperationOutcome {
        if let Some((id, source, action, result)) = &self.settings.result
            && id == op.op_id()
            && source == op.source()
            && action == op.action()
            && self
                .live_meta()
                .is_some_and(|m| op.check_connection(&m).is_ok())
        {
            return *result;
        }
        OperationOutcome::Unknown
    }
}
