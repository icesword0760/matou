//! A status line is emitted by the native interactive client, not the ACP
//! client. Only the former identifies the live execution mode of that PTY.
use crate::{
    antigravity_catalog::{self as catalog, Catalog, RecoveryCandidate},
    antigravity_launch::{self as launch, LaunchInput, LaunchMode, LaunchPlan, PermissionMode},
    conversation::{
        ProviderId,
        restore::{self, Baseline, RestoreFacts},
    },
    protocol::{AgMode, PermissionFact::Antigravity, RestoreStatus},
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    time::{Instant, SystemTime},
};

pub(crate) type Environment = BTreeMap<OsString, OsString>;

pub(crate) fn permission(facts: &RestoreFacts) -> Option<PermissionMode> {
    match facts.permission? {
        Antigravity(AgMode::BypassPermissions) => Some(PermissionMode::BypassPermissions),
        Antigravity(AgMode::Auto) => Some(PermissionMode::Auto),
        Antigravity(AgMode::AcceptEdits) => Some(PermissionMode::AcceptEdits),
        Antigravity(AgMode::Plan) => Some(PermissionMode::Plan),
        Antigravity(AgMode::Default) => Some(PermissionMode::Ask),
        _ => None,
    }
}

// The TUI reports a display name in both structured model fields. Only
// compare unambiguous names from the ACP catalog. Never parse the screen.
const MODELS: &[(&str, &str)] = &[
    ("gemini-3.1-pro", "Gemini 3.1 Pro"),
    ("gemini-3.6-flash", "Gemini 3.6 Flash"),
    ("gemini-3.7-flash", "Gemini 3.7 Flash"),
    ("gemini-3.8-flash", "Gemini 3.8 Flash"),
    ("gemini-4-neon", "Gemini 4 Neon"),
    ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
    ("gemini-4-carbon", "Gemini 4 Carbon"),
    ("gemini-4-argon", "Gemini 4 Argon"),
];

fn effort_suffix(model: &str, effort: &str) -> Option<&'static str> {
    match effort {
        "low" => Some(" (Low)"),
        "medium" if model != "gemini-3.1-pro" => Some(" (Medium)"),
        "high" => Some(" (High)"),
        "xhigh" if matches!(model, "gemini-4-neon" | "gemini-4-hydrogen") => Some(" (XHigh)"),
        _ => None,
    }
}

pub(crate) fn supported(facts: &RestoreFacts) -> bool {
    supported_profile(facts, false)
}

pub(crate) fn supported_profile(facts: &RestoreFacts, managed_gateway: bool) -> bool {
    let base = facts.provider == ProviderId::Antigravity
        && facts.source == restore::Source::Reply
        && facts.confirmed
        && launch::valid_conversation_id(&facts.id)
        && permission(facts).is_some();
    if !base {
        return false;
    }
    let official_match = MODELS.iter().any(|(id, _)| {
        Some(*id) == facts.model.as_deref()
            && facts
                .effort
                .as_deref()
                .and_then(|effort| effort_suffix(id, effort))
                .is_some()
    });
    if official_match {
        return true;
    }
    managed_gateway
        && facts
            .model
            .as_deref()
            .is_some_and(|m| !m.trim().is_empty() && launch::valid_model_override(m))
        && facts
            .effort
            .as_deref()
            .is_none_or(|e| !e.trim().is_empty() && !e.chars().any(char::is_control))
}

pub(crate) fn same_settings(a: &Baseline, b: &Baseline) -> bool {
    let managed = a.fingerprint.contains("\ngateway:");
    supported_profile(&a.facts, managed)
        && a == b
        && !a.fingerprint.is_empty()
        && a.fingerprint != "absent"
        && matches!(restore::verify(a, b), Ok(RestoreStatus::Restored))
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Client {
    path: PathBuf,
    size: u64,
    modified: SystemTime,
}

impl Client {
    pub(crate) fn capture(executable: &Path) -> Option<Self> {
        let path = executable.canonicalize().ok()?;
        let meta = path.metadata().ok()?;
        Some(Self {
            path,
            size: meta.len(),
            modified: meta.modified().ok()?,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Blocked {
    Profile,
    Setup,
    Folder,
    Changed,
    Busy,
    UnknownSettings,
    UnknownSession,
}

impl Blocked {
    fn message(self, locale: matou_native_core::sessions::InterfaceLocale) -> &'static str {
        match self {
            Self::Profile => locale.text("无法核实反重力原会话、线路或设置，已保留原界面。",
                "Couldn’t verify the Antigravity session, connection or settings. View unchanged."),
            Self::Setup => locale.text("请先完成 Antigravity 的首次设置，再重新切换。",
                "Complete Antigravity setup before switching."),
            Self::Folder => locale.text("Antigravity 需要你确认项目目录。所有卡片保持原样。",
                "Antigravity needs folder confirmation. All cards are unchanged."),
            Self::Changed => locale.text("反重力会话或设置已变化，已保留原界面。",
                "The Antigravity session or settings changed. View unchanged."),
            Self::Busy => locale.text("未切换。请先处理终端里的输入、授权或正在运行的任务。",
                "Finish editing, resolve any approvals or wait for the terminal task to finish before switching."),
            Self::UnknownSettings => locale.text("未切换。无法核实终端的权限、模型或推理档，已保留原终端。",
                "Couldn’t verify terminal permissions, model or effort. The terminal is still open."),
            Self::UnknownSession => locale.text("无法核实反重力的账号线路、空闲状态或当前权限和模型。请继续使用会话界面。",
                "Couldn’t verify the Antigravity account, activity or settings. Continue in chat."),
        }
    }

    pub(crate) fn localized(root: &Path, error: anyhow::Error) -> anyhow::Error {
        use matou_native_core::sessions::{current_interface_locale, read_locale_preference};
        let Some(reason) = error.downcast_ref::<Self>() else {
            return error;
        };
        anyhow::anyhow!(reason.message(current_interface_locale(read_locale_preference(root))))
    }
}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message(Default::default()))
    }
}

impl std::error::Error for Blocked {}

fn read_config(file: &Path) -> Option<Value> {
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&std::fs::read(file).ok()?).ok()
}

// Native sign-in and an explicit Gemini key are different profiles. Switching
// a view must never select another login or make a profile trusted. The native
// client owns its login. Only the same local profile can reopen its history.
pub(crate) fn native_profile(env: &Environment) -> Option<String> {
    let get = |key| launch::env_value(env, key).and_then(|s| s.to_str());
    if [
        "GEMINI_API_KEY",
        "GOOGLE_GEMINI_BASE_URL",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_GENAI_USE_VERTEXAI",
        "AGY_LLM_GATEWAY_URL",
        "AGY_LLM_GATEWAY_API_KEY",
    ]
    .iter()
    .any(|k| get(k).is_some_and(|v| !v.is_empty()))
    {
        return None;
    }
    let home = Path::new(get("HOME")?);
    let root = catalog::catalog_root(home, env);
    if !home.is_absolute() || root != home.join(".gemini/antigravity-cli") {
        return None;
    }
    let settings = read_config(&root.join("settings.json"))?;
    let method = root.join("cache/acp-auth-state.json");
    if !settings["modelProvider"].is_null()
        || !settings["customModelsConfig"].is_null()
        || !settings["agent"].is_null()
        || method.try_exists().ok()? && read_config(&method)?["methodId"] != "oauth-personal"
    {
        return None;
    }
    // The CLI changes the selected cloud project on profile changes. Use
    // file identity only. No tokens or account information leave the client.
    let project = root
        .join("cache/default_project_id.txt")
        .symlink_metadata()
        .ok()?;
    if !project.is_file() || project.len() == 0 {
        return None;
    }
    Some(format!(
        "native/{:?}/{}",
        project.modified().ok()?,
        project.len()
    ))
}
pub(crate) fn managed_gateway_profile(env: &Environment) -> Option<String> {
    let get = |key| launch::env_value(env, key).and_then(|s| s.to_str());
    if [
        "GEMINI_API_KEY",
        "GOOGLE_GEMINI_BASE_URL",
        "GOOGLE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_GENAI_USE_VERTEXAI",
    ]
    .iter()
    .any(|k| get(k).is_some_and(|v| !v.is_empty()))
    {
        return None;
    }
    let url = get("AGY_LLM_GATEWAY_URL").filter(|v| !v.trim().is_empty())?;
    let key = get("AGY_LLM_GATEWAY_API_KEY").filter(|v| !v.trim().is_empty())?;
    if get("MATOU_AGY_CARD_GATEWAY") != Some("1") && !url.starts_with("managed/") {
        return None;
    }
    let home_str = get("HOME").or_else(|| get("USERPROFILE"))?;
    let home = Path::new(home_str);
    let root = catalog::catalog_root(home, env);
    if !home.is_absolute() || root != home.join(".gemini/antigravity-cli") {
        return None;
    }
    Some(format!("gateway/{url}/{}", !key.is_empty()))
}

// Never change the user's onboarding, trust, sandbox or global settings.
pub(crate) fn check_profile(
    expected: &Baseline,
    client: &Client,
    executable: &Path,
    env: &Environment,
) -> Result<()> {
    let get = |name| launch::env_value(env, name).and_then(|s| s.to_str());
    let cwd = &expected.cwd;
    let original = restore::Launch::from_environment(ProviderId::Antigravity, cwd, env)
        .snapshot(cwd, expected.facts.clone());
    // The regular launcher can run without a status line, but a switch
    // cannot release the current writer without a way to verify its successor.
    crate::native_hooks::antigravity_command(
        &std::env::current_exe().map_err(|_| anyhow::anyhow!(Blocked::Profile))?,
        "statusline",
    )
    .map_err(|_| anyhow::anyhow!(Blocked::Profile))?;
    let endpoint = launch::env_value(env, "GOOGLE_GEMINI_BASE_URL")
        .map(|v| v.to_str().context(Blocked::Profile))
        .transpose()?;
    let native = native_profile(env).is_some();
    let managed = managed_gateway_profile(env).is_some();
    ensure!(
        same_settings(expected, &original)
            && Client::capture(executable).as_ref() == Some(client)
            && (native
                || managed
                || (super::gemini_endpoint(endpoint).is_some()
                    && get("GEMINI_API_KEY").is_some_and(|s| !s.trim().is_empty()))),
        Blocked::Profile
    );
    let home = Path::new(
        get("HOME")
            .or_else(|| get("USERPROFILE"))
            .context(Blocked::Profile)?,
    );
    let root = catalog::catalog_root(home, env);
    ensure!(
        home.is_absolute() && root == home.join(".gemini/antigravity-cli"),
        Blocked::Profile
    );
    let settings = read_config(&root.join("settings.json")).context(Blocked::Profile)?;
    // An existing method cache must agree with the profile on both clients
    // unless a Matou per-card gateway explicitly overrides the transport.
    if !managed {
        let method = root.join("cache/acp-auth-state.json");
        if method
            .try_exists()
            .map_err(|_| anyhow::anyhow!(Blocked::Profile))?
        {
            ensure!(
                read_config(&method).context(Blocked::Profile)?["methodId"]
                    == if native {
                        "oauth-personal"
                    } else {
                        "gemini-api-key"
                    },
                Blocked::Profile
            );
        }
    }
    ensure!(
        (native || managed || settings["modelProvider"] == "gemini")
            && (managed || settings["customModelsConfig"].is_null())
            && settings["agent"].is_null()
            && settings["enableTerminalSandbox"] != true
            && settings["allowNonWorkspaceAccess"] != true
            && (settings["toolPermission"].is_null()
                || settings["toolPermission"] == "request-review"),
        Blocked::Profile
    );
    let onboarding = read_config(&root.join("cache/onboarding.json")).context(Blocked::Setup)?;
    ensure!(onboarding["onboardingComplete"] == true, Blocked::Setup);
    ensure!(folder_confirmed(&settings, cwd), Blocked::Folder);
    ensure!(
        matches!(
            Catalog::new(root).recovery_candidate(cwd, &expected.facts.id),
            Ok(RecoveryCandidate::AwaitingIdentity(_))
        ),
        Blocked::Profile
    );
    Ok(())
}

pub(crate) fn folder_confirmed(settings: &Value, cwd: &Path) -> bool {
    settings["trustedWorkspaces"]
        .as_array()
        .is_some_and(|items| {
            items
                .iter()
                .any(|v| v.as_str().is_some_and(|s| Path::new(s) == cwd))
        })
}

pub(crate) fn terminal(
    expected: &Baseline,
    client: &Client,
    env: Environment,
) -> Result<(LaunchPlan, PermissionMode)> {
    terminal_with_run_env(expected, client, env, Default::default())
}

pub(crate) fn terminal_with_run_env(
    expected: &Baseline,
    client: &Client,
    env: Environment,
    run_environment: Environment,
) -> Result<(LaunchPlan, PermissionMode)> {
    let permission = permission(&expected.facts).context(Blocked::Profile)?;
    let mut plan = launch::prepare(LaunchInput {
        cwd: &expected.cwd,
        settings_path: None,
        model: expected.facts.model.as_deref(),
        permission,
        mode: LaunchMode::Resume(expected.facts.id.clone()),
        inherited_environment: env,
        run_environment,
    })
    .map_err(|_| anyhow::anyhow!(Blocked::Profile))?;
    check_profile(expected, client, &plan.executable, &plan.environment)?;
    if let Some(effort) = expected.facts.effort.as_deref() {
        plan.argv.extend(["--effort".into(), effort.into()]);
    } else {
        ensure!(
            managed_gateway_profile(&plan.environment).is_some(),
            Blocked::Profile
        );
    }
    Ok((plan, permission))
}

pub(crate) fn verify_prepared_terminal(
    expected: &Baseline,
    client: &Client,
    mut plan: LaunchPlan,
    metadata: &Value,
) -> Result<(LaunchPlan, PermissionMode)> {
    let permission = permission(&expected.facts).context(Blocked::Profile)?;
    ensure!(
        plan.mode == LaunchMode::Resume(expected.facts.id.clone()),
        Blocked::Profile
    );
    let mut check_env = plan.environment.clone();
    restore::normalize_antigravity_gateway_env(&mut check_env, metadata);
    check_profile(expected, client, &plan.executable, &check_env)?;
    let has_effort_flag = plan.argv.iter().any(|arg| arg == "--effort");
    if !has_effort_flag {
        if let Some(effort) = expected.facts.effort.as_deref() {
            if plan.search.is_none() {
                plan.argv.extend(["--effort".into(), effort.into()]);
            }
        } else {
            ensure!(
                managed_gateway_profile(&check_env).is_some(),
                Blocked::Profile
            );
        }
    }
    Ok((plan, permission))
}

pub(crate) struct Guard {
    pub(crate) client: Client,
    expected: Baseline,
    pub(crate) admitted: bool,
    pub(crate) rejected: bool,
    native_login: bool,
    managed_gateway: bool,
    pub(crate) unsupported: bool,
    last_input: std::sync::Mutex<Option<Instant>>,
    idle: Option<(Instant, Baseline)>,
}

impl Guard {
    // A regular terminal predates the first ACP connection. Observe it
    // without changing its launch policy, binding, or permission to type.
    pub(crate) fn watch(plan: &LaunchPlan, permission: PermissionMode) -> Option<Self> {
        let mut norm_env = plan.environment.clone();
        restore::normalize_antigravity_gateway_env(&mut norm_env, &plan.preferences);
        if !matches!(
            permission,
            PermissionMode::Default | PermissionMode::Ask | PermissionMode::Plan
        ) || matches!(plan.mode, LaunchMode::Fork(_))
            || (native_profile(&norm_env).is_none()
                && managed_gateway_profile(&norm_env).is_none()
                && launch::env_value(&norm_env, "GEMINI_API_KEY")
                    .is_none_or(|v| v.is_empty()))
        {
            return None;
        }
        let client = Client::capture(&plan.executable)?;
        let launch = restore::Launch::from_environment(
            ProviderId::Antigravity,
            &plan.cwd,
            &norm_env,
        );
        let facts = RestoreFacts::launch(
            ProviderId::Antigravity,
            plan.mode.conversation_id().unwrap_or_default().into(),
            None,
            None,
        );
        let mut guard =
            Self::new(client, launch.snapshot(&plan.cwd, facts)).with_profile(&norm_env);
        guard.admitted = true;
        Some(guard)
    }

    pub(crate) fn observing(&self) -> bool {
        !self.expected.facts.confirmed
    }

    pub(crate) fn new(client: Client, expected: Baseline) -> Self {
        Self {
            client,
            expected,
            admitted: false,
            rejected: false,
            native_login: false,
            managed_gateway: false,
            unsupported: false,
            last_input: Default::default(),
            idle: None,
        }
    }

    pub(crate) fn with_profile(mut self, env: &Environment) -> Self {
        self.native_login = native_profile(env).is_some();
        self.managed_gateway = managed_gateway_profile(env).is_some();
        self
    }

    // An edit doesn't start a task. The terminal worker separately checks
    // its pending line, including the revision the user agreed to discard.
    // Submission and shortcuts still need a later native status report.
    pub(crate) fn edits_prompt_only(bytes: &[u8]) -> bool {
        std::str::from_utf8(bytes).is_ok_and(|s| {
            s.chars()
                .all(|c| !c.is_control() || matches!(c, '\u{08}' | '\u{7f}'))
        })
    }

    pub(crate) fn queued_action(&self) {
        *self.last_input.lock().unwrap() = Some(Instant::now());
    }

    pub(crate) fn current(&self) -> Option<&Baseline> {
        let (observed, settings) = self.idle.as_ref()?;
        (self.admitted
            && !self.rejected
            && self.last_input.lock().ok()?.is_none_or(|t| t < *observed))
        .then_some(settings)
    }

    pub(crate) fn busy(&mut self) {
        self.idle = None;
        self.unsupported = false;
    }

    // Called only for the authenticated statusLine channel on this PTY.
    // SessionStart and a correct id during onboarding do not authorize input.
    pub(crate) fn observe(&mut self, status: &serde_json::Map<String, Value>, at: Instant) {
        self.busy();
        if self.rejected {
            return;
        }
        let Some(state) = status.get("agent_state").and_then(Value::as_str) else {
            return;
        };
        if matches!(state, "initializing" | "authenticating") {
            return;
        }
        if state != "idle" {
            if !self.admitted {
                self.rejected = true;
            }
            return;
        }
        // Native login can publish an idle shell with an id but no model
        // while it loads the conversation. Never admit or reject that frame.
        if !self.admitted
            && status.get("model").is_some_and(|m| m["id"].is_null())
            && status
                .get("session_id")
                .is_some_and(|id| id == &self.expected.facts.id)
        {
            return;
        }
        // When reconnecting, the first idle report can precede the
        // session's mode. Wait for the explicit mode before admission.
        if !self.admitted
            && self.expected.facts.permission == Some(Antigravity(AgMode::Auto))
            && !status.contains_key("cycle_mode")
            && status
                .get("session_id")
                .is_some_and(|id| id == &self.expected.facts.id)
        {
            return;
        }
        let actual = read_status(&self.expected, status, self.native_login, self.managed_gateway);
        self.unsupported = actual.is_none();
        if let Some(s) = &actual
            && self.expected.facts.id.is_empty()
        {
            self.expected.facts.id.clone_from(&s.facts.id);
        }
        if !self.admitted && actual.as_ref() != Some(&self.expected) {
            self.rejected = true;
            return;
        }
        self.idle = actual.map(|s| (at, s));
    }

    // Let the owner persist the confirmed values before it unlocks the PTY.
    pub(crate) fn observation(&self) -> Option<&Baseline> {
        self.idle.as_ref().map(|(_, s)| s)
    }
}

fn read_status(
    expected: &Baseline,
    status: &serde_json::Map<String, Value>,
    native_login: bool,
    managed_gateway: bool,
) -> Option<Baseline> {
    let field = |k| status.get(k)?.as_str();
    let id = field("session_id")?;
    if !super::adapter::ServerBuild::parse(field("version")?)?.supports_handoff()
        || field("product")? != "antigravity"
        || !launch::valid_conversation_id(id)
        || (!expected.facts.id.is_empty() && expected.facts.id != id)
        || field("conversation_id")? != id
        || !restore::directory_matches(&expected.cwd, Path::new(field("cwd")?))
        || !restore::directory_matches(
            &expected.cwd,
            Path::new(status.get("workspace")?["current_dir"].as_str()?),
        )
        || status.get("sandbox")?["enabled"] != false
        // A personal sign-in reports an email, while an explicit API
        // profile must not. Do not retain it in the snapshot or diagnostics.
        || if native_login {
            field("email").is_none_or(|v| v.trim().is_empty())
        } else if !managed_gateway {
            status.contains_key("email")
        } else {
            false
        }
        || [
            "agent",
            "permission_mode",
            "permissionMode",
            "cycleMode",
        ]
        .iter()
        .any(|k| status.contains_key(*k))
        || status.get("subagents").is_some_and(|v| {
            v.as_array()
                .is_none_or(|agents| agents.iter().any(|a| a["status"] != "completed"))
        })
    {
        return None;
    }
    let mode = match status.get("cycle_mode") {
        None => AgMode::Default,
        Some(v) if v == "auto" => AgMode::Auto,
        Some(v) if v == "plan" => AgMode::Plan,
        _ => return None,
    };
    let model = status.get("model")?;
    let label = model["id"].as_str()?;
    if model["display_name"] != label {
        return None;
    }
    let reported_effort = model["effort"].as_str().filter(|s| !s.is_empty());
    let (model_id, effort) = if let Some(effort) = reported_effort
        && let Some((official_id, _)) = MODELS.iter().find(|(id, display)| {
            label
                .strip_prefix(*display)
                .is_some_and(|suffix| Some(suffix) == effort_suffix(id, effort))
        })
    {
        ((*official_id).to_owned(), Some(effort.to_owned()))
    } else if managed_gateway
        && !label.trim().is_empty()
        && launch::valid_model_override(label)
        && reported_effort.is_none_or(|e| !e.chars().any(char::is_control))
    {
        let effective_effort = reported_effort
            .map(str::to_owned)
            .or_else(|| expected.facts.effort.clone());
        (label.to_owned(), effective_effort)
    } else {
        return None;
    };
    let mut actual = expected.clone();
    actual.facts.id = id.to_owned();
    actual.facts.confirmed = true;
    actual.facts.source = restore::Source::Reply;
    actual.facts.model = Some(model_id);
    actual.facts.effort = effort;
    actual.facts.permission = Some(Antigravity(mode));
    Some(actual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session() -> (Guard, Value) {
        let cwd = std::env::current_dir().unwrap();
        let id = "02aadb73-5826-4bd8-9309-119ec41ece12";
        let facts = RestoreFacts::ag(&json!({
            "sessionId":id, "modes":{"currentModeId":"plan"},
            "configOptions":[{"id":"mode","currentValue":"plan"},
                {"id":"model","currentValue":"gemini-3.1-pro"},
                {"id":"thought_level","currentValue":"low"}]
        }));
        let baseline = Baseline {
            version: 1,
            cwd: cwd.clone(),
            fingerprint: "test".into(),
            transcript: None,
            facts,
        };
        let client = Client::capture(&std::env::current_exe().unwrap()).unwrap();
        (
            Guard::new(client, baseline),
            json!({
                "version":"1.5.32","product":"antigravity","session_id":id,"conversation_id":id,
                "cwd":cwd,"workspace":{"current_dir":cwd},"agent_state":"idle","sandbox":{"enabled":false},
                "model":{"id":"Gemini 3.1 Pro (Low)", "display_name":"Gemini 3.1 Pro (Low)","effort":"low"},
                "cycle_mode":"plan"
            }),
        )
    }

    #[test]
    fn initializing_or_changed_terminal_cannot_take_a_plan_session() {
        let (mut guard, mut status) = session();
        status["agent_state"] = json!("initializing");
        guard.observe(status.as_object().unwrap(), Instant::now());
        assert!(guard.observation().is_none() && !guard.admitted && !guard.rejected);
        status["agent_state"] = json!("idle");
        for (key, data) in [
            ("cycle_mode", json!("auto")),
            ("cycle_mode", Value::Null),
            ("version", json!("1.5.31")),
            ("version", json!("9.9")),
            ("conversation_id", json!("changed")),
            ("workspace", json!({"current_dir":"elsewhere"})),
            ("email", json!("other")),
            ("sandbox", json!({"enabled":true})),
            ("subagents", json!([{"status":"running"}])),
            (
                "model",
                json!({"id":"Gemini 3.1 Pro (Low)","display_name":"Gemini 3.1 Pro (Low)","effort":"high"}),
            ),
        ] {
            let mut changed = status.clone();
            changed[key] = data;
            let mut attempt = session().0;
            attempt.observe(changed.as_object().unwrap(), Instant::now());
            assert!(attempt.rejected && attempt.observation().is_none(), "{key}");
        }
        status.as_object_mut().unwrap().remove("cycle_mode");
        guard.observe(status.as_object().unwrap(), Instant::now());
        assert!(guard.rejected && guard.observation().is_none());
    }

    #[test]
    fn a_terminal_only_session_needs_real_identity_and_cannot_change_it() {
        let (_, mut status) = session();
        let plan = LaunchPlan {
            executable: std::env::current_exe().unwrap(),
            argv: Vec::new(),
            cwd: std::env::current_dir().unwrap(),
            environment: Environment::from([("GEMINI_API_KEY".into(), "offline-fixture".into())]),
            mode: LaunchMode::Fresh,
            limitations: Vec::new(),
            search: None,
            verify_source: false,
            preferences: serde_json::Value::Null,
            profile: None,
            route: None,
        };
        assert!(Guard::watch(&plan, PermissionMode::Auto).is_none());
        let mut guard = Guard::watch(&plan, PermissionMode::Default).unwrap();
        assert!(guard.observing() && guard.current().is_none());
        guard.observe(status.as_object().unwrap(), Instant::now());
        let observed = guard.current().unwrap();
        assert_eq!(observed.facts.id, status["session_id"]);
        assert!(supported(&observed.facts));
        status["session_id"] = json!("902b3e34-1ab1-4702-8d2e-3091c9ebf0a9");
        status["conversation_id"] = status["session_id"].clone();
        guard.observe(status.as_object().unwrap(), Instant::now());
        assert!(guard.current().is_none());
    }

    #[test]
    fn terminal_model_changes_follow_the_new_option_and_its_own_effort_range() {
        let (mut guard, mut status) = session();
        guard.observe(status.as_object().unwrap(), Instant::now());
        guard.admitted = true;
        for (name, effort, id) in [
            (
                "Gemini 3.7 Flash (Medium)",
                "medium",
                Some("gemini-3.7-flash"),
            ),
            ("Gemini 3.1 Pro (Medium)", "medium", None),
            ("Gemini 4 Carbon (XHigh)", "xhigh", None),
            ("Gemini 4 Neon (XHigh)", "xhigh", Some("gemini-4-neon")),
        ] {
            status["model"] = json!({"id":name, "display_name":name, "effort":effort});
            guard.observe(status.as_object().unwrap(), Instant::now());
            assert_eq!(guard.current().and_then(|s| s.facts.model.as_deref()), id);
            assert_eq!(guard.unsupported, id.is_none());
        }
    }

    #[test]
    fn terminal_commands_but_not_plain_edits_need_a_new_idle_readback() {
        assert!(Guard::edits_prompt_only("草稿 1\u{7f}".as_bytes()));
        for bytes in [b"hello\r".as_slice(), b"\x1b[Z", b"\n", b"\x03", b"\xff"] {
            assert!(!Guard::edits_prompt_only(bytes));
        }
        let (mut guard, mut status) = session();
        let at = Instant::now();
        guard.observe(status.as_object().unwrap(), at);
        assert!(same_settings(guard.observation().unwrap(), &guard.expected));
        assert!(guard.current().is_none());
        guard.admitted = true;
        assert!(guard.current().is_some());
        guard.queued_action();
        guard.observe(status.as_object().unwrap(), at);
        assert!(guard.current().is_none());
        status.as_object_mut().unwrap().remove("cycle_mode");
        guard.observe(
            status.as_object().unwrap(),
            Instant::now() + std::time::Duration::from_millis(10),
        );
        assert_eq!(
            guard.current().unwrap().facts.permission,
            Some(Antigravity(AgMode::Default))
        );
        guard.busy();
        assert!(guard.current().is_none());
    }
}
