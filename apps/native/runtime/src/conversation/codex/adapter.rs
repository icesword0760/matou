use std::{
    collections::{HashSet, VecDeque},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use super::super::history::{ReplaySource, ResumeHistory};
use super::super::{
    Adapter, AdapterError, ApprovalDecision, CheckedAction, CheckedOperation, CommandDescriptor,
    ConversationEvent, DispatchAck, EventEnvelope, EventMeta, ProviderId, QuestionAnswer,
    RequestOutcome, SendDestination, SendInput, SendIntent, SendReceipt, StartSpec,
};
use super::{
    CodexLaunch, DELIVERY_UNKNOWN,
    process::{AppServer, failure},
    protocol::{CodexInbound, CodexOutbound, RequestId},
    requests::{Prompt, Requests, invalid_answer},
    settings::PermissionSettings,
    stream::{Stream, field},
};

const MAX_POLL_WAIT: Duration = Duration::from_millis(100);
const MAX_POLL_FRAMES: usize = 64;
const MAX_UNMAPPED_FRAMES: usize = 64;

#[cfg(test)]
#[path = "checked_tests.rs"]
mod checked_tests;

#[path = "models.rs"]
mod models;
pub use models::AccountCandidate;

mod local_skill;
mod skill_catalog;
mod approval;
mod goals;
mod images;
mod managed;
pub use managed::PathDestination;
pub(crate) use managed::{ManagedCodex, Terminal};

struct Skill {
    command: CommandDescriptor,
    scope: String,
    path: String,
    fingerprint: Option<local_skill::Version>,
    // Fresh opaque ticket per announcement. Never expose the fingerprint or path.
    locked_version: Option<String>,
}

pub struct CodexAdapter {
    managed: Option<managed::Connection>,
    replay: Option<std::sync::mpsc::SyncSender<ResumeHistory>>,
    launch: CodexLaunch,
    spec: StartSpec,
    shutdown_signal: crate::conversation::ShutdownSignal,
    startup_timeout: Duration,
    control_timeout: Duration,
    path_deadline: Option<Instant>,
    process: Option<AppServer>,
    next_rpc: i64,
    session_id: Option<String>,
    rollout: Option<std::path::PathBuf>,
    generation: Option<u64>,
    start_unconfirmed: bool,
    sandbox_probe: Option<RequestId>,
    sandbox_ready: bool,
    plan_probe: Option<RequestId>,
    plan_presets: bool,
    goals: goals::Goals,
    image_echo: Option<images::Echo>,
    sequence: u64,
    initialization: Option<Value>,
    model: Option<String>,
    branch: Option<(String, String)>,
    reservation: Option<crate::conversation::restore::RestoreFacts>,
    permissions: PermissionSettings,
    approval: approval::Exchange,
    owned_stdio: bool,
    // Subscription metadata stays in the worker. Some clients send their
    // initial account notice after Ready, so verify identity before restoring
    // controls instead of treating every notice as an account replacement.
    subscription: Option<managed::Route>,
    account_check: Option<RequestId>,
    profiles: Vec<crate::protocol::CodexProfile>,
    profile_probe: Option<RequestId>,
    skill_session: bool,
    verifier: skill_catalog::Verifier,
    unknown_skill_deadline: Option<Instant>,
    skills: Vec<Skill>,
    skill_lease: Option<(Option<String>, local_skill::Lease)>,
    skills_changed: bool,
    facts: Option<crate::conversation::restore::RestoreFacts>,
    permission: Option<crate::protocol::PermissionFact>,
    discovery: Option<std::sync::Arc<crate::protocol::Discovery>>,
    skill_request: Option<(RequestId, Instant)>,
    dirty_skills: bool,
    followed_change: bool,
    models: Vec<String>,
    settings: models::Settings,
    buffered: VecDeque<CodexInbound>,
    events: Vec<EventEnvelope>,
    stream: Stream,
    requests: Requests,
    forms: super::async_questions::Forms,
    unmapped: VecDeque<CodexInbound>,
    terminal_error: Option<AdapterError>,
}

impl CodexAdapter {
    pub(in crate::conversation) const PROFILE: crate::conversation::provider::ProviderProfile =
        crate::conversation::provider::ProviderProfile::new(
            ProviderId::Codex,
            "codex",
            false,
            false,
            ("fixture-skill", "运行示例技能"),
            Some(SendIntent::SteerCurrent),
            "Codex 支持向当前回合补充消息。",
            "Codex 不支持将消息排到下一回合。",
        );

    pub fn new(launch: CodexLaunch, spec: StartSpec) -> Self {
        Self {
            managed: None,
            replay: None,
            launch,
            spec,
            shutdown_signal: Default::default(),
            startup_timeout: Duration::from_secs(60),
            control_timeout: Duration::from_secs(10),
            path_deadline: None,
            process: None,
            next_rpc: 0,
            session_id: None,
            rollout: None,
            generation: None,
            start_unconfirmed: false,
            sandbox_probe: None,
            plan_probe: None,
            plan_presets: false,
            sandbox_ready: !cfg!(windows),
            goals: goals::Goals::default(),
            image_echo: None,
            sequence: 0,
            initialization: None,
            model: None,
            branch: None,
            reservation: None,
            permissions: PermissionSettings::default(),
            approval: Default::default(),
            owned_stdio: false,
            subscription: None,
            account_check: None,
            profiles: Vec::new(),
            profile_probe: None,
            skill_session: false,
            verifier: Default::default(),
            unknown_skill_deadline: None,
            skills: Vec::new(),
            skill_lease: None,
            skills_changed: false,
            facts: None,
            permission: None,
            discovery: None,
            skill_request: None,
            dirty_skills: false,
            followed_change: false,
            models: Vec::new(),
            settings: models::Settings::default(),
            buffered: VecDeque::new(),
            events: Vec::new(),
            stream: Stream::default(),
            requests: Requests::default(),
            forms: Default::default(),
            unmapped: VecDeque::new(),
            terminal_error: None,
        }
    }

    pub fn with_timeouts(mut self, startup: Duration, control: Duration) -> Self {
        self.startup_timeout = startup;
        self.control_timeout = control;
        self
    }

    pub fn initialization(&self) -> Option<&Value> {
        self.initialization.as_ref()
    }

    fn connect(&mut self, expected: Option<&str>) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(failure(
                "already_running",
                "Codex app-server is already running",
                false,
            ));
        }
        if self.spec.provider != ProviderId::Codex
            || expected.is_some_and(|id| id.trim().is_empty())
        {
            return Err(failure(
                "invalid_session",
                "Codex requires a valid thread identity",
                false,
            ));
        }
        let generation = match self.generation {
            Some(previous) => {
                self.spec
                    .generation
                    .max(previous.checked_add(1).ok_or_else(|| {
                        failure(
                            "generation_exhausted",
                            "Codex run generation exhausted",
                            false,
                        )
                    })?)
            }
            None => self.spec.generation,
        };
        self.next_rpc = 0;
        self.sequence = 0;
        self.process = Some(self.open_client(expected)?);
        self.process.as_ref().unwrap().register_reclaim(&self.shutdown_signal)
            .map_err(|error| failure("stop_unconfirmed", error, true))?;
        match self.handshake(expected) {
            Ok((thread_id, history)) => {
                self.session_id = Some(thread_id.clone());
                self.generation = Some(generation);
                if let Some(facts) = self.reservation.take()
                    && let Err(error) = self.restore_reserved_plan(facts)
                {
                    self.shutdown()?;
                    return Err(error);
                }
                if expected.is_some() && let Err(error) = self.verify_attach() {
                    self.shutdown()?;
                    return Err(error);
                }
                let ready = self.emit(ConversationEvent::Ready);
                // The existing worker delivers Ready only after connect returns.
                // History never enters the live stream or consumes a sequence.
                if expected.is_some()
                    && (self.managed.is_some() || self.owned_stdio && self.facts.as_ref()
                        .and_then(|f| f.cwd.as_deref()).is_some_and(|cwd|
                            crate::conversation::restore::directory_matches(&self.spec.cwd,cwd)))
                    && let (Some(sender), Some(meta)) = (self.replay.take(), ready)
                {
                    let _ = sender.try_send((meta, ReplaySource::codex(&history)));
                }
                if let Some(event) = self.stream.restore(&history) {
                    self.emit(event);
                }
                // Do not hold up the first frame for an optional capability.
                // A Windows review child cannot request setup interactively.
                if cfg!(windows) && self.managed.is_some() && self.approval.available() {
                    self.sandbox_probe = self.request("windowsSandbox/readiness", Value::Null).ok();
                }
                if (self.managed.is_some() || self.profile_probe.is_some())
                    && self.approval.available()
                {
                    self.probe_goal(&thread_id);
                    if !self.plan_presets {
                        self.plan_probe = self.request("collaborationMode/list", json!({})).ok();
                    }
                }
                Ok(thread_id)
            }
            Err(error) => {
                self.shutdown()?;
                Err(error)
            }
        }
    }

    fn account_changed(&mut self) {
        self.account_check = None;
        if self.session_id.is_some() && self.subscription.is_some() {
            // Do not run a nested RPC loop while routing other replies.
            if let Ok(id) = self.request("account/read", json!({"refreshToken":false})) {
                self.account_check = Some(id);
                return;
            }
        }
        self.revoke_account();
    }

    fn revoke_account(&mut self) {
        self.subscription = None;
        self.permission = None;
        self.approval = Default::default();
        self.profiles.clear();
        self.profile_probe = None;
        self.settings.account_changed();
        self.models.clear();
        self.revoke_skills();
    }

    fn handshake(&mut self, expected: Option<&str>) -> Result<(String, Value), AdapterError> {
        let reserved = self
            .process
            .as_ref()
            .and_then(AppServer::reservation)
            .cloned();
        let initialization = if let Some((reply, _)) = &reserved {
            reply.clone()
        } else { self.rpc(
            "initialize",
            json!({
                "clientInfo": {"name":"matou", "version":env!("CARGO_PKG_VERSION")},
                "capabilities": {"experimentalApi":true},
            }),
            self.startup_timeout,
            "initialize_timeout",
        )? };
        for field in ["codexHome", "platformFamily", "platformOs", "userAgent"] {
            if initialization[field].as_str().is_none_or(str::is_empty) {
                return Err(failure(
                    "invalid_initialization",
                    format!("Missing {field}"),
                    false,
                ));
            }
        }
        if reserved.is_none() {
            self.write(&CodexOutbound::Notification {
                method: "initialized".into(),
            })?;
        }
        let mut params = self.thread_params(expected)?;
        // A chat can answer native questions in default mode too. Scope this
        // to our thread. Do not change the user's CLI config or switch to Plan.
        params["config"]["features.default_mode_request_user_input"] = json!(true);
        params["config"]["features.send_message_to_user_async"] = json!(true);
        let branch = self.branch.take();
        let method = if let Some((source, through)) = &branch {
            if expected.is_some() || reserved.is_some() { return Err(managed::unverified()); }
            params["threadId"] = json!(source);
            params["lastTurnId"] = json!(through);
            "thread/fork"
        } else if expected.is_some() { "thread/resume" } else { "thread/start" };
        let mut reply = if let Some((_, mut start)) = reserved {
            let id = expected.ok_or_else(managed::unverified)?;
            if start["thread"]["id"] != id {
                return Err(managed::unverified());
            }
            let current = self.rpc(
                "thread/read",
                json!({"threadId": id, "includeTurns": false}),
                self.startup_timeout,
                "thread_timeout",
            )?;
            start["thread"] = current["thread"].clone();
            start
        } else {
            self.rpc(method, params, self.startup_timeout, "thread_timeout")?
        };
        if let Some((source, through)) = branch {
            let child = reply["thread"]["id"].as_str().filter(|s| !s.is_empty() && *s != source)
                .ok_or_else(managed::unverified)?;
            // Older servers may silently ignore an unrecognized lastTurnId.
            // Verify the persisted child before allowing any new message.
            let page = self.rpc("thread/turns/list", json!({
                "threadId":child, "sortDirection":"desc", "limit":1
            }), self.startup_timeout, "fork_timeout")?;
            if page["data"][0]["id"] != through || page["data"][0]["status"] != "completed" {
                return Err(managed::unverified());
            }
        } else if expected.is_none()
            && self.managed.is_some()
            && let Some(server) = self.process.as_mut()
        {
            server.reserve_empty(&initialization, &reply);
        }
        // Startup can announce the account while resolving thread defaults.
        // Read the selected route after that response, before handing out any
        // capabilities. Later account changes still revoke or revalidate them.
        if self.managed.is_some() || self.owned_stdio {
            self.subscription = self
                .rpc(
                    "account/read",
                    json!({"refreshToken":false}),
                    self.control_timeout,
                    "account_timeout",
                )
                .ok()
                .as_ref()
                .and_then(managed::Route::subscription);
        }
        let id = reply["thread"]["id"]
            .as_str()
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| failure("invalid_thread", "Codex returned no thread id", false))?;
        if expected.is_some_and(|expected| id != expected) {
            return Err(failure(
                "wrong_thread",
                "Codex resumed a different thread",
                false,
            ));
        }
        self.observe_handshake(id, &reply)?;
        self.rollout = reply["thread"]["path"].as_str().map(Into::into);
        self.permission = super::settings::permission_fact(&reply, "sandbox");
        self.facts = Some(crate::conversation::restore::RestoreFacts::codex(id.to_owned(), &reply, self.permission));
        self.settings.thread_model = reply["model"].as_str().map(str::to_owned);
        self.settings.observe_tier(&reply);
        self.settings.provider = reply["modelProvider"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .map(str::to_owned);
        // Explicit selection requires matching, sufficiently new server and writer versions.
        // The menu itself is always supplied by the running client.
        self.skill_session = local_skill::supported_server(&initialization,&reply["thread"]["cliVersion"])
            && reply["thread"]["cwd"].as_str().is_some_and(|cwd| local_skill::same_path(&self.spec.cwd, cwd));
        let same_project = reply["thread"]["cwd"].as_str()
            .is_some_and(|cwd| local_skill::same_path(&self.spec.cwd, cwd));
        let can_list = same_project
            && reply.get("activePermissionProfile").is_some()
            && (self.managed.is_some() || self.owned_stdio);
        self.approval = approval::Exchange::start(&reply, self.skill_session || can_list);
        if can_list && self.approval.available() {
            self.profile_probe = self
                .request("permissionProfile/list", json!({"cwd": self.cwd()?}))
                .ok();
        }
        self.initialization = Some(initialization);
        let id = id.to_owned();
        Ok((id, reply["thread"]["turns"].take()))
    }

    fn cwd(&self) -> Result<&str, AdapterError> {
        self.spec.cwd.to_str().ok_or_else(|| {
            failure(
                "invalid_cwd",
                "Codex requires a Unicode working directory",
                false,
            )
        })
    }

    fn request(&mut self, method: &str, params: Value) -> Result<RequestId, AdapterError> {
        self.next_rpc += 1;
        let id = RequestId::Number(self.next_rpc);
        self.write(&CodexOutbound::Request {
            id: id.clone(),
            method: method.into(),
            params,
        })?;
        Ok(id)
    }

    fn rpc(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        timeout_code: &str,
    ) -> Result<Value, AdapterError> {
        let timeout = if let Some(end) = self.path_deadline {
            let remaining = end.saturating_duration_since(Instant::now());
            if remaining.is_zero() || self.shutdown_signal.requested() || self.requests.has_pending() {
                return Err(AdapterError::unsupported("path probe expired"));
            }
            timeout.min(remaining)
        } else { timeout };
        let id = self.request(method, params)?;
        self.await_response(id, method, timeout, timeout_code)
    }

    fn await_response(
        &mut self,
        id: RequestId,
        method: &str,
        timeout: Duration,
        timeout_code: &str,
    ) -> Result<Value, AdapterError> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(failure(timeout_code, method, true));
            }
            let wait = match method {
                _ if self.path_deadline.is_some() => self.shutdown_signal.wait_slice(remaining)?,
                "initialize" | "thread/start" | "thread/resume" | "thread/fork" | "thread/turns/list" | "skills/list" | "model/list" => {
                    self.shutdown_signal.wait_slice(remaining)?
                }
                _ => remaining,
            };
            match self.read(wait)? {
                Some(CodexInbound::Response {
                    id: response_id,
                    result,
                    error,
                }) if response_id == id => {
                    return match error {
                        Some(error) => {
                            Err(failure("rpc_rejected", format!("{method}: {error}"), false))
                        }
                        None => Ok(result.unwrap_or(Value::Null)),
                    };
                }
                // A subscription announces its account during initialization.
                // Apply that invalidation in wire order. Replaying it after the
                // newer thread/start or resume reply would revoke fresh grants.
                Some(CodexInbound::Notification { method, .. }) if method == "account/updated" => {
                    self.account_changed();
                }
                Some(frame) if self.session_id.is_some() => self.route(frame)?,
                Some(frame) => {
                    if self.buffered.len() >= MAX_POLL_FRAMES {
                        return Err(failure("rpc_backlog", method, true));
                    }
                    self.buffered.push_back(frame);
                }
                None => continue,
            }
        }
    }

    /// A diagnostic notification may be evicted. Keep invalidation observable
    /// until a fresh snapshot is installed or this connection is closed.
    pub fn skills_need_refresh(&self) -> bool {
        self.skills_changed
    }

    pub fn refresh_catalogs(&mut self) -> Result<(), AdapterError> {
        let result = self.load_catalogs();
        self.skills_changed = result.is_err();
        result
    }

    fn load_catalogs(&mut self) -> Result<(), AdapterError> {
        self.verifier.cancel();
        self.skill_request = None;
        self.discovery = None;
        self.skills.clear();
        self.thread()?;
        self.drain_available()?;
        self.settings.invalidate();
        self.models.clear();
        let revision = self.settings.account_revision;
        let ids = self
            .fetch_models()?
            .into_iter()
            .filter(|m| m["hidden"] != true)
            .map(|m| m["model"].as_str().unwrap().to_owned())
            .collect();
        // During this exclusive call, detect changes racing this specific request.
        self.skills_changed = false;
        let params = json!({"cwds":[self.cwd()?]});
        let reply = self.rpc(
            "skills/list",
            params,
            self.control_timeout,
            "catalog_timeout",
        )?;
        if self.skills_changed || revision != self.settings.account_revision {
            return Err(failure("invalid_catalog", "Catalog changed", false));
        }
        // Legacy list_commands only consumes descriptors, never submission tickets.
        self.skills = self.parse_skills(&reply)?.skills;
        self.models = ids;
        Ok(())
    }

    fn parse_skills(&self, reply: &Value) -> Result<skill_catalog::Batch, AdapterError> {
        let invalid = || {
            failure(
                "invalid_catalog",
                "Expected current Codex skill catalog",
                false,
            )
        };
        let mut entries = catalog_entries(reply, "data")?
            .iter()
            .filter(|entry| entry["cwd"].as_str().is_some_and(|cwd| {
                local_skill::same_path(&self.spec.cwd, cwd)
            }));
        let entry = entries.next().ok_or_else(invalid)?;
        // A bad plugin returns an error for its own file alongside
        // unrelated valid skills. Exclude only attributed failures. A
        // directory-wide or malformed error cannot be disambiguated.
        let mut excluded = std::collections::HashSet::new();
        for error in catalog_entries(entry, "errors")? {
            let path = field(error, "path")?;
            if !std::path::Path::new(path).is_absolute() {
                return Err(invalid());
            }
            excluded.insert(path);
        }
        if entries.next().is_some() {
            return Err(invalid());
        }
        let mut skills = Vec::new();
        let announced = catalog_entries(entry, "skills")?;
        if announced.len() > 4096 { return Err(invalid()); }
        let mut paths = std::collections::HashMap::new();
        let mut names = std::collections::HashMap::new();
        for row in announced {
            *paths.entry(row["path"].as_str()).or_insert(0) += 1;
            *names.entry((row["name"].as_str(), row["scope"].as_str())).or_insert(0) += 1;
        }
        let mut candidates = Vec::new();
        for skill in announced {
            if skill.get("userInvocable").is_some_and(|v| v != true)
                || skill.get("hidden").is_some_and(|v| v != false)
                || skill.get("user_invocable").is_some_and(|v| v != true) {
                continue;
            }
            if !skill["enabled"].as_bool().ok_or_else(invalid)? {
                continue;
            }
            let name = field(skill, "name")?;
            let path = field(skill, "path")?;
            let scope = field(skill, "scope")?;
            if excluded.contains(path) {
                continue;
            }
            if name.trim().is_empty()
                || scope.trim().is_empty()
                || !std::path::Path::new(path).is_absolute()
            {
                return Err(invalid());
            }
            if self.skill_session && skill["pluginId"].is_null() && matches!(scope, "repo" | "user")
                && paths[&Some(path)] == 1 && names[&(Some(name), Some(scope))] == 1 {
                candidates.push(skills.len());
            }
            skills.push(Skill {
                command: CommandDescriptor {
                    name: name.into(),
                    description: field(skill, "description")?.into(),
                },
                path: path.into(),
                scope: scope.into(),
                locked_version: None,
                fingerprint: None,
            });
        }
        Ok(skill_catalog::Batch {
            skills,
            candidates,
            cwd: self.spec.cwd.clone(),
            personal: local_skill::personal_root(&self.launch),
            #[cfg(test)]
            before_return: None,
        })
    }

    fn fetch_models(&mut self) -> Result<Vec<Value>, AdapterError> {
        self.fetch_provider_models(None)
    }

    fn fetch_provider_models(&mut self, provider: Option<&str>) -> Result<Vec<Value>, AdapterError> {
        let mut pages = models::ModelPages::default();
        let mut cursor = Value::Null;
        loop {
            let mut params = if cursor.is_null() {
                json!({})
            } else {
                json!({"cursor":cursor})
            };
            if let Some(provider) = provider {
                // The default catalog may be unrelated to the thread's provider.
                params["modelProvider"] = json!(provider);
                params["includeHidden"] = json!(true);
            }
            let page = self.rpc(
                "model/list",
                params,
                self.control_timeout,
                "catalog_timeout",
            )?;
            match pages.append(&page)? {
                Some(next) => cursor = next,
                None => return Ok(pages.entries),
            }
        }
    }

    pub fn model_ids(&self) -> &[String] {
        &self.models
    }

    fn thread(&self) -> Result<&str, AdapterError> {
        self.session_id
            .as_deref()
            .ok_or_else(|| failure("not_running", "Codex thread is not ready", false))
    }

    fn verify_sandbox(&mut self) -> bool {
        if cfg!(windows) && self.sandbox_ready {
            self.sandbox_ready = self.rpc("windowsSandbox/readiness", Value::Null,
                self.control_timeout, "sandbox_timeout").is_ok_and(|r| r["status"] == "ready");
        }
        self.sandbox_ready
    }

    fn start_turn(&mut self, thread: &str, input: Value) -> Result<String, AdapterError> {
        if self.start_unconfirmed {
            return Err(failure(
                "turn_start_unconfirmed",
                "Waiting for the previous Codex turn identity",
                true,
            ));
        }
        if self.stream.root.is_some() {
            return Err(failure(
                "turn_running",
                "Codex already has an active turn",
                false,
            ));
        }
        let mut params = json!({"threadId":thread,"input":input});
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        self.permissions.apply(&mut params, true);
        let previous_starts = self.stream.turns_started;
        let result = self.rpc(
            "turn/start",
            params,
            self.control_timeout,
            "turn_start_unconfirmed",
        );
        self.start_unconfirmed = result
            .as_ref()
            .is_err_and(|error| error.code != "rpc_rejected")
            && self.stream.turns_started == previous_starts;
        let reply = result?;
        let Some(id) = reply["turn"]["id"].as_str().filter(|id| !id.is_empty()) else {
            self.start_unconfirmed = self.stream.turns_started == previous_starts;
            return Err(failure("invalid_turn", "Codex returned no turn ID", false));
        };
        if self.stream.root.as_deref().is_some_and(|root| root != id) {
            return Err(failure(
                "wrong_turn",
                "Codex started a different turn",
                false,
            ));
        }
        if let Some(event) = self.stream.begin(id) {
            self.emit(event);
        }
        Ok(id.to_owned())
    }

    fn steer_turn(&mut self, thread: &str, input: Value) -> Result<SendReceipt, AdapterError> {
        if self.stream.reviewing() {
            return Err(AdapterError::unsupported("steering a review"));
        }
        let turn =
            self.stream.root.clone().ok_or_else(|| {
                failure("no_active_turn", "There is no Codex turn to steer", false)
            })?;
        let params = json!({"threadId":thread,"expectedTurnId":turn,"input":input});
        let reply = self.rpc(
            "turn/steer",
            params,
            self.control_timeout,
            "steer_unconfirmed",
        )?;
        if reply["turnId"] != turn {
            return Err(failure(
                "steer_unconfirmed",
                "Codex did not confirm the expected turn",
                false,
            ));
        }
        Ok(SendReceipt {
            accepted: true,
            destination: SendDestination::CurrentTurn,
        })
    }

    fn interrupt_turn(&mut self, thread: &str, turn: &str) -> Result<(), AdapterError> {
        let execution = if self.stream.reviewing() {
            let snapshot = self.rpc(
                "thread/read", json!({"threadId":thread, "includeTurns":true}),
                self.control_timeout, "stop_unconfirmed",
            )?;
            if self.stream.completed_turns.contains(turn) {
                return Ok(());
            }
            let live = &snapshot["thread"];
            let missed = || failure("stop_unconfirmed", "Cannot verify the running review", true);
            if live["id"] != thread { return Err(missed()); }
            self.stream.review_execution(turn, live).ok_or_else(missed)?
        } else {
            turn.to_owned()
        };
        let id = self.request("turn/interrupt", json!({"threadId":thread,"turnId":execution}))?;
        let deadline = Instant::now() + self.control_timeout;
        let mut reason = "Codex did not confirm that the turn ended".to_owned();
        while !self.stream.completed_turns.contains(turn) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some(frame) = self.read(remaining)? else {
                return Err(failure("stop_unconfirmed", reason, true));
            };
            match frame {
                CodexInbound::Response {
                    id: reply, error, ..
                } if reply == id => {
                    if let Some(error) = error {
                        reason = format!("Codex rejected turn/interrupt: {error}");
                    }
                }
                other => self.route(other)?,
            }
            if Instant::now() >= deadline && !self.stream.completed_turns.contains(turn) {
                return Err(failure("stop_unconfirmed", reason, true));
            }
        }
        Ok(())
    }

    /// Recent provider frames without a shared conversation projection.
    pub fn take_unmapped_frames(&mut self) -> Vec<CodexInbound> {
        self.unmapped.drain(..).collect()
    }

    fn route(&mut self, frame: CodexInbound) -> Result<(), AdapterError> {
        let Some(thread) = self.session_id.as_deref() else {
            return Ok(());
        };
        match frame {
            CodexInbound::Response { id, result, error }
                if self.account_check.as_ref() == Some(&id) =>
            {
                self.account_check = None;
                let now = result.as_ref().and_then(managed::Route::subscription);
                if error.is_some() || now.is_none() || now != self.subscription {
                    self.revoke_account();
                }
                return Ok(());
            }
            CodexInbound::Response { id, result, error } if self.settings.awaiting(&id) => {
                // Catalog failures leave controls unavailable, never fail a turn.
                let _ = self.settings_response(result.filter(|_| error.is_none()));
                return Ok(());
            }
            CodexInbound::Response { id, result, error }
                if self.profile_probe.as_ref() == Some(&id) =>
            {
                self.profile_probe = None;
                self.profiles = result
                    .filter(|_| error.is_none())
                    .as_ref()
                    .map(approval::profiles)
                    .unwrap_or_default();
                return Ok(());
            }
            CodexInbound::Response { id, result, error } if self.plan_probe.as_ref() == Some(&id) => {
                self.plan_probe = None;
                self.plan_presets = error.is_none() && result.as_ref().is_some_and(approval::has_plan_presets);
                return Ok(());
            }
            CodexInbound::Response { id, result, error } if self.goals.awaiting(&id) => {
                self.goals.observe(thread, result.as_ref().filter(|_| error.is_none()).and_then(|v| v.get("goal")));
                return Ok(());
            }
            CodexInbound::Notification { ref method, ref params }
                if params["threadId"] == thread && self.controls_available()
                    && matches!(method.as_str(), "thread/goal/updated" | "thread/goal/cleared") =>
            {
                self.goals.observe(thread, if method == "thread/goal/cleared" { Some(&Value::Null) } else { params.get("goal") });
                return Ok(());
            }
            CodexInbound::Response { id, result, error } if self.sandbox_probe.as_ref() == Some(&id) => {
                self.sandbox_probe = None;
                self.sandbox_ready = error.is_none() && result.is_some_and(|r| r["status"] == "ready");
                return Ok(());
            }
            CodexInbound::Response { id, result, error }
                if self.skill_request.as_ref().is_some_and(|(want, _)| want == &id) => {
                let (_, deadline) = self.skill_request.take().unwrap();
                if self.verifier.account != Some(self.settings.account_revision) {
                    self.revoke_skills();
                }
                if !self.dirty_skills {
                    self.followed_change = false;
                    if error.is_none() && Instant::now() < deadline
                        && let Some(batch) = result.as_ref().and_then(|v| self.parse_skills(v).ok())
                    {
                        self.queue_skills(batch);
                    } else {
                        self.discovery = Some(std::sync::Arc::new(crate::protocol::Discovery::Failed));
                    }
                }
                return Ok(());
            }
            CodexInbound::Response {
                id: RequestId::Text(ref id),
                ..
            } if id.starts_with("account:") => return Ok(()),
            CodexInbound::Notification { ref method, .. } if method == "account/updated" => {
                self.account_changed();
                return Ok(());
            }
            CodexInbound::Notification {
                ref method,
                ref params,
            } if method == "thread/settings/updated" && params["threadId"] == thread => {
                self.approval = Default::default();
                self.permission = super::settings::permission_fact(&params["threadSettings"], "sandboxPolicy");
                self.settings.observe_tier(&params["threadSettings"]);
                self.settings.grant_revision += 1;
                self.settings.invalidate();
                return Ok(());
            }
            CodexInbound::Notification { ref method, .. } if method == "skills/changed" => {
                self.revoke_skills();
                // The bounded queue below is for diagnostics only.
            }
            CodexInbound::ServerRequest { id, method, params } => {
                return self.reverse_request(id, method, params);
            }
            CodexInbound::Notification {
                ref method,
                ref params,
            } if params["threadId"].as_str() == Some(thread) => {
                if method == "serverRequest/resolved" {
                    let id = RequestId::from_wire(&params["requestId"])
                        .map_err(|error| failure("invalid_frame", error, false))?;
                    if let Some(event) = self.requests.resolve(id) {
                        self.emit(event);
                    }
                    return Ok(());
                }
                let events = self.stream.notification(thread, method, params)?;
                if method == "item/completed" && let Some(echo) = &mut self.image_echo {
                    echo.observe(params);
                }
                let completed = events
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .find_map(|event| match event {
                        ConversationEvent::TurnEnded { turn_id, .. } => Some(turn_id.as_str()),
                        _ => None,
                    });
                if let Some((id, _)) = &mut self.skill_lease {
                    if id.is_none() { id.clone_from(&self.stream.root); }
                    if id.is_some() {
                        self.unknown_skill_deadline = None;
                        if completed == id.as_deref() {
                            self.skill_lease = None;
                        }
                    }
                }
                let resolutions = if let Some(turn) = completed {
                    self.requests.finish(turn, None)
                } else if method == "item/completed" {
                    self.requests.finish(
                        field(params, "turnId")?,
                        Some(field(&params["item"], "id")?),
                    )
                } else {
                    Vec::new()
                };
                for event in resolutions {
                    self.emit(event);
                }
                if let Some(events) = events {
                    for event in events {
                        if matches!(&event, ConversationEvent::TurnStarted { .. }) {
                            self.start_unconfirmed = false;
                        }
                        self.emit(event);
                    }
                    return Ok(());
                }
            }
            _ => {}
        }
        if self.unmapped.len() == MAX_UNMAPPED_FRAMES {
            self.unmapped.pop_front();
        }
        self.unmapped.push_back(frame);
        Ok(())
    }

    fn reverse_request(
        &mut self,
        id: RequestId,
        method: String,
        params: Value,
    ) -> Result<(), AdapterError> {
        if !self.requests.observe(&id) {
            return Ok(());
        }
        if params["threadId"]
            .as_str()
            .is_some_and(|thread| Some(thread) != self.session_id.as_deref())
            || params["turnId"]
                .as_str()
                .is_some_and(|turn| self.stream.completed_turns.contains(turn))
            || params["itemId"]
                .as_str()
                .is_some_and(|item| self.stream.completed_items.contains(item))
        {
            return self.reply_error(id, -32000, "Codex request is no longer active");
        }
        match Prompt::parse(&method, &params) {
            Ok(prompt) => {
                let event = prompt.event(&id, &params);
                if let Some(meta) = self.emit(event) {
                    self.requests.register(id, &params, prompt, meta);
                }
                Ok(())
            }
            Err(error) => {
                let code = if error.code == "unsupported" {
                    -32601
                } else {
                    -32602
                };
                self.reply_error(id, code, &error.message)?;
                if matches!(
                    method.as_str(),
                    "item/tool/requestUserInput" | "mcpServer/elicitation/request"
                ) {
                    self.emit(ConversationEvent::Error {
                        code: error.code,
                        message: error.message,
                        retryable: false,
                    });
                }
                Ok(())
            }
        }
    }

    fn reply_error(&self, id: RequestId, code: i64, message: &str) -> Result<(), AdapterError> {
        self.write(&CodexOutbound::ErrorResponse {
            id,
            code,
            message: message.into(),
        })
    }

    fn answer_request(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        prepare: impl FnOnce(&Prompt) -> Result<(Value, RequestOutcome), AdapterError>,
    ) -> Result<(), AdapterError> {
        // An answer from a previous run must not touch the new pipe.
        self.requests.for_answer(
            meta,
            request_id,
            self.generation.unwrap_or(self.spec.generation),
        )?;
        self.drain_available()?;
        let request = self.requests.for_answer(
            meta,
            request_id,
            self.generation.unwrap_or(self.spec.generation),
        )?;
        let (result, outcome) = prepare(&request.prompt)?;
        request.sent = Some(outcome);
        let id = request.id.clone();
        self.write(&CodexOutbound::Response { id, result })?;
        Err(failure(
            DELIVERY_UNKNOWN,
            "Waiting for Codex to confirm the response",
            false,
        ))
    }

    fn read(&mut self, timeout: Duration) -> Result<Option<CodexInbound>, AdapterError> {
        self.process
            .as_mut()
            .ok_or_else(|| failure("not_running", "Codex app-server is stopped", false))?
            .read(timeout)
    }

    fn write(&self, frame: &CodexOutbound) -> Result<(), AdapterError> {
        self.process
            .as_ref()
            .ok_or_else(|| failure("not_running", "Codex app-server is stopped", false))?
            .write(frame)
    }

    fn live_meta(&self) -> Option<EventMeta> {
        let session_id = self.session_id.as_ref()?;
        Some(EventMeta {
            provider: ProviderId::Codex,
            card_id: self.spec.card_id.clone(),
            session_id: session_id.clone(),
            generation: self.generation.unwrap_or(self.spec.generation),
            sequence: self.sequence,
        })
    }

    fn emit(&mut self, event: ConversationEvent) -> Option<EventMeta> {
        self.sequence += 1;
        let meta = self.live_meta()?;
        if self.forms.observe(&meta, &event) {
            return None;
        }
        self.events.push(EventEnvelope {
            meta: meta.clone(),
            event,
        });
        Some(meta)
    }

    fn drain_available(&mut self) -> Result<bool, AdapterError> {
        for _ in 0..MAX_POLL_FRAMES {
            let frame = match self.buffered.pop_front() {
                Some(frame) => Some(frame),
                None => self.read(Duration::ZERO)?,
            };
            let Some(frame) = frame else {
                return Ok(true);
            };
            self.route(frame)?;
        }
        Ok(false)
    }
}

#[cfg(test)]
#[test]
fn feedback_uses_only_confirmed_session_and_selected_materials() {
    let mut note = crate::protocol::FeedbackNote {
        text: "example".to_owned(),
        category: None,
        include_history: false,
    };
    let params = feedback_params("threadA", &note);
    assert_eq!(params["includeLogs"], false);
    assert_eq!(params["threadId"], "threadA");
    assert_eq!(params["extraLogFiles"], json!([]));
    note.include_history = true;
    assert_eq!(feedback_params("threadA", &note)["includeLogs"], true);
    assert!(!feedback_confirmed(
        "threadA",
        &json!({"threadId":"threadB"})
    ));
    assert!(!feedback_confirmed("threadA", &json!({})));
    assert!(feedback_confirmed(
        "threadA",
        &json!({"threadId":"threadA"})
    ));
}

fn feedback_params(thread: &str, note: &crate::protocol::FeedbackNote) -> Value {
    let category = note
        .category
        .and_then(|v| serde_json::to_value(v).ok())
        .unwrap_or_else(|| json!("other"));
    json!({"classification":"bug","reason":note.text,"threadId":thread,"includeLogs":note.include_history,
        "extraLogFiles":[],"tags":{"category":category}})
}

fn feedback_confirmed(thread: &str, reply: &Value) -> bool {
    !thread.is_empty() && reply["threadId"] == thread && reply.get("error").is_none()
}

impl Adapter for CodexAdapter {
    fn mcp_inventory(&mut self) -> Option<Vec<crate::protocol::McpServer>> {
        let thread = self.thread().ok()?.to_owned();
        let deadline = Instant::now() + self.control_timeout;
        let mut cursor: Option<String> = None;
        let mut entries = Vec::new();
        loop {
            let remaining = deadline.checked_duration_since(Instant::now())?;
            let page=self.rpc("mcpServerStatus/list",json!({"threadId":thread,"detail":"toolsAndAuthOnly","limit":100,"cursor":cursor}),
                remaining,"mcp_status_timeout").ok()?;
            if self.thread().ok()? != thread {
                return None;
            }
            let batch = page["data"].as_array()?;
            entries.extend(batch.iter().filter_map(super::super::mcp_inventory::codex));
            if page["nextCursor"].is_null() {
                break;
            }
            let next = page["nextCursor"].as_str()?.to_owned();
            if next.is_empty()
                || cursor.as_ref() == Some(&next)
                || batch.is_empty()
                || entries.len() > 2048
            {
                return None;
            }
            cursor = Some(next);
        }
        Some(entries)
    }
    fn skill_text(&mut self, name:&str, ticket:&str) -> Option<String> {
        if !self.drain_available().ok()? || self.verifier.account != Some(self.settings.account_revision) {return None;}
        let mut matches=self.skills.iter().filter(|s|s.command.name==name && s.locked_version.as_deref()==Some(ticket));
        let skill=matches.next()?;
        if matches.next().is_some(){return None;}
        let personal=local_skill::personal_root(&self.launch);
        let lease=local_skill::verify(personal.as_deref(),&self.spec.cwd,&skill.scope,name,&skill.path)?;
        (Some(&lease.version)==skill.fingerprint.as_ref()).then_some(lease.body)
    }

    fn fork_from(&mut self, source: &str, through: &str) -> Result<(), AdapterError> {
        if self.process.is_some() || self.branch.is_some()
            || [source, through].iter().any(|value| uuid::Uuid::parse_str(value).is_err()) {
            return Err(AdapterError::unsupported("Unverified history boundary"));
        }
        self.branch = Some((source.to_owned(), through.to_owned()));
        Ok(())
    }

    fn subscribe_resume_history(&mut self) -> Option<std::sync::mpsc::Receiver<ResumeHistory>> {
        let (sender, inbox) = std::sync::mpsc::sync_channel(1);
        self.replay = Some(sender);
        Some(inbox)
    }
    fn set_shutdown_signal(&mut self, signal: crate::conversation::ShutdownSignal) {
        self.shutdown_signal = signal;
    }

    fn codex_rollout(&self) -> Option<&std::path::Path> {
        self.rollout.as_deref()
    }

    fn restore_facts(&self) -> Option<crate::conversation::restore::RestoreFacts> {
        self.facts.clone()
    }

    fn set_generation(&mut self, generation: u64) {
        self.spec.generation = generation;
    }

    fn start(&mut self, spec: StartSpec) -> Result<String, AdapterError> {
        if self.process.is_some() {
            return Err(failure(
                "already_running",
                "Codex app-server is already running",
                false,
            ));
        }
        self.spec = spec;
        self.connect(None)
    }

    fn resume(&mut self, session_id: String) -> Result<String, AdapterError> {
        self.connect(Some(&session_id))
    }

    fn send(&mut self, input: SendInput) -> Result<SendReceipt, AdapterError> {
        if input.intent == SendIntent::QueueNext {
            return Err(AdapterError::unsupported("Codex 当前不支持排队"));
        }
        if !input.attachments.is_empty() {
            return Err(AdapterError::unsupported("Codex attachments"));
        }
        if input.text.trim().is_empty() {
            return Err(failure(
                "invalid_input",
                "Codex requires non-empty input",
                false,
            ));
        }
        let thread = self.thread()?.to_owned();
        self.drain_available()?;
        let content = json!([{"type":"text","text":input.text,"text_elements":[]}]);
        if input.intent == SendIntent::SteerCurrent {
            self.steer_turn(&thread, content)
        } else {
            self.start_turn(&thread, content).map(|_| SendReceipt {
                accepted: true,
                destination: SendDestination::NewTurn,
            })
        }
    }

    fn model_read_pending(&self) -> bool {
        self.settings.read_pending()
    }
    fn request_model_options(&mut self) -> Result<(), AdapterError> {
        self.start_settings_read()
    }
    fn refresh_model_options(&mut self) -> Result<(), AdapterError> {
        self.refresh_settings()
    }
    fn model_options(&self) -> Option<crate::protocol::ModelOptions> {
        self.options("model")
    }
    fn speed_options(&self) -> Option<crate::protocol::ModelOptions> {
        self.options("serviceTier")
    }

    fn reasoning_options(&self) -> Option<crate::protocol::ModelOptions> {
        self.options("effort")
    }
    fn model_result(&self, op: &CheckedOperation) -> Option<crate::protocol::OperationOutcome> {
        if matches!(op.action(), CheckedAction::CodexCompact) {
            return self.stream.compact_result(op.op_id());
        }
        if matches!(op.action(), CheckedAction::SessionGoal { .. }) {
            return Some(self.goals.result(op));
        }
        if matches!(
            op.action(),
            CheckedAction::Permission { .. }
                | CheckedAction::CodexProfile { .. }
                | CheckedAction::SessionPlan { .. }
        ) {
            return Some(self.policy_result(op));
        }
        Some(self.setting_result(op))
    }

    fn path_destination(&mut self) -> Option<PathDestination> {
        self.probe_path_destination()
    }
    fn material_scope(&self) -> String {
        let scope = format!("{}:{}", self.settings.account_revision, self.settings.grant_revision);
        if self.controls_available() {
            format!("codex-approval:{scope}")
        } else { scope }
    }
    fn supports_materials(&self) -> bool {
        true
    }
    fn supports_steer(&self) -> bool {
        !self.stream.reviewing()
    }
    fn feedback_ready(&self) -> bool {
        self.settings.provider.as_deref() == Some("openai")
            && self.controls_available()
            && self.terminal_error.is_none()
            && !self.start_unconfirmed
            && !self.stream.reviewing()
            && self.rollout.is_some()
    }
    fn review_ready(&self) -> bool {
        self.sandbox_ready && self.managed.is_some()
    }
    fn codex_profiles(&self) -> &[crate::protocol::CodexProfile] {
        if self.profile_eligible() {
            &self.profiles
        } else {
            &[]
        }
    }
    fn codex_plan_change(&self) -> bool {
        self.plan_presets && self.controls_available()
    }
    fn codex_goal(&self) -> Option<&crate::protocol::GoalView> {
        self.goals.view().filter(|v| self.controls_available()
            && (self.sandbox_ready || v.phase != crate::protocol::GoalPhase::None))
    }
    fn supports_interrupt(&self) -> bool {
        true
    }
    fn supports_compact(&self) -> bool {
        true
    }
    fn take_message_images(&mut self, event: &EventEnvelope) -> Option<crate::protocol::SentImages> {
        images::take(&mut self.image_echo, event)
    }

    fn execute_checked(&mut self, op: &CheckedOperation) -> Result<DispatchAck, AdapterError> {
        const COMPACT: &str = "thread/compact/start";
        let unsupported = || AdapterError::unsupported("Codex checked target");
        let live = self.live_meta().ok_or_else(unsupported)?;
        op.check_connection(&live)?;
        if self.terminal_error.is_some()
            || !self.drain_available()?
            || self.requests.has_pending()
            || self.start_unconfirmed
        {
            return Err(unsupported());
        }
        if let CheckedAction::Turn { turn, guidance } = op.action() {
            if self.stream.root.as_ref() != Some(turn) || op.source() != "turn" {
                return Err(unsupported());
            }
            if let Some(text) = guidance {
                if text.trim().is_empty() {
                    return Err(unsupported());
                }
                self.steer_turn(
                    &live.session_id,
                    json!([{"type":"text","text":text,"text_elements":[]}]),
                )?;
            } else {
                self.interrupt_turn(&live.session_id, turn)?;
            }
            return Ok(op.ack(true, Some(turn.clone())));
        }
        if let CheckedAction::CodexFeedback(note) = op.action() {
            if !self.feedback_ready()
                || self.stream.root.is_some()
                || self.skill_lease.is_some()
                || self.rollout.as_ref().is_none_or(|path| !path.is_file())
            {
                return Err(unsupported());
            }
            op.check_target(
                &live,
                &self.material_scope(),
                &CheckedAction::CodexFeedback(note.clone()),
            )?;
            let payload = feedback_params(&live.session_id, note);
            let reply = self.rpc(
                "feedback/upload",
                payload,
                self.control_timeout,
                DELIVERY_UNKNOWN,
            )?;
            if !feedback_confirmed(&live.session_id, &reply) {
                return Err(failure(
                    DELIVERY_UNKNOWN,
                    "Feedback receipt did not match the active thread",
                    false,
                ));
            }
            return Ok(op.ack(true, Some(live.session_id)));
        }
        if let CheckedAction::SessionGoal { choice, objective } = op.action() {
            return self.change_goal(op, &live, *choice, objective);
        }
        if self.stream.root.is_some() {
            return Err(unsupported());
        }
        let unknown = || {
            failure(
                DELIVERY_UNKNOWN,
                "Codex did not confirm the operation",
                false,
            )
        };
        match op.action() {
            CheckedAction::Permission { .. } | CheckedAction::CodexProfile { .. } | CheckedAction::SessionPlan { .. } =>
                self.change_policy(op, &live),
            CheckedAction::CodexSetting { option, value } => {
                self.apply_setting(op, &live, option, value)
            }
            CheckedAction::NativeMaterials => {
                let current = op.material_grant_check()?;
                if let Some(destination) = op.path_destination()
                    && !destination.verify_before_write(self, op.has_image())
                {
                    return Err(unsupported());
                }
                op.check_material_scope(&self.material_scope())?;
                let input = op.material_blocks(&live)?;
                if op.path_destination().is_some() {
                    // Local identity checks may have overlapped an account,
                    // permission, approval or turn notification.
                    if !self.drain_available()? || self.requests.has_pending()
                        || self.shutdown_signal.requested() || self.terminal_error.is_some()
                    {
                        return Err(unsupported());
                    }
                    op.check_material_scope(&self.material_scope())?;
                }
                let echo = op.image_positions(&input)
                    .and_then(|positions| images::Echo::new(live.generation, positions, &input));
                if !current() { return Err(unsupported()); }
                self.image_echo = echo;
                let result = self.start_turn(&live.session_id, input);
                if let Ok(turn) = &result {
                    if let Some(echo) = &mut self.image_echo { echo.accept(turn); }
                } else {
                    self.image_echo = None;
                }
                match result {
                    Ok(turn) => Ok(op.ack(true, Some(turn))),
                    Err(e) if e.code == "rpc_rejected" => Err(e),
                    _ => Err(unknown()),
                }
            }
            CheckedAction::CodexReview(target) => {
                if !self.verify_sandbox() || self.stream.root.is_some() || self.requests.has_pending()
                    || self.managed.is_none() || !self.approval.available()
                    || self.permission_fact().and_then(|p| p.plan_change(ProviderId::Codex)).is_none()
                    || self.shutdown_signal.requested() || self.skill_lease.is_some()
                    || self.terminal_error.is_some() || op.source() != self.material_scope()
                {
                    return Err(unsupported());
                }
                let before = self.stream.turns_started;
                let reply = self.rpc("review/start", json!({
                    "threadId":live.session_id, "target":target, "delivery":"inline",
                }), self.control_timeout, DELIVERY_UNKNOWN);
                let reply = match reply {
                    Ok(reply) => reply,
                    Err(e) if e.code == "rpc_rejected" => return Err(e),
                    Err(_) => {
                        self.start_unconfirmed = self.stream.turns_started == before;
                        return Err(unknown());
                    }
                };
                let Some(id) = reply["turn"]["id"].as_str().filter(|id| {
                    !id.trim().is_empty() && reply["reviewThreadId"] == live.session_id
                        && reply["turn"]["status"] == "inProgress"
                        && (self.stream.turns_started == before && !self.stream.completed_turns.contains(*id)
                            || self.stream.turns_started == before + 1
                                && (self.stream.reviewing() && self.stream.root.as_deref() == Some(*id)
                                    || self.stream.completed_turns.contains(*id)))
                }) else {
                    self.start_unconfirmed = self.stream.turns_started == before;
                    return Err(unknown());
                };
                if let Some(event) = self.stream.begin_review(id) {
                    self.emit(event);
                }
                Ok(op.ack(true, Some(id.into())))
            }
            CheckedAction::CodexCompact => {
                op.check_target(&live, COMPACT, &CheckedAction::CodexCompact)?;
                if !self.stream.has_compactable_history {
                    return Err(failure("no_history", "No new context to compact", false));
                }
                let before = self.stream.turns_started;
                let id = self
                    .request(COMPACT, json!({"threadId":live.session_id}))
                    .map_err(|_| unknown())?;
                // Only the RPC is correlated. This reply contains no compaction turn ID.
                let result = self.await_response(
                    id.clone(),
                    COMPACT,
                    self.control_timeout,
                    DELIVERY_UNKNOWN,
                );
                match (id, result) {
                    (RequestId::Number(id), Ok(value)) if value == json!({}) => {
                        self.stream.await_compaction(op.op_id(), before);
                        Ok(op.ack(true, Some(id.to_string())))
                    }
                    (_, Err(e)) if e.code == "rpc_rejected" => Err(e),
                    _ => Err(unknown()),
                }
            }
            CheckedAction::Skill { version, text, .. } => {
                if self.skill_lease.is_some() || self.verifier.account != Some(self.settings.account_revision) {
                    return Err(unsupported());
                }
                let mut copies = self.skills.iter().filter(|s| s.locked_version.as_ref() == Some(version));
                let skill = copies.next().ok_or_else(unsupported)?;
                if copies.next().is_some() { return Err(unsupported()); }
                let name = &skill.command.name;
                let mut mentions = text.split_whitespace().filter(|w| crate::conversation::skill_word(w));
                if mentions.next().and_then(|w| w.strip_prefix('$')) != Some(name.as_str())
                    || mentions.next().is_some() { return Err(unsupported()); }
                op.check_target(&live, &skill.scope, &CheckedAction::Skill {
                    name: name.clone(), version: version.clone(), text: text.clone(),
                })?;
                let personal = local_skill::personal_root(&self.launch);
                let lease = local_skill::verify(personal.as_deref(), &self.spec.cwd, &skill.scope, name, &skill.path)
                    .filter(|lease| Some(&lease.version) == skill.fingerprint.as_ref()).ok_or_else(unsupported)?;
                let input = json!([
                    {"type":"text","text":text,"text_elements":[]},
                    {"type":"skill","name":name,"path":skill.path}
                ]);
                // Opening the file may have raced an account/skills notification or
                // approval. Drain it before publication, while the lease is held.
                if !self.drain_available()? || self.requests.has_pending()
                    || self.stream.root.is_some() || self.start_unconfirmed
                    || !self.skills.iter().any(|s| s.locked_version.as_ref() == Some(version)) {
                    return Err(unsupported());
                }
                // An assistant item can be progress commentary, not the end of a turn.
                self.skill_lease = Some((None, lease));
                match self.start_turn(&live.session_id, input) {
                    Ok(turn) if !turn.trim().is_empty() => {
                        if self.stream.completed_turns.contains(&turn) {
                            self.skill_lease = None;
                        } else if let Some((id, _)) = &mut self.skill_lease {
                            *id = Some(turn.clone());
                        }
                        Ok(op.ack(true, Some(turn)))
                    }
                    Err(e) if e.code == "rpc_rejected" => { self.skill_lease = None; Err(e) }
                    _ => {
                        if matches!(self.skill_lease, Some((None, _))) {
                            self.unknown_skill_deadline = Some(Instant::now() + self.control_timeout);
                        }
                        Err(unknown())
                    }
                }
            }
            _ => Err(unsupported()),
        }
    }

    fn answer_approval(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), AdapterError> {
        self.answer_request(meta, request_id, |prompt| match prompt {
            Prompt::Approval(approval) => approval.answer(decision),
            _ => Err(invalid_answer("This Codex request is a question")),
        })
    }

    fn answer_question(
        &mut self,
        meta: &EventMeta,
        request_id: &str,
        answers: Vec<QuestionAnswer>,
    ) -> Result<(), AdapterError> {
        if super::async_questions::Forms::owns(request_id) {
            // Prefer steering a still-running turn, otherwise start the follow-up.
            // Never retry an ambiguous write, which could submit the answer twice.
            self.drain_available()?;
            let thread = self.thread()?.to_owned();
            let text = self.forms.prepare(meta, request_id, &answers)?;
            let input = json!([{"type":"text", "text":text, "text_elements":[]}]);
            self.forms.expect_echo(&text);
            let result = if self.stream.root.is_some() {
                self.steer_turn(&thread, input).map(|_| ())
            } else {
                self.start_turn(&thread, input).map(|_| ())
            };
            if let Err(error) = &result
                && matches!(error.code.as_str(), "rpc_rejected" | "unsupported" | "no_active_turn")
            {
                self.forms.reject(&text);
                return Err(invalid_answer("Codex 暂时无法接收答案，请重试"));
            }
            self.forms.finish(meta, request_id)?;
            return result;
        }
        self.answer_request(meta, request_id, |prompt| match prompt {
            Prompt::Question(questions) => {
                Ok((questions.answer(&answers)?, RequestOutcome::Answered))
            }
            _ => Err(invalid_answer("This Codex request is an approval")),
        })
    }

    fn cancel_question(&mut self, meta: &EventMeta, request_id: &str) -> Result<(), AdapterError> {
        if super::async_questions::Forms::owns(request_id) {
            return self.forms.finish(meta, request_id);
        }
        self.answer_request(meta, request_id, |prompt| match prompt {
            Prompt::Question(questions) => Ok((questions.cancel()?, RequestOutcome::Cancelled)),
            _ => Err(invalid_answer("This Codex request is an approval")),
        })
    }

    fn interrupt(&mut self) -> Result<(), AdapterError> {
        let Some(thread) = self.session_id.clone() else {
            return Ok(());
        };
        self.drain_available()?;
        if let Some(turn) = self.stream.root.clone() {
            self.interrupt_turn(&thread, &turn)
        } else if self.start_unconfirmed {
            Err(failure(
                "stop_unconfirmed",
                "Codex has not reported the turn ID",
                true,
            ))
        } else {
            Ok(())
        }
    }

    fn permission_fact(&self) -> Option<crate::protocol::PermissionFact> {
        if self.account_check.is_some() || self.process.is_none() || self.terminal_error.is_some() {
            return None;
        }
        self.permission
    }

    fn discovery(&mut self, retry: bool) -> Option<std::sync::Arc<crate::protocol::Discovery>> {
        use crate::protocol::Discovery;
        use std::sync::Arc;
        self.session_id.as_ref()?;
        self.poll_skills();
        // A notification revokes the old list immediately. Coalesce changes
        // while its outstanding reply drains, then issue one fresh request.
        if self
            .skill_request
            .as_ref()
            .is_some_and(|(_, deadline)| Instant::now() >= *deadline)
        {
            self.skill_request = None;
            if !self.dirty_skills {
                self.discovery = Some(Arc::new(Discovery::Failed));
            }
        }
        if self.skill_request.is_none()
            && (self.discovery.is_none()
                || self.dirty_skills
                || retry && !matches!(self.discovery.as_deref(), Some(Discovery::Loading)))
        {
            // A peer invalidating every request must not cause a refresh loop.
            if self.dirty_skills && self.followed_change {
                self.dirty_skills = false;
                self.followed_change = false;
                self.discovery = Some(Arc::new(Discovery::Failed));
                return self.discovery.clone();
            }
            self.followed_change = self.dirty_skills;
            self.verifier.cancel();
            self.skills.clear();
            self.dirty_skills = false;
            let request = self
                .cwd()
                .map(|cwd| {
                    if retry {
                        json!({"cwds":[cwd],"forceReload":true})
                    } else {
                        json!({"cwds":[cwd]})
                    }
                })
                .and_then(|params| self.request("skills/list", params));
            self.discovery = Some(Arc::new(match request {
                Ok(id) => {
                    self.verifier.account = Some(self.settings.account_revision);
                    self.skill_request = Some((id, Instant::now() + self.control_timeout));
                    Discovery::Loading
                }
                Err(_) => Discovery::Failed,
            }));
        }
        Some(
            self.discovery
                .get_or_insert_with(|| Arc::new(Discovery::Loading))
                .clone(),
        )
    }

    fn list_commands(&self) -> Vec<CommandDescriptor> {
        self.skills.iter().map(|s| s.command.clone()).collect()
    }

    fn set_model(&mut self, model: &str) -> Result<(), AdapterError> {
        if model.trim().is_empty() {
            return Err(failure("invalid_model", "Expected a model id", false));
        }
        self.settings.grant_revision += 1;
        self.settings.invalidate();
        self.model = Some(model.into());
        Ok(())
    }

    fn set_permission_mode(&mut self, mode: &str) -> Result<(), AdapterError> {
        if mode == "default" && self.session_id.is_some() {
            return Err(AdapterError::unsupported(
                "Restart the Codex thread to restore its default permissions",
            ));
        }
        self.permissions = PermissionSettings::parse(mode)?;
        self.approval = Default::default();
        self.permission = None;
        self.settings.grant_revision += 1;
        self.settings.invalidate();
        Ok(())
    }

    fn preflight_detach(&mut self) -> Option<crate::conversation::restore::RestoreFacts> {
        self.probe_detach()
    }

    fn shutdown(&mut self) -> Result<(), AdapterError> {
        // With a live skill lease a proxy-only detach would leave the reader
        // running after the lock is dropped. Request full service cleanup.
        if self.skill_lease.is_some() && self.managed.is_some() {
            self.shutdown_signal.request();
        }
        self.verifier.cancel();
        self.check_release();
        self.facts = None;
        self.release_client()?;
        self.settings.account_changed();
        self.settings.provider = None;
        self.subscription = None;
        self.account_check = None;
        self.session_id = None;
        self.permission = None;
        self.initialization = None;
        self.skill_session = false;
        self.sandbox_probe = None;
        self.plan_probe = None;
        self.profiles.clear();
        self.profile_probe = None;
        self.plan_presets = false;
        self.sandbox_ready = !cfg!(windows);
        self.goals = goals::Goals::default();
        self.image_echo = None;
        self.unknown_skill_deadline = None;
        self.start_unconfirmed = false;
        self.models.clear();
        self.skills.clear();
        self.skills_changed = false;
        self.discovery = None;
        self.skill_request = None;
        self.dirty_skills = false;
        self.followed_change = false;
        self.buffered.clear();
        self.events.clear();
        self.skill_lease = None;
        self.stream = Stream::default();
        self.requests = Requests::default();
        self.forms = Default::default();
        self.unmapped.clear();
        self.terminal_error = None;
        Ok(())
    }

    fn poll(&mut self, timeout: Duration) -> Result<Vec<EventEnvelope>, AdapterError> {
        if !self.events.is_empty() {
            return Ok(std::mem::take(&mut self.events));
        }
        if let Some(error) = &self.terminal_error {
            return Err(error.clone());
        }
        if self.process.is_none() {
            return Ok(Vec::new());
        }
        let deadline = Instant::now() + timeout.min(MAX_POLL_WAIT);
        for _ in 0..MAX_POLL_FRAMES {
            let next = match self.buffered.pop_front() {
                Some(frame) => Ok(Some(frame)),
                None => self.read(if self.events.is_empty() {
                    deadline.saturating_duration_since(Instant::now())
                } else {
                    Duration::ZERO
                }),
            };
            let result = match next {
                Ok(Some(frame)) => self.route(frame),
                Ok(None) => break,
                Err(error) => Err(error),
            };
            if let Err(error) = result {
                self.revoke_skills();
                if self.skill_lease.is_some() {
                    let events = std::mem::take(&mut self.events);
                    self.shutdown()?;
                    self.events = events;
                }
                self.terminal_error = Some(error.clone());
                if self.events.is_empty() {
                    return Err(error);
                }
                break;
            }
        }
        // A lost ACK normally reconciles via turn/started. If the peer stays
        // silent, stop it before unlocking; never infer completion from time.
        if self.unknown_skill_deadline.is_some_and(|until| Instant::now() >= until) {
            self.shutdown()?;
            return Err(failure(DELIVERY_UNKNOWN, "Unconfirmed skill turn", false));
        }
        self.poll_skills();
        Ok(std::mem::take(&mut self.events))
    }
}

fn catalog_entries<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], AdapterError> {
    value[field].as_array().map(Vec::as_slice).ok_or_else(|| {
        failure(
            "invalid_catalog",
            format!("Codex omitted catalog {field}"),
            false,
        )
    })
}
