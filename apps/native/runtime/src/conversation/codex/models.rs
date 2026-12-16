use super::*;
use crate::protocol::{ModelOptions, OperationOutcome};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Settings {
    pub(super) provider: Option<String>,
    pub(super) thread_model: Option<String>,
    pub(super) revision: u64,
    pub(super) grant_revision: u64,
    pub(super) account_revision: Uuid,
    choices: Vec<Choice>,
    current: Option<Current>,
    source: String,
    result: Option<(String, String, CheckedAction, OperationOutcome)>,
}

struct Choice {
    model: String,
    efforts: Vec<String>,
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
    pub(super) fn invalidate(&mut self) {
        self.revision += 1;
        self.current = None;
        self.result = None;
    }
    pub(super) fn account_changed(&mut self) {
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
        let t = &reply["thread"];
        if revision != self.settings.revision
            || t["id"] != id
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
                default,
            });
        }
        let current = self.read_current()?;
        if revision != self.settings.revision {
            return Err(unavailable());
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
        let (model, effort) = if option == "model" {
            let default = self
                .settings
                .choices
                .iter()
                .find(|c| c.model == value)
                .and_then(|c| c.default.clone())
                .ok_or_else(unavailable)?;
            (value.to_owned(), default)
        } else {
            (
                self.settings
                    .current
                    .as_ref()
                    .ok_or_else(unavailable)?
                    .model
                    .clone(),
                value.to_owned(),
            )
        };
        let previous = self.settings.current.take();
        self.settings.invalidate();
        let revision = self.settings.revision;
        self.settings.grant_revision += 1;
        let grants = self.settings.grant_revision;
        let turns = self.stream.turns_started;
        let permission = self.permission;
        let policy = self.approval.model_choice(&model, &effort);
        let account = self.settings.account_revision;
        let method = "thread/settings/update";
        let unknown = || failure(DELIVERY_UNKNOWN, "Codex setting unconfirmed", false);
        let id = self
            .request(
                method,
                json!({"threadId":live.session_id,"model":model,"effort":effort}),
            )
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
                self.model = None;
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
                    } else {
                        match &current.effort {
                            None => Unknown,
                            Some(e) if e == &effort => Applied,
                            _ => Mismatch,
                        }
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
