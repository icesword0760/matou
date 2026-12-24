//! A card owns the listener. Only its worker can open an RPC client. The
//! owner never waits on the listener lock, including during startup.
use super::*;
use crate::conversation::{codex::PrivateService, restore::RestoreFacts};
use std::{path::{Path, PathBuf}, sync::{Arc, Mutex}};

mod api_route;
mod local_paths;
pub use local_paths::PathDestination;
mod terminal;
pub(crate) use terminal::Terminal;
use super::super::process::rendezvous;

fn empty_page(page: &Value) -> bool {
    page["data"].as_array().is_some_and(Vec::is_empty) && page.get("nextCursor") == Some(&Value::Null)
}

pub(super) fn unverified() -> AdapterError {
    failure("private_handoff_unverified", "无法核实 Codex 原会话与设置", false)
}

#[derive(PartialEq, Eq, Clone)]
struct Readback {
    facts: RestoreFacts,
    // Keep the actual roots and read restrictions, not just their count.
    sandbox: Value,
}

impl Readback {
    fn parse(reply: &Value, id: &str, cwd: &Path) -> Option<Self> {
        let thread = &reply["thread"];
        let permission = super::super::settings::permission_fact(reply, "sandbox")?;
        let facts = RestoreFacts::codex(id.into(), reply, Some(permission));
        if thread.get("status").is_some_and(|status| status["type"] == "active")
            || id.is_empty() || thread["id"] != id || facts.model.is_none() || facts.route.is_none()
            || thread["modelProvider"] != reply["modelProvider"]
            || !local_skill::same_path(cwd, thread["cwd"].as_str()?)
            || !local_skill::same_path(cwd, reply["cwd"].as_str()?)
            || !Self::known_sandbox(&reply["sandbox"])
            || !(reply.get("reasoningEffort")?.is_null() || facts.effort.is_some()) {
            return None;
        }
        Some(Self { facts, sandbox: reply["sandbox"].clone() })
    }

    fn known_sandbox(sandbox: &Value) -> bool {
        (matches!(
            sandbox["type"].as_str(),
            Some("readOnly" | "workspaceWrite")
        ) && sandbox["networkAccess"].is_boolean())
            || *sandbox == crate::protocol::CodexProfile::Unrestricted.policy()
    }

    fn updated(notice: &Value, id: &str, cwd: &Path) -> Option<Self> {
        let settings = &notice["threadSettings"];
        if notice["threadId"] != id || !local_skill::same_path(cwd, settings["cwd"].as_str()?) {
            return None;
        }
        let sandbox = &settings["sandboxPolicy"];
        if !Self::known_sandbox(sandbox) { return None; }
        let text = |v: &Value| v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned);
        let effort = match settings.get("effort")? {
            Value::Null => None,
            value => Some(text(value)?),
        };
        Some(Self {
            facts: RestoreFacts {
                provider: ProviderId::Codex,
                id: id.to_owned(),
                dsh_created: None,
                confirmed: true,
                cwd: Some(settings["cwd"].as_str()?.into()),
                route: Some(text(&settings["modelProvider"])?),
                token_source: None,
                model: Some(text(&settings["model"])?),
                effort,
                source: crate::conversation::restore::Source::Reply,
                permission: Some(super::super::settings::permission_fact(settings, "sandboxPolicy")?),
                network: sandbox["networkAccess"].as_bool(),
                read_scope: crate::conversation::restore::codex_read_scope(sandbox),
            },
            sandbox: sandbox.clone(),
        })
    }

    fn matches_idle(&self, thread: &Value, cwd: &Path) -> bool {
        thread["id"] == self.facts.id && thread["status"]["type"] == "idle"
            && thread["cwd"].as_str().is_some_and(|v| local_skill::same_path(cwd, v))
            && thread["modelProvider"].as_str() == self.facts.route.as_deref()
            && thread["model"].as_str() == self.facts.model.as_deref()
            && thread.get("reasoningEffort") == Some(&json!(self.facts.effort))
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Evidence {
    readback: Readback,
    route: Route,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Route {
    Subscription([String; 4]),
    Api(api_route::ApiRoute),
}

impl Route {
    pub(super) fn subscription(reply: &Value) -> Option<Self> {
        if reply["account"]["type"] != "chatgpt" || reply["requiresOpenaiAuth"] != true {
            return None;
        }
        let field = |v: &Value| {
            v.as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        };
        let routing = &reply["workspaceRouting"];
        Some(Self::Subscription([
            field(&reply["userId"])?,
            field(&routing["chatgptAccountId"])?,
            field(&routing["backendOrigin"])?,
            field(&routing["accountRoutingOverride"])?,
        ]))
    }

    // Background terminals have no reliable change notification. Check again
    // after the API route RPCs, both before release and on reattach.
    fn confirm_background(&self, read: impl FnOnce() -> Result<Value, AdapterError>) -> Result<(), AdapterError> {
        if matches!(self, Self::Api(_)) && !empty_page(&read()?) {
            return Err(unverified());
        }
        Ok(())
    }
}

fn unknown_account() -> AdapterError {
    failure("private_account_unverified", "无法核实原生账号路由", false)
}

#[derive(Default)]
struct ListenerState {
    // Only an unused thread needs a connection lease. Moving the handle
    // transfers the subscription and the sole right to start its first turn.
    reservation: Option<AppServer>,
    service: Option<PrivateService>,
    id: Option<String>,
    proxy_stopped: bool,
    generation: Option<u64>,
    prepared: Option<rendezvous::Once>,
    released: Option<Evidence>,
    // Never an admission receipt. Only a new read-only rollback probe can
    // compare this baseline with the original listener after a failed attach.
    rollback: Option<Evidence>,
}

pub(crate) struct ManagedCodex {
    launch: CodexLaunch,
    spec: StartSpec,
    root: PathBuf,
    route_salt: uuid::Uuid,
    state: Mutex<ListenerState>,
}

impl ManagedCodex {
    pub(crate) fn active(&self) -> bool {
        self.state.try_lock().is_ok_and(|state| state.id.is_some())
    }

    fn attach(
        &self,
        spec: &StartSpec,
        expected: Option<&str>,
        timeout: Duration,
        resume_approval: Option<usize>,
    ) -> Result<Option<AppServer>, AdapterError> {
        if spec.card_id != self.spec.card_id
            || spec.cwd != self.spec.cwd
            || spec.provider != ProviderId::Codex
        {
            return Err(unverified());
        }
        let mut state = self.state.try_lock().map_err(|_| unverified())?;
        if state.service.is_none() {
            if expected.is_some() || state.id.is_some() {
                return Err(unverified());
            }
            // Unsupported legacy commands still use the existing stdio path.
            // Once a native listener is attempted, never spawn another server.
            if !PrivateService::supported(&self.launch, &self.root) {
                return Ok(None);
            }
            // The prepared environment is complete. Never merge changed globals into a proxy.
            let mut frozen = self.launch.clone();
            frozen.inherit_env = false;
            state.service = Some(PrivateService::start_prepared(
                frozen, &spec.cwd, &self.root, timeout, resume_approval,
            )?);
        } else if expected.is_none() || state.id.as_deref() != expected || !state.proxy_stopped {
            return Err(unverified());
        }
        state.generation = Some(spec.generation);
        state.proxy_stopped = false;
        if let Some(server) = state.reservation.take() {
            return Ok(Some(server));
        }
        let result = state
            .service
            .as_mut()
            .ok_or_else(unverified)?
            .attach(timeout)
            .map(Some);
        // A failed pipe setup may already have reaped its proxy. remote()
        // requires exclusive ownership, an unsealed listener and a live child.
        if result.is_err() && state.service.as_mut().is_some_and(|s| s.remote().is_ok()) {
            state.proxy_stopped = true;
        }
        result
    }

    pub(crate) fn proxy_stopped(&self) -> bool {
        self.state.try_lock().is_ok_and(|s| s.proxy_stopped)
    }

    // Runs off the owner thread. Never publish this adapter or dispatch user
    // input. The terminal will independently verify its own resume as usual.
    pub(crate) fn prepare_rollback(self: &Arc<Self>, facts: &RestoreFacts) -> bool {
        let generation = {
            let Ok(mut state) = self.state.lock() else { return false; };
            let Some(generation) = state.generation else { return false; };
            if !state.proxy_stopped || state.service.is_none() || state.id.as_ref() != Some(&facts.id) {
                return false;
            }
            state.prepared = None;
            let baseline = state.rollback.take().or_else(|| state.released.take());
            state.released = None;
            state.rollback = baseline.filter(|e| e.readback.facts == *facts);
            if state.rollback.is_none() { return false; }
            generation
        };
        let mut probe = CodexAdapter::attach_card(self.clone());
        probe.set_generation(generation);
        probe.managed.as_mut().unwrap().rollback_probe = true;
        let verified = probe.resume(facts.id.clone()).is_ok() && probe.probe_detach().as_ref() == Some(facts);
        probe.shutdown().is_ok() && verified && self.released(facts) && self.terminal_launch(facts).is_some()
    }
}

pub(super) struct Connection {
    card: Arc<ManagedCodex>,
    // Present only on first connect to a new listener after orderly exit.
    // A live transfer instead requires a matching release from the same service.
    saved_thread: Option<String>,
    confirmed: Option<Readback>,
    revision: u64,
    account: uuid::Uuid,
    checked: Option<Evidence>,
    rollback_probe: bool,
}

fn initial_codex_profile(mode: &str) -> Option<crate::protocol::CodexProfile> {
    use crate::protocol::CodexProfile;
    match crate::codex_permissions::normalize_mode(mode)? {
        "readOnly" => Some(CodexProfile::ReadOnly),
        "askForApproval" => Some(CodexProfile::Workspace),
        "unrestrictedAsk" => Some(CodexProfile::Unrestricted),
        "fullAccess" => Some(CodexProfile::FullAccess),
        _ => None,
    }
}

impl CodexAdapter {
    pub(crate) fn managed(
        launch: CodexLaunch,
        spec: StartSpec,
        root: PathBuf,
    ) -> (Self, Arc<ManagedCodex>) {
        #[cfg(target_os = "macos")]
        let launch = {
            let mut launch = launch;
            PrivateService::resolve_executable(&mut launch);
            launch
        };
        let card = Arc::new(ManagedCodex {
            launch,
            spec,
            root,
            route_salt: uuid::Uuid::new_v4(),
            state: Mutex::default(),
        });
        (Self::attach_card(card.clone()), card)
    }

    pub(crate) fn attach_card(card: Arc<ManagedCodex>) -> Self {
        let mut client = Self::new(card.launch.clone(), card.spec.clone());
        client.managed = Some(Connection {
            card,
            saved_thread: None,
            confirmed: None,
            revision: 0,
            account: Default::default(),
            checked: None,
            rollback_probe: false,
        });
        client
    }

    pub(crate) fn restore_saved_thread(&mut self, id: String) {
        self.managed.as_mut().expect("new managed card").saved_thread = Some(id);
    }

    pub(crate) fn reserve_thread(&mut self, facts: RestoreFacts) {
        self.reservation = Some(facts);
    }

    // thread/start has no collaboration-mode parameter. Re-enter an explicitly
    // saved plan only after every other fact has been read back on the new ID.
    pub(super) fn restore_reserved_plan(&mut self, mut saved: RestoreFacts) -> Result<(), AdapterError> {
        use crate::protocol::PermissionFact;
        let Some(PermissionFact::Codex { ref mut plan, .. }) = saved.permission else { return Ok(()) };
        let restore_plan = *plan;
        let fresh_sibling = saved.id.is_empty();
        if !restore_plan && !fresh_sibling {
            return Ok(());
        }
        *plan = false;
        let live = self.live_meta().ok_or_else(unverified)?;
        saved.id.clone_from(&live.session_id);
        if self.facts.as_ref() != Some(&saved) {
            return Err(unverified());
        }
        if !restore_plan { return Ok(()) }
        if !self.approval.available() { return Err(unverified()); }
        let presets = self.rpc("collaborationMode/list", json!({}), self.control_timeout, "plan_unverified")?;
        self.plan_presets = approval::has_plan_presets(&presets);
        let op = CheckedOperation::session_plan(
            live.clone(), "restore-plan".into(), self.material_scope(), false,
        );
        self.change_policy(&op, &live)?;
        Ok(())
    }

    pub(super) fn open_client(
        &mut self,
        expected: Option<&str>,
    ) -> Result<AppServer, AdapterError> {
        if let Some(connection) = &self.managed {
            let existing = match connection.saved_thread.as_deref() {
                Some(id) if expected == Some(id) && !id.is_empty() => None,
                Some(_) => return Err(unverified()),
                None => expected,
            };
            if let Some(client) =
                connection
                    .card
                    .attach(&self.spec, existing, self.startup_timeout, self.resume_approval_index(expected))?
            {
                return Ok(client);
            }
            // The owner launched this worker. An npm wrapper can require a
            // dedicated stdio process instead of the reconnectable listener.
            self.owned_stdio = true;
            self.managed = None;
        }
        if let Some(index) = self.resume_approval_index(expected) {
            // 0.169.1 accepts `untrusted` in thread/resume but exits with
            // status 2 if given the same policy as a CLI flag. Keep the
            // original read-only sandbox and pass just the policy by RPC.
            let mut launch = self.launch.clone();
            launch.args.drain(index..index + 2);
            return AppServer::spawn(&launch, &self.spec.cwd);
        }
        AppServer::spawn(&self.launch, &self.spec.cwd)
    }

    fn resume_approval_index(&self, expected: Option<&str>) -> Option<usize> {
        expected?;
        if self.managed.as_ref().is_some_and(|c| c.saved_thread.is_none()) { return None; }
        self.launch.args.windows(2).position(|pair| {
            pair[0] == "--ask-for-approval" && pair[1] == "untrusted"
        })
    }

    pub(super) fn thread_params(&self, expected: Option<&str>) -> Result<Value, AdapterError> {
        let mut params = json!({"cwd":self.cwd()?});
        if let Some(id) = expected {
            params["threadId"] = json!(id);
        }
        if expected.is_none() || self.managed.as_ref().is_none_or(|c| c.saved_thread.is_some()) {
            if let Some(model) = &self.model {
                params["model"] = json!(model);
            }
            if expected.is_none()
                && self.reservation.is_none()
                && let Some(profile) = self
                    .launch
                    .settings
                    .get("permissionMode")
                    .and_then(Value::as_str)
                    .and_then(initial_codex_profile)
            {
                params["permissions"] = json!(profile.cli_profile_id());
                params["approvalPolicy"] = json!(profile.approval());
                params["approvalsReviewer"] = json!("user");
            }
            self.permissions.apply(&mut params, false);
            if let Some(saved) = &self.reservation {
                if expected.is_some()
                    || (self.managed.is_none() && !self.owned_stdio)
                    || saved.provider != ProviderId::Codex
                {
                    return Err(unverified());
                }
                params["model"] = json!(saved.model.as_ref().ok_or_else(unverified)?);
                if let Some(effort) = &saved.effort {
                    params["config"] = json!({ "model_reasoning_effort":effort });
                }
                if let Some(profile) = saved.permission.and_then(|p| p.codex_profile())
                    && saved.network == profile.network()
                    && saved.read_scope == profile.read_scope()
                {
                    params["permissions"] = json!(profile.cli_profile_id());
                    params["approvalPolicy"] = json!(profile.approval());
                    params["approvalsReviewer"] = json!("user");
                } else if saved
                    .permission
                    .is_some_and(crate::protocol::PermissionFact::is_codex_yolo)
                {
                    if saved.network != crate::protocol::CodexProfile::Unrestricted.network()
                        || saved.read_scope
                            != crate::protocol::CodexProfile::Unrestricted.read_scope()
                    {
                        return Err(unverified());
                    }
                    params["sandbox"] = json!("danger-full-access");
                    params["approvalPolicy"] = json!("never");
                }
                if saved.permission.and_then(|p| p.plan_change(ProviderId::Codex))
                    .is_some_and(|(mode, _)| mode == "untrusted")
                {
                    if saved.network != Some(false) || saved.read_scope.is_none() {
                        return Err(unverified());
                    }
                    params["approvalPolicy"] = json!("untrusted");
                }
            }
            if self.resume_approval_index(expected).is_some() {
                if params.get("approvalPolicy").is_some_and(|value| value != "untrusted") {
                    return Err(unverified());
                }
                params["approvalPolicy"] = json!("untrusted");
            }
        }
        Ok(params)
    }

    pub(super) fn observe_handshake(
        &mut self,
        id: &str,
        reply: &Value,
    ) -> Result<(), AdapterError> {
        if let Some(connection) = &mut self.managed {
            let mut state = connection.card.state.try_lock().map_err(|_| unverified())?;
            if state.id.as_deref().is_some_and(|bound| bound != id) {
                return Err(unverified());
            }
            state.id = Some(id.to_owned());
            connection.confirmed = Readback::parse(reply, id, &self.spec.cwd);
            connection.revision = self.settings.grant_revision;
            connection.account = self.settings.account_revision;
            connection.checked = None;
        }
        Ok(())
    }

    fn idle_for_detach(&mut self) -> Result<(), AdapterError> {
        if self.skill_lease.is_some() || self.unknown_skill_deadline.is_some()
            || self.terminal_error.is_some()
            || !self.drain_available()?
            || self.account_check.is_some()
            || self.stream.root.is_some()
            || self.requests.has_pending()
            || self.start_unconfirmed
        {
            return Err(unverified());
        }
        Ok(())
    }

    fn managed_route(&mut self, thread: &Value) -> Result<Route, AdapterError> {
        let revision = self.settings.account_revision;
        let reply = self.rpc(
            "account/read", json!({"refreshToken":false}), self.control_timeout, "account_timeout",
        ).map_err(|_| unknown_account())?;
        if self.settings.account_revision != revision {
            return Err(unverified());
        }
        if reply["account"]["type"] == "chatgpt" && reply["requiresOpenaiAuth"] == true {
            // Admission runs before Ready, so there is no public model-menu
            // grant to rotate. Pin two native reads to this account revision.
            let route = Route::subscription(&reply).ok_or_else(unknown_account)?;
            let check = self
                .rpc(
                    "account/read",
                    json!({"refreshToken":false}),
                    self.control_timeout,
                    "account_timeout",
                )
                .map_err(|_| unknown_account())?;
            if self.settings.account_revision != revision
                || self.account_check.is_some()
                || self.subscription.as_ref() != Some(&route)
                || Route::subscription(&check).as_ref() != Some(&route)
            {
                return Err(unknown_account());
            }
            return Ok(route);
        }
        if !api_route::explicit_api(&reply) {
            return Err(unknown_account());
        }
        let config = self.rpc(
            "config/read", json!({"cwd":self.cwd()?,"includeLayers":false}),
            self.control_timeout, "config_timeout",
        ).map_err(|_| unknown_account())?;
        let card = &self.managed.as_ref().ok_or_else(unverified)?.card;
        let state = card.state.try_lock().map_err(|_| unverified())?;
        if state.service.is_none() || state.proxy_stopped || state.id.as_deref() != Some(self.thread()?)
            || self.settings.account_revision != revision
        {
            return Err(unverified());
        }
        drop(state);
        card.api_route(&reply, &config["config"], thread, &self.spec, self.generation)
            .map(Route::Api).ok_or_else(unknown_account)
    }

    fn evidence(&mut self) -> Result<Evidence, AdapterError> {
        self.idle_for_detach()?;
        let id = self.thread()?.to_owned();
        let revision = self
            .process
            .as_ref()
            .and_then(AppServer::observations)
            .ok_or_else(unverified)?
            .revision;
        let goal = self.rpc(
            "thread/goal/get",
            json!({"threadId":id}),
            self.control_timeout,
            "goal_timeout",
        )?;
        if goal.get("goal") != Some(&Value::Null) {
            return Err(unverified());
        }
        for method in ["thread/queue/list", "thread/backgroundTerminals/list"] {
            let page = self.rpc(
                method,
                json!({"threadId":id,"limit":1}),
                self.control_timeout,
                "activity_timeout",
            )?;
            if !empty_page(&page) {
                return Err(unverified());
            }
        }
        let reply = self.rpc(
            "thread/read",
            json!({"threadId":id,"includeTurns":false}),
            self.control_timeout,
            "read_timeout",
        )?;
        self.idle_for_detach()?;
        let previous = self.settings.account_revision;
        let route = self.managed_route(&reply["thread"])?;
        let account_revision = self.settings.account_revision;
        route.confirm_background(|| self.rpc(
            "thread/backgroundTerminals/list", json!({"threadId":id,"limit":1}),
            self.control_timeout, "activity_timeout",
        ))?;
        self.idle_for_detach()?;
        if account_revision != self.settings.account_revision {
            return Err(unverified());
        }
        let connection = self.managed.as_mut().ok_or_else(unverified)?;
        let observations = self
            .process
            .as_ref()
            .and_then(AppServer::observations)
            .ok_or_else(unverified)?;
        let readback = if self.settings.grant_revision == connection.revision {
            connection.confirmed.clone()
        } else {
            observations
                .settings
                .as_ref()
                .and_then(|v| Readback::updated(v, &id, &self.spec.cwd))
        }
        .ok_or_else(unverified)?;
        if previous != connection.account
            || observations.revision != revision
            || self.permission != readback.facts.permission
            || !readback.matches_idle(&reply["thread"], &self.spec.cwd)
        {
            return Err(unverified());
        }
        connection.account = self.settings.account_revision;
        Ok(Evidence { readback, route })
    }

    pub(super) fn verify_attach(&mut self) -> Result<(), AdapterError> {
        let Some(connection) = &mut self.managed else {
            return Ok(());
        };
        if let Some(id) = connection.saved_thread.take() {
            // The owner compares the full persisted baseline before admitting
            // Ready, history, settings or input. There was no live writer.
            let readback = connection.confirmed.as_ref().ok_or_else(unverified)?;
            return (readback.facts.id == id && self.session_id.as_ref() == Some(&id))
                .then_some(()).ok_or_else(unverified);
        }
        let rollback_probe = connection.rollback_probe;
        let source = {
            let mut state = connection.card.state.try_lock().map_err(|_| unverified())?;
            if rollback_probe { state.rollback.take() } else { state.released.take() }
        }.ok_or_else(|| failure("private_source_unverified", "未核实原写入方，不能恢复输入", false))?;
        if connection.confirmed.as_ref() != Some(&source.readback) {
            return Err(unverified());
        }
        // Like the native relay, fence the 0.169.1 initial goal snapshot
        // before checking for changes during the full idle/readback probe.
        let current = self.rpc("thread/goal/get", json!({"threadId":source.readback.facts.id}),
            self.control_timeout, "goal_timeout").and_then(|reply| {
                if reply.get("goal") != Some(&Value::Null) { return Err(unverified()); }
                self.evidence()
            });
        match current {
            Ok(current) if current == source => (),
            Ok(_) => return Err(unverified()), // A proven mismatch is final.
            Err(error) => {
                if !rollback_probe {
                    let connection = self.managed.as_ref().unwrap();
                    connection.card.state.try_lock().map_err(|_| unverified())?.rollback = Some(source);
                }
                return Err(error);
            }
        }
        if rollback_probe {
            self.managed.as_mut().unwrap().checked = Some(source);
        }
        self.model = None;
        self.permissions = Default::default();
        Ok(())
    }

    pub(super) fn probe_detach(&mut self) -> Option<RestoreFacts> {
        let previous = self.managed.as_mut()?.checked.take();
        let source = self.evidence().ok()?;
        let facts = source.readback.facts.clone();
        let connection = self.managed.as_mut()?;
        let mut state = connection.card.state.try_lock().ok()?;
        // A second probe runs under the input freeze. It must see the same
        // full sandbox and route, not just the reduced facts shown to the owner.
        if previous.as_ref().is_some_and(|old| old != &source) {
            state.prepared = None;
            return None;
        }
        if self.skill_session {
            if previous.is_none() || state.prepared.is_none() {
                state.prepared = Some(rendezvous::Once::bind(state.service.as_ref()?).ok()?);
            }
        } else {
            state.prepared = None;
        }
        connection.checked = Some(source);
        Some(facts)
    }

    pub(super) fn check_release(&mut self) {
        let Some(checked) = self.managed.as_mut().and_then(|c| c.checked.take()) else {
            return;
        };
        if !self.shutdown_signal.requested() && self.evidence().is_ok_and(|now| now == checked) {
            self.managed.as_mut().unwrap().checked = Some(checked);
        }
    }

    pub(super) fn release_client(&mut self) -> Result<(), AdapterError> {
        let Some(mut server) = self.process.take() else {
            return Ok(());
        };
        if !self.shutdown_signal.requested()
            && server.reservation().is_some()
            && let Some(connection) = &self.managed
            && connection.checked.is_some()
        {
            let mut state = connection.card.state.lock().map_err(|_| unverified())?;
            if state.reservation.is_some() {
                return Err(unverified());
            }
            state.reservation = Some(server);
        } else {
            server.shutdown()?;
        }
        self.record_release()
    }

    pub(super) fn record_release(&mut self) -> Result<(), AdapterError> {
        if let Some(connection) = &mut self.managed {
            let mut state = connection.card.state.try_lock().map_err(|_| unverified())?;
            // Handshake may have failed before verify_attach ran at all.
            if !connection.rollback_probe && state.released.is_some() {
                state.rollback = state.released.take();
            }
            state.released = connection.checked.take();
            if state.released.is_some() || connection.rollback_probe || self.shutdown_signal.requested() {
                state.rollback = None;
            } else {
                state.prepared = None;
            }
            state.proxy_stopped = true;
            // Close the server on the cleanup worker, not on the owner thread.
            if self.shutdown_signal.requested() {
                let service = state.service.take();
                drop(state);
                drop(service);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn reply() -> Value {
        json!({"thread":{"id":"t","cwd":"project","modelProvider":"local"},
            "cwd":"project","model":"test","modelProvider":"local","reasoningEffort":null,
            "sandbox":{"type":"readOnly","networkAccess":false},
            "approvalPolicy":"untrusted","approvalsReviewer":"user"})
    }

    #[test]
    fn quit15_failed_attach_keeps_source_for_recheck_only_after_shutdown() {
        let (mut client, card) = CodexAdapter::managed(CodexLaunch::default(), StartSpec {
            provider: ProviderId::Codex, card_id: "isolated".into(), generation: 1, cwd: "project".into(),
        }, "root".into());
        let source = Evidence {
            readback: Readback::parse(&reply(), "t", Path::new("project")).unwrap(),
            route: Route::Subscription(Default::default()),
        };
        card.state.lock().unwrap().released = Some(source.clone());
        client.observe_handshake("t", &reply()).unwrap();
        assert!(client.verify_attach().is_err());
        assert!(!card.released(&source.readback.facts));
        client.record_release().unwrap();
        let state = card.state.lock().unwrap();
        assert!(state.proxy_stopped);
        assert!(state.released.is_none());
        assert!(state.rollback.as_ref() == Some(&source));
        assert!(state.prepared.is_none());
    }

    #[test]
    fn quit15_changed_resume_cannot_seed_rollback_even_if_live_read_fails() {
        let (mut client, card) = CodexAdapter::managed(CodexLaunch::default(), StartSpec {
            provider: ProviderId::Codex, card_id: "isolated".into(), generation: 1, cwd: "project".into(),
        }, "root".into());
        let original = Readback::parse(&reply(), "t", Path::new("project")).unwrap();
        card.state.lock().unwrap().released = Some(Evidence {
            readback: original, route: Route::Subscription(Default::default()),
        });
        let mut changed = reply();
        changed["model"] = json!("changed");
        client.observe_handshake("t", &changed).unwrap();
        assert!(client.verify_attach().is_err());
        client.record_release().unwrap();
        let state = card.state.lock().unwrap();
        assert!(state.proxy_stopped && state.released.is_none() && state.rollback.is_none());
    }

    #[test]
    fn handoff_refuses_active_resume() {
        let mut v = reply();
        let parse = |v:&Value| Readback::parse(v, v["thread"]["id"].as_str().unwrap(), Path::new(v["cwd"].as_str().unwrap()));
        assert!(parse(&v).is_some());
        v["thread"]["status"] = json!({"type":"active"});
        assert!(parse(&v).is_none());
    }

    #[test]
    fn unresolved_skill_never_qualifies_as_idle() {
        let mut client = CodexAdapter::new(CodexLaunch::default(), StartSpec {
            provider: ProviderId::Codex, card_id: "isolated".into(), generation: 1, cwd: "project".into(),
        });
        client.unknown_skill_deadline = Some(Instant::now());
        assert_eq!(client.idle_for_detach().unwrap_err().code, "private_handoff_unverified");
    }

    #[test]
    fn managed_readback_never_fills_missing_fields_or_assumes_no_effort() {
        let parse = |v: &Value| Readback::parse(v, "t", Path::new("project"));
        let original = parse(&reply()).unwrap();
        for missing in ["cwd", "thread", "sandbox", "approvalPolicy", "approvalsReviewer", "model",
            "modelProvider", "reasoningEffort"] {
            let mut changed = reply();
            changed.as_object_mut().unwrap().remove(missing);
            assert!(parse(&changed).is_none(), "{missing}");
        }
        for field in ["id", "cwd", "modelProvider"] {
            let mut changed = reply();
            changed["thread"][field] = json!("other");
            assert!(parse(&changed).is_none());
        }
        let mut changed = reply();
        changed["sandbox"].as_object_mut().unwrap().remove("networkAccess");
        assert!(parse(&changed).is_none());
        for (field, value) in [("reasoningEffort", "high"), ("approvalPolicy", "never"), ("model", "other")] {
            let mut changed = reply();
            changed[field] = json!(value);
            assert!(parse(&changed).unwrap() != original);
        }
    }

    #[test]
    fn restored_untrusted_policy_uses_the_thread_not_the_cli_argument() {
        let spec = StartSpec { card_id: "c".into(), provider: ProviderId::Codex, generation: 4, cwd: "root".into() };
        let mut launch = CodexLaunch::default();
        launch.args = ["--ask-for-approval", "untrusted", "--sandbox", "read-only"].map(Into::into).to_vec();
        let client = CodexAdapter::new(launch, spec);
        let params = client.thread_params(Some("original")).unwrap();
        assert_eq!(params["approvalPolicy"], "untrusted");
        assert_eq!(params["threadId"], "original");
        assert!(client.thread_params(None).unwrap().get("approvalPolicy").is_none());
    }

    #[test]
    fn managed_resume_does_not_apply_stale_permissions_or_model() {
        let spec = StartSpec { card_id: "id".into(), provider: ProviderId::Codex, generation: 1, cwd: "project".into() };
        let (mut client, _) = CodexAdapter::managed(CodexLaunch::default(), spec, "root".into());
        client.model = Some("stale".into());
        client.permissions = PermissionSettings::parse("fullAccess").unwrap();
        assert_eq!(client.thread_params(Some("t")).unwrap(), json!({"threadId":"t","cwd":"project"}));
        client.managed = None;
        assert_eq!(client.thread_params(Some("t")).unwrap()["model"], "stale");
    }

    #[test]
    fn fresh_thread_start_applies_default_permission_mode_without_affecting_resume() {
        let spec = StartSpec {
            card_id: "new-card".into(),
            provider: ProviderId::Codex,
            generation: 1,
            cwd: "project".into(),
        };
        for (mode, expected_profile, expected_approval) in [
            ("fullAccess", ":danger-full-access", "never"),
            (":full-access", ":danger-full-access", "never"),
            ("unrestrictedAsk", ":danger-full-access", "on-request"),
            ("askForApproval", ":workspace", "on-request"),
            ("readOnly", ":read-only", "on-request"),
        ] {
            let mut launch = CodexLaunch::default();
            launch.settings = json!({"permissionMode": mode});
            let client = CodexAdapter::new(launch, spec.clone());
            let fresh = client.thread_params(None).unwrap();
            assert_eq!(fresh["permissions"], expected_profile, "mode={mode}");
            assert_eq!(fresh["approvalPolicy"], expected_approval, "mode={mode}");
            assert_eq!(fresh["approvalsReviewer"], "user", "mode={mode}");

            // Resuming an existing thread must never overwrite its saved policy
            // with the new-card default permissionMode.
            let resumed = client.thread_params(Some("existing-thread")).unwrap();
            assert!(resumed.get("permissions").is_none(), "mode={mode}");
            assert!(resumed.get("approvalPolicy").is_none(), "mode={mode}");
        }

        let mut default_launch = CodexLaunch::default();
        default_launch.settings = json!({"permissionMode": "default"});
        let default_client = CodexAdapter::new(default_launch, spec);
        let fresh = default_client.thread_params(None).unwrap();
        assert!(fresh.get("permissions").is_none());
        assert!(fresh.get("approvalPolicy").is_none());
    }
    #[test]
    #[ignore = "requires a native CLI and network isolation; never uses a real account"]
    fn managed_native_settings_only_reopen_preserves_effort_policy_and_plan() {
        use crate::protocol::OperationOutcome;
        let (mut launch, home, root) = crate::conversation::codex::process::isolated_launch();
        launch.args = ["-c", "check_for_update_on_startup=false",
            "--ask-for-approval", "on-request", "--sandbox", "read-only"]
            .into_iter().map(Into::into).collect();
        let spec = StartSpec {
            provider: ProviderId::Codex, card_id: "isolated".into(), generation: 1,
            cwd: home.path().into(),
        };
        let (mut first, card) = CodexAdapter::managed(launch.clone(), spec.clone(), root.clone());
        first.start(spec.clone()).unwrap();
        assert!(card.active());
        first.refresh_model_options().unwrap();
        assert!(first.approval.available(), "missing startup policy {:?}", first.permission);
        assert!(first.plan_presets, "missing native plan presets");
        let policy = first.permission;
        let grants = first.settings.grant_revision;
        let menu = first.reasoning_options().unwrap();
        let value = menu.values.iter().find(|v| **v != menu.current).unwrap().clone();
        let expected = first.approval.model_choice(&first.model_options().unwrap().current, &value).unwrap();
        let op = CheckedOperation::model(first.live_meta().unwrap(), "m".into(), &menu, value.clone());
        first.execute_checked(&op).unwrap();
        assert_eq!(first.model_result(&op), Some(OperationOutcome::Applied));
        assert_eq!(first.settings.grant_revision, grants + 2);
        assert_eq!(first.permission, policy);
        let notice = first.process.as_ref().unwrap().observations().unwrap().settings.as_ref().unwrap();
        assert!(expected.confirms(first.thread().unwrap(), notice), "unexpected settings {notice}");
        assert!(first.codex_plan_change());
        let op = CheckedOperation::permission(first.live_meta().unwrap(), "a".into(),
            first.material_scope(), first.permission_fact().unwrap());
        first.execute_checked(&op).unwrap();
        let op = CheckedOperation::session_plan(first.live_meta().unwrap(), "p".into(),
            first.material_scope(), false);
        first.execute_checked(&op).unwrap();
        let mut saved = first.restore_facts().unwrap();
        assert_eq!(saved.effort.as_ref(), Some(&value));
        assert_eq!(saved.permission.unwrap().planning(), Some(true));
        assert_eq!(saved.permission.unwrap().plan_change(ProviderId::Codex).unwrap().0, "untrusted");
        first.shutdown().unwrap();
        drop((first, card));
        let (mut next, _card) = CodexAdapter::managed(launch, spec.clone(), root);
        next.reserve_thread(saved.clone());
        saved.id = next.start(spec).unwrap();
        assert_eq!(next.restore_facts().unwrap(), saved);
        assert!(next.codex_plan_change());
        assert_eq!(next.stream.turns_started, 0);
        next.shutdown().unwrap();
    }

    #[test]
    #[ignore = "requires a native CLI and network isolation; never uses a real account"]
    fn managed_native_adapter_rechecks_on_same_listener() {
        use crate::conversation::{Adapter, ProviderId, StartSpec, codex::CodexAdapter};
        let (mut launch, home, root) = crate::conversation::codex::process::isolated_launch();
        launch.args = [
            "-c",
            "check_for_update_on_startup=false",
            "-c",
            "model_reasoning_effort=\"medium\"",
            "--ask-for-approval",
            "on-request",
            "--sandbox",
            "read-only",
        ]
        .into_iter()
        .map(Into::into)
        .collect();
        let spec = StartSpec {
            provider: ProviderId::Codex,
            card_id: "isolated".into(),
            generation: 1,
            cwd: home.path().into(),
        };
        let (mut original, card) = CodexAdapter::managed(launch, spec.clone(), root);
        let id = original.start(spec).unwrap();
        assert!(card.active());
        let first = original.restore_facts().unwrap();
        assert_eq!(first.effort.as_deref(), Some("medium"));
        assert!(matches!(first.permission, Some(crate::protocol::PermissionFact::Codex {
            approval: crate::protocol::ApprovalPolicy::OnRequest,
            sandbox: crate::protocol::SandboxScope::ReadOnly, ..
        })));
        // An empty thread has no durable transcript. Seed only this disposable
        // test home through the native API, without making a model request.
        original.rpc("thread/inject_items", json!({"threadId":id,"items":[{
            "type":"message","role":"user","content":[{"type":"input_text","text":"offline sample"}]
        }]}), Duration::from_secs(3), "seed_timeout").unwrap();
        original
            .rpc(
                "thread/settings/update",
                json!({"threadId":id, "approvalPolicy":"untrusted", "effort":"high"}),
                Duration::from_secs(3),
                "settings_timeout",
            )
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        let source = loop {
            original.poll(Duration::from_millis(20)).unwrap();
            let observed = original.process.as_ref().unwrap().observations().unwrap();
            if let Some(notice) = observed.settings.as_ref() {
                break Readback::updated(notice, &id, home.path())
                    .expect("complete settings notification");
            }
            assert!(Instant::now() < deadline);
        };
        assert_eq!(source.facts.effort.as_deref(), Some("high"));
        assert!(matches!(
            source.facts.permission,
            Some(crate::protocol::PermissionFact::Codex {
                approval: crate::protocol::ApprovalPolicy::Untrusted,
                ..
            })
        ));
        let error = original.evidence().err().expect("no account in isolated home");
        assert_eq!(error.code, "private_account_unverified", "{}", error.message);
        assert!(original.preflight_detach().is_none());
        let mut next = CodexAdapter::attach_card(card);
        assert!(next.resume(id.clone()).is_err());
        original.shutdown().unwrap();
        assert!(next.resume("different".into()).is_err());
        // This error is produced only *after* a successful thread/resume of the
        // correct thread. No account evidence means no Ready, even on success.
        let error = next.resume(id).unwrap_err();
        assert_eq!(error.code, "private_source_unverified", "{}", error.message);
        let target = next
            .managed
            .as_ref()
            .unwrap()
            .confirmed
            .as_ref()
            .expect("native thread/resume reply");
        assert!(
            target == &source,
            "native resume changed the confirmed settings"
        );
        assert!(next.poll(Duration::ZERO).unwrap().is_empty());
        assert!(next.restore_facts().is_none());
    }

    #[test]
    fn managed_busy_or_indeterminate_pages_block_detach() {
        assert!(empty_page(&json!({"data":[],"nextCursor":null})));
        for page in [json!({"data":[]}),json!({"data":[{}]}),json!({"data":[],"nextCursor":"more"}),json!({}),json!({"data":null})] {
            assert!(!empty_page(&page));
        }
    }

    #[test]
    fn managed_permission_change_requires_complete_same_thread_notice() {
        let mut notice = json!({"threadId":"t", "threadSettings":{
            "cwd":"project", "model":"test", "modelProvider":"local", "effort":"high",
            "sandboxPolicy":{"type":"readOnly","networkAccess":false},
            "approvalPolicy":"untrusted", "approvalsReviewer":"user"}});
        let current = |v: &Value| Readback::updated(v, "t", Path::new("project"));
        assert_eq!(current(&notice).unwrap().facts.effort.as_deref(), Some("high"));
        notice["threadId"] = json!("other");
        assert!(current(&notice).is_none());
        notice["threadId"] = json!("t");
        notice["threadSettings"].as_object_mut().unwrap().remove("effort");
        assert!(current(&notice).is_none());
    }
}
