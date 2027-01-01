//! Prepare an Antigravity CLI launch and maintain Matou's lifecycle plugin.

use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    fs, io,
    io::Write,
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
#[cfg(unix)]
use matou_native_core::provider_launch::resolve_command_with_login_path;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::dsh_events::{js_whitespace, valid_session_id};

const PLUGIN_OVERRIDE: &str = "MATOU_ANTIGRAVITY_PLUGIN_DIR";
const STAGGER_OVERRIDE: &str = "MATOU_ANTIGRAVITY_STAGGER_MS";
const PHASE_PERIOD: Duration = Duration::from_secs(60);
const MAX_GAP_MS: u64 = 30_000;
const DEFAULT_GAP: Duration = if cfg!(target_os = "macos") {
    Duration::from_secs(6)
} else {
    Duration::ZERO
};
const STAMP_PATH: &str = ".matou-plugin-version";
pub(crate) const MODES: &[&str] = &[
    "default",
    "auto",
    "ask",
    "acceptEdits",
    "plan",
    "turbo",
    "bypassPermissions",
];
const RUN_VARIABLES: &[&str] = &[
    "MATOU_AGY_WINDOW_MODEL",
    "MATOU_AGENT_STATUS_DIR",
    "MATOU_FOREMAN_ROLES_FILE",
    "MATOU_PROVIDER_HOOK_URL",
    "MATOU_PROVIDER_HOOK_TOKEN",
    crate::native_hooks::PROFILE_ENV,
    "MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE",
    "MATOU_CONTROL_ENDPOINT",
    "MATOU_CONTROL_TOKEN",
    "MATOU_CONTROL_PROTOCOL",
    "MATOU_CONTROL_CALLER_SESSION",
    "MATOU_CONTROL_CALLER_RUN",
    "MATOU_CONTROL_NODE_EXECUTABLE",
    "MATOU_CONTROL_ASSET_ROOT",
];
const CALLER_MARKERS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_PID",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_SESSION_NAME",
    "CLAUDE_CODE_SESSION_KIND",
    "CLAUDE_BG_SOURCE",
    "CLAUDE_BG_BACKEND",
    "CLAUDE_BG_RENDEZVOUS_SOCK",
    "CLAUDE_CODE_RESUME_PROMPT",
    "CLAUDE_CODE_RESUME_INTERRUPTED_TURN",
    crate::dsh_launch::FALLBACK_CONTROL_TOKEN,
];

pub(crate) struct LaunchStagger {
    epoch: Instant,
    min_gap: Duration,
    launches: HashMap<String, Instant>,
}

impl LaunchStagger {
    fn new(epoch: Instant, min_gap: Duration) -> Self {
        Self {
            epoch,
            min_gap,
            launches: HashMap::new(),
        }
    }

    pub(crate) fn from_environment(environment: &BTreeMap<OsString, OsString>) -> Self {
        let min_gap = env_value(environment, STAGGER_OVERRIDE)
            .and_then(OsStr::to_str)
            .and_then(|value| {
                let digits = value.strip_prefix('+').unwrap_or(value);
                if digits.is_empty() {
                    return None;
                }
                digits.chars().try_fold(0, |ms, digit| {
                    digit
                        .to_digit(10)
                        .map(|digit| (ms * 10 + u64::from(digit)).min(MAX_GAP_MS))
                })
            })
            .map_or(DEFAULT_GAP, Duration::from_millis);
        Self::new(Instant::now(), min_gap)
    }

    fn phase(&self, time: Instant) -> Duration {
        let elapsed = time.saturating_duration_since(self.epoch);
        Duration::from_nanos((elapsed.as_nanos() % PHASE_PERIOD.as_nanos()) as u64)
    }

    pub(crate) fn is_ready(&self, session_id: &str, now: Instant) -> bool {
        if self.min_gap.is_zero() {
            return true;
        }
        let phase = self.phase(now);
        let mut phases: Vec<_> = self
            .launches
            .iter()
            .filter(|(id, _)| *id != session_id)
            .map(|(_, &launched_at)| self.phase(launched_at))
            .collect();
        let Some(nearest) = phases
            .iter()
            .map(|&other| {
                let direct = phase.abs_diff(other);
                direct.min(PHASE_PERIOD - direct)
            })
            .min()
        else {
            return true;
        };
        if nearest >= self.min_gap {
            return true;
        }

        phases.sort_unstable();
        let wrap_gap = PHASE_PERIOD - phases[phases.len() - 1] + phases[0];
        let max_gap = phases
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .fold(wrap_gap, Duration::max);
        // Keep at least a 500 ms window around the midpoint for the host loop to hit.
        let effective_gap = if max_gap < Duration::from_secs(1) {
            Duration::ZERO
        } else {
            self.min_gap
                .min((max_gap / 2).saturating_sub(Duration::from_millis(250)))
        };
        nearest >= effective_gap
    }

    pub(crate) fn record_launch(&mut self, session_id: String, launched_at: Instant) {
        self.launches.insert(session_id, launched_at);
    }

    pub(crate) fn remove(&mut self, session_id: &str) {
        self.launches.remove(session_id);
    }

    pub(crate) fn retain_active(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.launches.retain(|id, _| keep(id));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    #[default]
    Default,
    Auto,
    Ask,
    AcceptEdits,
    Plan,
    Turbo,
    BypassPermissions,
}

impl PermissionMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Auto => "auto",
            Self::Ask => "ask",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Turbo => "turbo",
            Self::BypassPermissions => "bypassPermissions",
        }
    }

    pub(crate) fn from_saved(mode: &str) -> Self {
        match mode {
            "auto" => Self::Auto,
            "ask" => Self::Ask,
            "acceptEdits" | "accept-edits" => Self::AcceptEdits,
            "plan" => Self::Plan,
            "turbo" => Self::Turbo,
            "bypassPermissions" => Self::BypassPermissions,
            _ => Self::Default,
        }
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Self::Default | Self::Ask => &[],
            Self::Auto => &["--mode", "auto"],
            Self::AcceptEdits => &["--mode", "accept-edits"],
            Self::Plan => &["--mode", "plan"],
            Self::Turbo | Self::BypassPermissions => &["--dangerously-skip-permissions"],
        }
    }

    fn settings_overrides(self) -> Option<Map<String, Value>> {
        let tool_permission = match self {
            Self::Default | Self::BypassPermissions => return None,
            Self::Turbo => "always-proceed",
            Self::Ask | Self::Auto | Self::AcceptEdits | Self::Plan => "request-review",
        };
        let mut settings = Map::from_iter([
            ("toolPermission".into(), Value::from(tool_permission)),
            (
                "allowNonWorkspaceAccess".into(),
                Value::from(self == Self::Turbo),
            ),
        ]);
        if self == Self::Ask {
            // The empty agent mode selects the CLI's default execution mode.
            settings.insert("agentMode".into(), Value::from(""));
        }
        if self == Self::Turbo {
            // Auto can enable sandboxing, and the default execution mode can request diff review.
            settings.insert("agentMode".into(), Value::from("accept-edits"));
            settings.insert("enableTerminalSandbox".into(), Value::from(false));
        }
        Some(settings)
    }
}

/// Recognize the same interactive launches as Shell-panel promotion.
pub fn interactive_permission(command: &str) -> Option<PermissionMode> {
    let mut tokens = command
        .split(js_whitespace)
        .filter(|token| !token.is_empty());
    if tokens.next() != Some("agy") {
        return None;
    }
    let mut permission = PermissionMode::Default;
    let mut skips_tool_review = false;
    while let Some(token) = tokens.next() {
        if token == "--dangerously-skip-permissions" {
            skips_tool_review = true;
            continue;
        }
        let mode = if token == "--mode" {
            tokens.next()?
        } else {
            token.strip_prefix("--mode=")?
        };
        permission = match mode {
            "auto" => PermissionMode::Default,
            "accept-edits" => PermissionMode::AcceptEdits,
            "plan" => PermissionMode::Plan,
            _ => return None,
        };
    }
    Some(if skips_tool_review {
        PermissionMode::BypassPermissions
    } else {
        permission
    })
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum LaunchMode {
    #[default]
    Fresh,
    Resume(String),
    Fork(String),
}

impl LaunchMode {
    pub fn conversation_id(&self) -> Option<&str> {
        match self {
            Self::Fresh => None,
            Self::Resume(id) | Self::Fork(id) => Some(id),
        }
    }
}

pub struct LaunchInput<'a> {
    pub cwd: &'a Path,
    pub settings_path: Option<&'a Path>,
    pub model: Option<&'a str>,
    pub permission: PermissionMode,
    pub mode: LaunchMode,
    pub inherited_environment: BTreeMap<OsString, OsString>,
    pub run_environment: BTreeMap<OsString, OsString>,
}

pub struct LaunchPlan {
    pub(crate) search: Option<crate::agent_search::Router>,
    pub executable: PathBuf,
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    pub environment: BTreeMap<OsString, OsString>,
    pub mode: LaunchMode,
    pub limitations: Vec<String>,
    pub(crate) verify_source: bool,
    pub(crate) preferences: Value,
    pub(crate) profile: Option<PathBuf>,
    pub(crate) route: Option<(matou_native_core::provider_config::AgentTarget, String, Option<String>)>,
}

pub(crate) fn endpoint_hash(endpoint: &str) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(endpoint.as_bytes()))
}

#[cfg(test)]
pub(crate) fn prepare_routed(
    input: LaunchInput<'_>,
    route: Option<matou_native_core::provider_config::AgentRoute>,
) -> Result<LaunchPlan> {
    prepare_with_access(input, route, None)
}

pub(crate) fn prepare_with_access(
    mut input: LaunchInput<'_>,
    route: Option<matou_native_core::provider_config::AgentRoute>,
    access: Option<crate::codex_launch::compaction::SubscriptionAccess>,
) -> Result<LaunchPlan> {
    let Some(route) = route else {
        return prepare(input);
    };
    let hash = route.endpoint_hash();
    let preferences = route.binding();
    if route.target.source == OAUTH {
        ensure!(
            route.target.provider_id.is_empty() && !route.target.model.trim().is_empty()
                && route.endpoint == OFFICIAL
                && route.api_key.is_empty()
                && matches!(input.mode, LaunchMode::Fresh | LaunchMode::Resume(_)),
            "Invalid official resume"
        );
        input.inherited_environment.retain(|k, _| !override_key(k));
        ensure!(
            input.run_environment.is_empty(),
            "Unexpected official override"
        );
        let mut plan = prepare(LaunchInput {
            model: Some(&route.target.model),
            ..input
        })?;
        plan.preferences = preferences;
        plan.route = Some((route.target, hash, None));
        return Ok(plan);
    }
    // The logical account pin stays in Matou. The CLI can only reach this run's bridge.
    let managed = if route.is_managed_subscription() {
        Some(crate::managed_bridge::ManagedBridge::start(
            "antigravity", &route, access.context("Subscription unavailable")?,
        )?)
    } else {
        None
    };
    let (url, key) = managed.as_ref()
        .map(|bridge| (&bridge.base_url, &bridge.token))
        .unwrap_or((&route.endpoint, &route.api_key));
    input.inherited_environment.retain(|k, _| !override_key(k));
    input.run_environment.extend([
        ("MATOU_AGY_CARD_GATEWAY".into(), "1".into()),
        ("AGY_LLM_GATEWAY_URL".into(), url.clone().into()),
        ("AGY_LLM_GATEWAY_API_KEY".into(), key.clone().into()),
        (
            "AGY_LLM_GATEWAY_MODELS".into(),
            route.target.model.clone().into(),
        ),
    ]);
    input.run_environment.insert("AGY_LLM_GATEWAY_WIRE_PROTOCOL".into(), "genai".into());
    let mut plan = prepare(LaunchInput {
        model: Some(&route.target.model),
        ..input
    })?;
    if managed.is_none() && !route.needs_adapter() && let Some(level) = &route.effort {
        plan.argv.extend([OsString::from("--effort"), level.into()]);
    }
    plan.preferences = preferences;
    if let Some(bridge) = managed {
        plan.search = Some(crate::agent_search::agy_subscription(bridge, &hash, &mut plan.environment));
    } else if route.needs_adapter() {
        plan.search = Some(crate::agent_search::agy_chat(&route,&mut plan.environment)?);
    }
    plan.route = Some((route.target, hash, route.effort));
    Ok(plan)
}

pub(crate) fn valid_conversation_id(id: &str) -> bool {
    id.len() <= 160 && valid_session_id(id)
}

fn env_key_eq(key: &OsStr, name: &str) -> bool {
    if cfg!(windows) {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case(name))
    } else {
        key == OsStr::new(name)
    }
}

pub(crate) fn env_value<'a>(
    environment: &'a BTreeMap<OsString, OsString>,
    name: &str,
) -> Option<&'a OsStr> {
    environment
        .iter()
        .find_map(|(key, value)| env_key_eq(key, name).then_some(value.as_os_str()))
}

fn set_env(environment: &mut BTreeMap<OsString, OsString>, key: OsString, value: OsString) {
    if cfg!(windows)
        && let Some(name) = key.to_str()
    {
        environment.retain(|old, _| !env_key_eq(old, name));
    }
    environment.insert(key, value);
}

// A per-run endpoint is a new destination. Inheriting an old key, header
// or model mapping here would send it to a different service.
fn gateway_variable(key: &OsStr) -> bool {
    const PREFIX: &str = "AGY_LLM_GATEWAY_";
    key.to_str()
        .and_then(|key| key.get(..PREFIX.len()))
        .is_some_and(|prefix| env_key_eq(OsStr::new(prefix), PREFIX))
}

fn gemini_variable(key: &OsStr) -> bool {
    ["GEMINI_API_KEY", "GOOGLE_API_KEY", "GOOGLE_GEMINI_BASE_URL"]
        .iter()
        .any(|name| env_key_eq(key, name))
}

pub(crate) fn valid_model_override(model: &str) -> bool {
    let model = model.trim_matches(js_whitespace);
    !model.starts_with('-') && !model.contains('\0')
}

/// Prepare the launch, probing the login-shell PATH if the CLI is missing.
pub fn prepare(input: LaunchInput<'_>) -> Result<LaunchPlan> {
    let mut mode = input.mode;
    if let LaunchMode::Resume(id) | LaunchMode::Fork(id) = &mut mode {
        *id = id.trim_matches(js_whitespace).to_owned();
        ensure!(valid_conversation_id(id), "Invalid Antigravity session ID");
    }
    ensure!(
        !input.cwd.as_os_str().is_empty(),
        "Antigravity working directory is missing"
    );
    let cwd = std::path::absolute(input.cwd)?;
    ensure!(
        cwd.is_dir(),
        "Antigravity working directory is unavailable: {}",
        cwd.display()
    );
    let command = matou_native_core::agent_cli::AgentCli::Agy.command(&input.inherited_environment);

    let mut environment = input.inherited_environment;
    environment.retain(|key, _| !RUN_VARIABLES.iter().any(|name| env_key_eq(key, name)));
    let route = &input.run_environment;
    let gateway = route.keys().any(|key| gateway_variable(key));
    let gemini = route.keys().any(|key| gemini_variable(key));
    if gateway || gemini {
        let endpoint = if gateway {
            "AGY_LLM_GATEWAY_URL"
        } else {
            "GOOGLE_GEMINI_BASE_URL"
        };
        ensure!(
            gateway != gemini && env_value(route, endpoint).is_some_and(|url| !url.is_empty()),
            "Antigravity requires one explicit model destination"
        );
        environment.retain(|key, _| !gateway_variable(key) && !gemini_variable(key));
    }
    for (key, value) in input.run_environment {
        set_env(&mut environment, key, value);
    }
    environment.retain(|key, _| !CALLER_MARKERS.iter().any(|name| env_key_eq(key, name)));
    set_env(&mut environment, "TERM".into(), "xterm-256color".into());
    #[cfg(unix)]
    environment.insert("PWD".into(), cwd.clone().into_os_string());

    let mut argv = Vec::new();
    let settings_path = input
        .settings_path
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| checked_path(&cwd, path))
        .transpose()?;
    if let Some(settings) = settings_argument(settings_path, input.permission)? {
        argv.extend([OsString::from("--settings"), settings]);
    }
    if let Some(path) = env_value(&environment, "MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE")
        .filter(|path| !path.is_empty())
    {
        let path = checked_path(&cwd, Path::new(path))?;
        set_env(
            &mut environment,
            "MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE".into(),
            path.into_os_string(),
        );
    }
    if let Some(model) = input
        .model
        .map(|model| model.trim_matches(js_whitespace))
        .filter(|model| !model.is_empty())
    {
        ensure!(valid_model_override(model), "Invalid Antigravity model");
        argv.extend([OsString::from("--model"), model.into()]);
    }
    if let Some(id) = mode.conversation_id() {
        argv.extend([OsString::from("--conversation"), id.into()]);
    }
    argv.extend(input.permission.args().iter().map(OsString::from));

    let command_path = Path::new(&command);
    #[cfg(unix)]
    let executable = resolve_command_with_login_path(command_path, &cwd, &mut environment).ok();
    #[cfg(not(unix))]
    let executable = crate::codex_launch::resolve_executable(command_path, &cwd, &environment);
    let executable = executable.with_context(|| {
        let command = command.to_string_lossy();
        if env_value(&environment, "MATOU_LOCALE") == Some(OsStr::new("en")) {
            format!(
                "Antigravity CLI ({command}) was not found. Install it and ensure it is on PATH."
            )
        } else {
            format!("未检测到 Antigravity CLI（命令：{command}）。请先安装并确保它在 PATH 中。")
        }
    })?;

    Ok(LaunchPlan {
        executable,
        argv,
        cwd,
        environment,
        mode,
        limitations: Vec::new(),
        verify_source: false,
        preferences: Value::Null,
        profile: None,
        search: None,
        route: None,
    })
}

/// Prepare the same cleaned provider environment and unified route/bridge setup
/// as the terminal launch, selecting the ACP executable entry point.
pub(crate) fn prepare_acp_with_access(
    mut input: LaunchInput<'_>,
    route: Option<matou_native_core::provider_config::AgentRoute>,
    access: Option<crate::codex_launch::compaction::SubscriptionAccess>,
    control_environment: BTreeMap<OsString, OsString>,
) -> Result<LaunchPlan> {
    let model_was_requested = input.model.is_some_and(|model| !model.trim().is_empty());
    let bypass_permissions = matches!(
        input.permission,
        PermissionMode::BypassPermissions | PermissionMode::Turbo
    );
    let permission_was_requested = input.permission != PermissionMode::Default;
    input.model = None;
    input.permission = PermissionMode::Default;
    input.mode = LaunchMode::Fresh;
    let mut plan = prepare_with_access(input, route, access)?;
    for (key, value) in control_environment {
        set_env(&mut plan.environment, key, value);
    }
    plan.argv.clear();
    plan.argv.push(OsString::from("acp"));
    if bypass_permissions {
        plan.argv
            .push(OsString::from("--dangerously-skip-permissions"));
    }
    plan.mode = LaunchMode::Fresh;
    if model_was_requested && plan.route.is_none() {
        plan.limitations
            .push("model binding cannot be expressed by the ACP CLI".into());
    }
    if permission_was_requested && !bypass_permissions {
        plan.limitations
            .push("binding permission mode is kept as ACP approval flow".into());
    }
    Ok(plan)
}

/// Prepare the same cleaned provider environment as the terminal launch, but
/// select the ACP executable entry point. ACP restores sessions through its
/// protocol, so terminal-only `--conversation` arguments are deliberately not
/// copied into this plan.
pub fn prepare_acp(input: LaunchInput<'_>) -> Result<LaunchPlan> {
    prepare_acp_with_access(input, None, None, BTreeMap::new())
}

fn settings_argument(
    path: Option<PathBuf>,
    permission: PermissionMode,
) -> Result<Option<OsString>> {
    let Some(overrides) = permission.settings_overrides() else {
        return Ok(path.map(PathBuf::into_os_string));
    };
    let mut settings = match path {
        Some(path) => {
            let bytes = fs::read(&path).with_context(|| {
                format!("Could not read Antigravity settings: {}", path.display())
            })?;
            serde_json::from_slice::<Map<String, Value>>(&bytes)
                .with_context(|| format!("Invalid Antigravity settings: {}", path.display()))?
        }
        None => Map::new(),
    };
    settings.extend(overrides);
    Ok(Some(serde_json::to_string(&settings)?.into()))
}

fn checked_path(cwd: &Path, path: &Path) -> Result<PathBuf> {
    let path = cwd.join(path);
    ensure!(
        path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0),
        "Invalid Antigravity launch path"
    );
    Ok(path)
}

pub fn plugin_directory(home: &Path, environment: &BTreeMap<OsString, OsString>) -> PathBuf {
    if let Some(path) = env_value(environment, PLUGIN_OVERRIDE)
        .and_then(OsStr::to_str)
        .map(|path| path.trim_matches(js_whitespace))
        .filter(|path| !path.is_empty())
    {
        return path.into();
    }
    home.join(".gemini/config/plugins/matou")
}

pub(crate) fn prepare_environment(
    shell_home: &Path,
    environment: &mut BTreeMap<OsString, OsString>,
) -> Result<()> {
    check_owned_path(shell_home, true)?;
    let home = shell_home.canonicalize()?;
    let plugin = plugin_directory(&home, environment);
    let plugin = match plugin.strip_prefix(shell_home) {
        Ok(relative) => home.join(relative),
        Err(_) => plugin,
    };
    ensure_plugin_installed(&plugin)?;
    set_env(
        environment,
        "HOME".into(),
        shell_home.as_os_str().to_owned(),
    );
    #[cfg(windows)]
    set_env(
        environment,
        "USERPROFILE".into(),
        shell_home.as_os_str().to_owned(),
    );
    environment.retain(|key, _| !env_key_eq(key, PLUGIN_OVERRIDE));
    // Preserve loopback exclusions for the agent and its tools.
    let no_proxy = env_value(environment, "no_proxy")
        .or_else(|| env_value(environment, "NO_PROXY"))
        .unwrap_or_default()
        .to_string_lossy();
    let no_proxy = if no_proxy.is_empty() {
        "127.0.0.1".to_owned()
    } else {
        format!("127.0.0.1,{no_proxy}")
    };
    set_env(environment, "NO_PROXY".into(), no_proxy.clone().into());
    #[cfg(unix)]
    set_env(environment, "no_proxy".into(), no_proxy.into());
    Ok(())
}

/// Install the managed manifests atomically and publish the completion stamp last.
pub fn ensure_plugin_installed(directory: &Path) -> Result<()> {
    static INSTALL: Mutex<()> = Mutex::new(());
    let _guard = INSTALL.lock().unwrap_or_else(|error| error.into_inner());
    ensure!(
        directory.is_absolute()
            && directory.file_name().is_some()
            && !directory
                .components()
                .any(|part| part == Component::ParentDir),
        "Invalid Antigravity plugin directory"
    );
    for path in directory.ancestors().filter(|path| path.is_absolute()) {
        check_owned_path(path, true)?;
    }
    check_owned_path(&directory.join("hooks"), true)?;
    let manifest = directory.join("plugin.json");
    let hooks = directory.join("hooks.json");
    let stamp = directory.join(STAMP_PATH);
    for path in [&manifest, &hooks, &stamp] {
        check_owned_path(path, false)?;
    }
    // Continue to reject symlink replacements of previously managed files.
    for name in ["hooks/matou-hook.sh", "hooks/session-start.sh"] {
        check_owned_path(&directory.join(name), false)?;
    }
    if let Ok(bytes) = fs::read(&manifest)
        && let Ok(value) = serde_json::from_slice::<Value>(&bytes)
        && let Some(name) = value["name"].as_str()
    {
        ensure!(name == "matou", "Antigravity plugin belongs to {name}");
    }
    let hooks_json = plugin_hooks(&std::env::current_exe()?)?;
    let files = [
        (&manifest, PLUGIN_MANIFEST),
        (&hooks, hooks_json.as_str()),
        (&stamp, PLUGIN_STAMP),
    ];
    if files
        .iter()
        .all(|(path, content)| file_matches(path, content, 0o644))
    {
        return Ok(());
    }
    let mut directories = fs::DirBuilder::new();
    directories.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directories.mode(0o755);
    }
    directories.create(directory)?;
    for (path, contents) in files {
        write_atomic(path, contents, 0o644)?;
    }
    Ok(())
}

fn plugin_hooks(runtime: &Path) -> Result<String> {
    let hook = |event| -> Result<Value> {
        Ok(json!({"command": crate::native_hooks::antigravity_command(runtime, event)?}))
    };
    Ok(serde_json::to_string_pretty(&json!({"matou": {
        "SessionStart": [hook("session-start")?],
        "PreInvocation": [hook("observe")?],
        "PostInvocation": [hook("observe")?],
        "PreToolUse": [{"hooks": [hook("pre-tool-use")?]}],
        "PostToolUse": [{"hooks": [hook("post-tool-use")?]}],
        "Stop": [hook("observe")?]
    }}))?)
}

fn check_owned_path(path: &Path, directory: bool) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            if directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
            },
            "Unsafe Antigravity plugin path: {}",
            path.display()
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

fn file_matches(path: &Path, contents: &str, mode: u32) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.len() == contents.len() as u64)
        && fs::read(path).is_ok_and(|bytes| bytes == contents.as_bytes())
        && mode_matches(path, mode)
}

#[cfg(unix)]
fn mode_matches(path: &Path, mode: u32) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|metadata| metadata.permissions().mode() & 0o777 == mode)
}

#[cfg(not(unix))]
fn mode_matches(_path: &Path, _mode: u32) -> bool {
    true
}

fn write_atomic(path: &Path, contents: &str, _mode: u32) -> Result<()> {
    let mut temp =
        tempfile::NamedTempFile::new_in(path.parent().expect("plugin file has a parent"))?;
    temp.write_all(contents.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(_mode))?;
    }
    temp.persist(path)?;
    Ok(())
}

// The stamp fingerprints the native plugin files, including their modes.
const PLUGIN_MANIFEST: &str = r#"{
  "name": "matou",
  "version": "1.0.0",
  "description": "Matou lifecycle integration for Antigravity CLI"
}
"#;

const PLUGIN_STAMP: &str = "2.0.0:native-hooks\n";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_binding_never_guesses_or_mixes_windows() {
        assert_eq!(official_binding(&json!({"model":"gateway"})), None);
        assert_eq!(official_binding(&json!({"agentNeonWindow":42000})), Some(("gemini-4-neon-low",42000)));
        for row in [json!({"model":"new"}), json!({"contextWindow":30000}),
            json!({"model":"","contextWindow":40000}), json!({"model":"new","contextWindow":0})] {
            assert_eq!(official_binding(&json!({"agentNeonWindow":42000,"agentOfficial":row})), None);
        }
        let binding = json!({"agentNeonWindow":42000,"agentOfficial":{"model":"new","contextWindow":60000}});
        assert_eq!(official_binding(&binding), Some(("new",60000)));
    }

    #[test]
    fn neon_title_is_only_an_alias_for_the_verified_gateway_model() {
        let label = "Gemini 4 Neon (High)";
        let neon = "gemini-4-neon";
        assert_eq!(super::status_model(label, "1.5.32", Some(neon)), neon);
        assert_eq!(super::status_model(label, "1.5.32", None), label);
        assert_eq!(super::status_model(label, "1.5.33", Some(neon)), label);
        assert_eq!(super::status_model(label, "1.5.32", Some("flash")), label);
    }

    #[test]
    fn gateway_matches_only_the_exact_declared_model_and_protocol() {
        let mut env = BTreeMap::from([("AGY_LLM_GATEWAY_MODELS".into(), "gateway-b".into())]);
        assert!(!gateway_matches(&env, "gateway-b"));
        env.insert("AGY_LLM_GATEWAY_WIRE_PROTOCOL".into(), "openai".into());
        assert!(!gateway_matches(&env, "gateway-b"));
        env.insert("AGY_LLM_GATEWAY_WIRE_PROTOCOL".into(), "genai".into());
        assert!(!gateway_matches(&env, "gateway-a"));
        assert!(gateway_matches(&env, "gateway-b"));
    }

    #[test]
    fn launch_stagger_starts_immediately_when_alone_or_at_a_safe_phase() {
        let epoch = Instant::now();
        let mut stagger = LaunchStagger::new(epoch, Duration::from_secs(6));
        let at = |seconds| epoch + Duration::from_secs(seconds);
        assert!(stagger.is_ready("first", epoch));
        stagger.record_launch("first".into(), epoch);
        assert!(!stagger.is_ready("second", epoch));
        assert!(!stagger.is_ready("second", at(5)));
        assert!(stagger.is_ready("second", at(6)));
        assert!(stagger.is_ready("second", at(54)));
        assert!(!stagger.is_ready("second", at(55)));
        assert!(!stagger.is_ready("second", at(60)));
    }

    #[test]
    fn launch_stagger_spaces_a_batch_across_the_period_boundary() {
        let epoch = Instant::now();
        let mut stagger = LaunchStagger::new(epoch, Duration::from_secs(6));
        let at = |seconds| epoch + Duration::from_secs(seconds);
        for (id, seconds) in [("a", 50), ("b", 56), ("c", 62), ("d", 68)] {
            if id != "a" {
                assert!(!stagger.is_ready(id, at(seconds - 1)));
            }
            assert!(stagger.is_ready(id, at(seconds)));
            stagger.record_launch(id.into(), at(seconds));
        }
        assert!(!stagger.is_ready("e", at(120)));
        assert!(stagger.is_ready("e", at(134)));
    }

    #[test]
    fn launch_stagger_releases_inactive_cards_and_replaces_a_restarted_card() {
        let epoch = Instant::now();
        let mut stagger = LaunchStagger::new(epoch, Duration::from_secs(6));
        let restart = epoch + Duration::from_secs(15);
        stagger.record_launch("a".into(), epoch);
        assert!(stagger.is_ready("a", epoch));
        stagger.record_launch("a".into(), restart);
        assert!(stagger.is_ready("b", epoch + PHASE_PERIOD));
        assert!(!stagger.is_ready("b", restart));
        stagger.remove("a");
        assert!(stagger.is_ready("b", restart));

        stagger.record_launch("a".into(), restart);
        stagger.record_launch("b".into(), restart + Duration::from_secs(10));
        stagger.retain_active(|id| id == "b");
        assert!(stagger.is_ready("c", restart));
        assert!(!stagger.is_ready("c", restart + Duration::from_secs(10)));
    }

    #[test]
    fn launch_stagger_opens_a_window_at_the_widest_gap_when_the_ring_is_full() {
        let epoch = Instant::now();
        let at = |ms| epoch + Duration::from_millis(ms);
        for (count, step) in [(10, 6_000), (12, 5_000)] {
            let mut stagger = LaunchStagger::new(epoch, Duration::from_secs(6));
            for index in 0..count {
                stagger.record_launch(index.to_string(), at(index * step));
            }
            // Verify both edges of the window across the wrap back to phase zero.
            let midpoint = 60_000 - step / 2;
            assert!(!stagger.is_ready("new", at(midpoint - 251)));
            assert!(stagger.is_ready("new", at(midpoint - 250)));
            assert!(stagger.is_ready("new", at(midpoint)));
            assert!(stagger.is_ready("new", at(midpoint + 250)));
            assert!(!stagger.is_ready("new", at(midpoint + 251)));
        }

        let mut stagger = LaunchStagger::new(epoch, Duration::from_secs(6));
        for index in 0..65 {
            stagger.record_launch(index.to_string(), at(index * 60_000 / 65));
        }
        assert!(stagger.is_ready("new", at(60_000)));
    }

    #[test]
    fn launch_stagger_keeps_a_window_when_the_gap_is_half_the_period() {
        let epoch = Instant::now();
        let mut stagger = LaunchStagger::new(epoch, Duration::from_secs(30));
        let at = |ms| epoch + Duration::from_millis(ms);
        stagger.record_launch("a".into(), epoch);
        assert!(!stagger.is_ready("b", at(29_749)));
        assert!(stagger.is_ready("b", at(29_750)));
        assert!(stagger.is_ready("b", at(30_000)));
        assert!(stagger.is_ready("b", at(30_250)));
        assert!(!stagger.is_ready("b", at(30_251)));
    }

    #[test]
    fn launch_stagger_parses_the_launch_environment() {
        assert_eq!(
            LaunchStagger::from_environment(&BTreeMap::new()).min_gap,
            DEFAULT_GAP
        );
        for (value, expected) in [
            ("0", Duration::ZERO),
            ("350", Duration::from_millis(350)),
            ("30000", Duration::from_secs(30)),
            ("30001", Duration::from_secs(30)),
            ("18446744073709551616", Duration::from_secs(30)),
            ("-1", DEFAULT_GAP),
            ("1.5", DEFAULT_GAP),
            ("", DEFAULT_GAP),
            ("invalid", DEFAULT_GAP),
        ] {
            let stagger =
                LaunchStagger::from_environment(&[(STAGGER_OVERRIDE.into(), value.into())].into());
            assert_eq!(stagger.min_gap, expected, "{value:?}");
            if expected.is_zero() {
                let mut stagger = stagger;
                stagger.record_launch("a".into(), stagger.epoch);
                assert!(stagger.is_ready("b", stagger.epoch));
            }
        }
    }

    #[test]
    fn prepare_environment_honors_the_plugin_directory_override() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("shell-home");
        fs::create_dir(&home)?;
        let plugin = home.join("alternate-plugins/matou");
        let mut environment = BTreeMap::from([
            ("HOME".into(), root.path().as_os_str().to_owned()),
            (PLUGIN_OVERRIDE.into(), plugin.clone().into_os_string()),
        ]);

        prepare_environment(&home, &mut environment)?;

        assert_eq!(env_value(&environment, "HOME"), Some(home.as_os_str()));
        assert!(plugin.join("plugin.json").is_file());
        assert!(!home.join(".gemini").exists());
        Ok(())
    }
}

// The built-in account has no provider row. Its endpoint label is never
// interpreted as a URL or passed to the CLI.
pub(crate) const OAUTH: &str = "agy-google-oauth";
pub(crate) const OFFICIAL: &str = "Google OAuth";
pub(crate) const LEGACY_UNCONFIRMED_ACCOUNT: &str =
    "无法确认原 Google 账号，请在原账号下恢复或新建会话。Original Google account unconfirmed.";
pub(crate) const UNCONFIRMED_ACCOUNT: &str =
    "未检测到已登录的 Google 账号，请先在 Antigravity 登录或新建会话。Google OAuth login unconfirmed.";

// Official Antigravity conversations live in the local CLI SQLite catalog and
// are not account-locked by the CLI. Any valid local official card (legacy or
// previously pinned to another Google account) may resume under the currently
// signed-in local Google account, while foreign roots or corrupted pins stay blocked.
pub(crate) fn recoverable_google_binding(metadata: &Value, home: &Path) -> bool {
    let pinned = metadata.get("agentOAuthIdentity");
    if !pinned.is_none_or(|v| v.as_str().is_some_and(|s| !s.is_empty())) {
        return false;
    }
    let expected_root = endpoint_hash(&home.join(".gemini/antigravity-cli").to_string_lossy());
    let root_ok = match metadata.get("agentOfficialRoot") {
        Some(value) => value.as_str() == Some(expected_root.as_str()),
        None => pinned.is_some() || metadata["providerSource"] == OAUTH,
    };
    root_ok
        && (official_binding(metadata).is_some()
            || pinned.is_some()
            || metadata["providerSource"] == OAUTH)
}

// The native status line renamed the same official model in agy 1.6.
// Neither display label is a valid --model argument. Only translate a known
// pair on an official card, never a gateway label or a later model change.
pub(crate) fn native_resume_model(metadata: &Value) -> Option<&str> {
    let model = metadata["model"].as_str()?;
    match (official_binding(metadata), model) {
        (Some(("Gemini 4 Neon (High)", _)), "Gemini 4 Neon (High)" | "Gemini Neon (High)") => {
            Some("gemini-4-neon-high")
        }
        _ => Some(model),
    }
}

// Only the previous schema encoded the model implicitly. Never combine a
// partial new observation with a legacy window or a gateway's current model.
pub(crate) fn official_binding(metadata: &Value) -> Option<(&str, u64)> {
    let (model, window) = match metadata.get("agentOfficial") {
        Some(row) => (row["model"].as_str()?, row["contextWindow"].as_u64()?),
        None => ("gemini-4-neon-low", metadata["agentNeonWindow"].as_u64()?),
    };
    (window > 0 && !model.is_empty() && model.trim() == model
        && !model.chars().any(char::is_control) && valid_model_override(model))
        .then_some((model, window))
}

pub(crate) fn official_display_name(metadata: &Value) -> Option<&str> {
    metadata["agentOfficial"]["displayName"]
        .as_str()
        .or_else(|| metadata["expectedModelDisplay"].as_str())
        .filter(|s| !s.is_empty() && s.trim() == *s && !s.chars().any(char::is_control))
}

/// Match an `agy` statusLine model string against the launched official target.
/// `agy 1.5.32` accepts a CLI slug (`gemini-4-carbon-high`) on `--model` while
/// reporting its display label (`Gemini 4 Carbon (High)`) in statusLine JSON.
pub(crate) fn matches_official_model(metadata: &Value, expected: &str, reported: &str) -> bool {
    if reported == expected {
        return true;
    }
    metadata["providerSource"] == OAUTH
        && official_display_name(metadata).is_some_and(|label| label == reported)
}

pub(crate) fn official_target(model: &str) -> matou_native_core::provider_config::AgentTarget {
    matou_native_core::provider_config::AgentTarget {
        source: OAUTH.into(),
        provider_id: String::new(),
        model: model.into(),
    }
}

fn override_key(key: &OsStr) -> bool {
    gateway_variable(key)
        || gemini_variable(key)
        || key.to_str().is_some_and(|s| {
            let normalized;
            let s = if cfg!(windows) {
                normalized = s.to_ascii_uppercase();
                normalized.as_str()
            } else {
                s
            };
            s.starts_with("GEMINI_")
                || s.starts_with("GOOGLE_GEMINI_")
                || matches!(
                    s,
                    "MATOU_AGY_CARD_GATEWAY"
                        | "MATOU_AGY_WINDOW_MODEL"
                        | "GOOGLE_APPLICATION_CREDENTIALS"
                        | "GOOGLE_GENAI_USE_VERTEXAI"
                )
        })
}

fn gateway_matches(env: &BTreeMap<OsString, OsString>, model: &str) -> bool {
    !model.is_empty()
        && match env_value(env, "AGY_LLM_GATEWAY_MODELS") {
            Some(v) => v == model,
            None => env_value(env, "MATOU_AGY_WINDOW_MODEL").is_some_and(|v| v == model),
        }
        && env_value(env, "AGY_LLM_GATEWAY_WIRE_PROTOCOL").is_some_and(|v| v == "genai")
}

// 1.5.32 emits the built-in display label even when the gateway request
// carries the literal Neon ID and an independent LOW/MEDIUM effort. Do not
// infer the effort, provider or window from this text. Never map OAuth.
pub(crate) fn status_model<'a>(reported: &'a str, version: &str, pinned: Option<&str>) -> &'a str {
    match (version, pinned, reported) {
        ("1.5.32", Some("gemini-4-neon"), "Gemini 4 Neon (High)") => "gemini-4-neon",
        _ => reported,
    }
}

// Called inside the statusline child. Only attest the effective transport,
// never serialize the environment, an API key or account information.
pub(crate) fn live_transport(model: &str) -> Option<String> {
    let env: BTreeMap<_, _> = std::env::vars_os().collect();
    if !env.keys().any(|key| override_key(key)) {
        return Some(endpoint_hash(OFFICIAL));
    }
    let url = env_value(&env, "AGY_LLM_GATEWAY_URL")?.to_str()?;
    (!url.is_empty() && !env.keys().any(|k| gemini_variable(k)) && gateway_matches(&env, model))
        .then(|| endpoint_hash(url))
}

#[cfg(windows)]
mod windows_probe;

pub(crate) fn verified_version(version: &str) -> bool {
    // The CLI version is only a compatibility floor. The live payload must
    // still attest the model, transport, working directory and capacity.
    let mut parts = version.split('.');
    let parse = |part: Option<&str>| -> Option<u32> {
        let s = part?;
        let n = s.parse::<u32>().ok()?;
        (n.to_string() == s).then_some(n)
    };
    let (Some(major), Some(minor), Some(patch), None) = (
        parse(parts.next()),
        parse(parts.next()),
        parse(parts.next()),
        parts.next(),
    ) else {
        return false;
    };
    major == 1 && ((minor == 5 && patch >= 30) || minor >= 6)
}

impl LaunchPlan {
    pub(crate) fn native_summary_profile(&mut self, home: &Path) -> Result<()> {
        self.environment.retain(|key, _| !override_key(key));
        let profile = home.join(".gemini");
        ensure!(
            crate::antigravity_catalog::catalog_root(home, &self.environment)
                == profile.join("antigravity-cli"),
            "Unknown profile"
        );
        self.profile = Some(profile.clone());
        let digest = self.oauth_identity().context("Official subscription not confirmed")?;
        self.preferences["agentOAuthIdentity"] = json!(digest);
        self.argv
            .extend([OsString::from("--gemini_dir"), profile.into_os_string()]);
        Ok(())
    }

    pub(crate) fn use_shared_models(
        &mut self,
        home: &Path,
        windows: &BTreeMap<String, u64>,
        metadata: &Value,
    ) -> Result<()> {
        let (target, _, _) = self.route.as_ref().context("Missing card model")?;
        self.profile = Some(home.join(".gemini"));
        if target.source != OAUTH {
            let n = *windows.get(&target.model).context("Missing shared model")?;
            ensure!(
                self.preferences["agentContextWindow"]
                    .as_u64()
                    .is_none_or(|v| v == n),
                "Saved window conflict"
            );
            self.environment
                .remove(OsStr::new("AGY_LLM_GATEWAY_MODELS"));
            self.environment
                .insert("MATOU_AGY_WINDOW_MODEL".into(), target.model.clone().into());
            self.preferences["agentSharedWindow"] = json!(n);
            let mut pins = metadata["agentWindows"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            pins.insert(target.model.clone(), json!(n));
            self.preferences["agentWindows"] = Value::Object(pins);
        } else {
            ensure!(
                !windows.contains_key(&target.model),
                "Official and gateway model IDs collide"
            );
            self.preferences["agentSharedWindow"] = Value::Null;
            self.preferences["agentContextWindow"] = Value::Null;
        }
        self.verify_transport()
    }

    pub(crate) fn clone_for_status_probe(&self) -> Self {
        Self {
            search: None,
            executable: self.executable.clone(),
            argv: Vec::new(),
            cwd: self.cwd.clone(),
            environment: self.environment.clone(),
            mode: LaunchMode::Fresh,
            limitations: Vec::new(),
            verify_source: false,
            preferences: Value::Null,
            profile: self.profile.clone(),
            route: None,
        }
    }

    // Only short, local CLI status queries. Bound output, never reflect it in
    // diagnostics and never wait indefinitely on an unavailable keychain.
    fn local_status(&self, args: &[&str], official: bool) -> Result<String> {
        // The same binary and profile are used from inspection and launch.
        // A cold version check can exceed three seconds under concurrent load.
        let timeout = if args == ["--version"] {
            Duration::from_secs(6)
        } else if self.profile.is_some()
            || (official && matches!(self.mode, LaunchMode::Resume(_)))
        {
            Duration::from_secs(3)
        } else {
            // Cold local OAuth status regularly approaches one second on macOS.
            Duration::from_millis(1500)
        };
        self.local_status_with_timeout(args, official, timeout, 4096)
    }

    fn local_status_with_timeout(
        &self,
        args: &[&str],
        official: bool,
        timeout: Duration,
        limit: usize,
    ) -> Result<String> {
        use std::process::Command;
        let mut cmd = Command::new(&self.executable);
        cmd.current_dir(&self.cwd)
            .env_clear()
            .envs(&self.environment);
        let home = PathBuf::from(env_value(&self.environment, "HOME").context("Missing agy home")?);
        cmd.arg("--gemini_dir")
            .arg(self.profile.clone().unwrap_or_else(|| home.join(".gemini")));
        if official {
            for key in self.environment.keys().filter(|key| override_key(key)) {
                cmd.env_remove(key);
            }
        }
        let operation = if args == ["--version"] {
            "version check"
        } else if args == ["models"] {
            "models check"
        } else {
            "login check"
        };
        cmd.args(args);
        let output = bounded_output(cmd, operation, timeout, limit)?;
        Ok(std::str::from_utf8(&output)
            .context("Invalid agy status output")?
            .trim()
            .to_string())
    }

    pub(crate) fn official_models_output(&self) -> Result<String> {
        self.local_status_with_timeout(&["models"], true, Duration::from_secs(8), 64 * 1024)
    }

    // Match the version and exact status contract used by transport checks.
    // Never persist the account name or pass it to a gateway or the CLI.
    pub(crate) fn oauth_identity(&self) -> Option<String> {
        if !verified_version(&self.local_status(&["--version"], true).ok()?) {
            return None;
        }
        self.google_login_identity()
    }

    // Native resume only needs the exact login status. Managed model switching
    // also depends on the CLI's version-specific transport and window reports.
    fn google_login_identity(&self) -> Option<String> {
        let status = self.local_status(&["login", "--status"], true).ok()?;
        let name = status.strip_prefix("Signed in as ")?.strip_suffix(" (Google OAuth).")?;
        (!name.is_empty() && name.trim() == name && !name.chars().any(char::is_control))
            .then(|| endpoint_hash(&format!("agy-google-oauth\0{name}")))
    }

    /// Cold-start / on-demand recovery variant with an explicit login budget so
    /// multi-card startup contention does not silently drop OAuth identity.
    pub(crate) fn oauth_identity_with_budget(&self, login_timeout: Duration) -> Option<String> {
        if !verified_version(&self.local_status(&["--version"], true).ok()?) {
            return None;
        }
        let status = self
            .local_status_with_timeout(&["login", "--status"], true, login_timeout, 4096)
            .ok()?;
        let name = status.strip_prefix("Signed in as ")?.strip_suffix(" (Google OAuth).")?;
        (!name.is_empty() && name.trim() == name && !name.chars().any(char::is_control))
            .then(|| endpoint_hash(&format!("agy-google-oauth\0{name}")))
    }

    #[cfg(test)]
    pub(crate) fn oauth_available(&self) -> bool {
        self.oauth_identity().is_some()
    }

    pub(crate) fn bind_native_identity(&mut self, metadata: &Value) -> Result<()> {
        // A gateway may have an optional return destination. Do not prevent
        // resuming that gateway when its unrelated Google login is signed out.
        if self.route.as_ref().is_some_and(|(t, _, _)| t.source != OAUTH) {
            return Ok(());
        }
        let pinned = metadata.get("agentOAuthIdentity");
        let requires_identity = pinned.is_some()
            || official_binding(metadata).is_some()
            || metadata["providerSource"] == OAUTH
            || self.route.is_some();
        let local_home = env_value(&self.environment, "HOME")
            .map(Path::new)
            .filter(|home| {
                home.is_absolute()
                    && crate::antigravity_catalog::catalog_root(home, &self.environment)
                        == home.join(".gemini/antigravity-cli")
            });
        let overridden = self.environment.keys().any(|key| override_key(key));
        if !requires_identity && overridden {
            // Inherited settings may be ignored by the CLI. Carry only a
            // candidate until the independent statusline attests OAuth.
            if local_home.is_some()
                && let Some(digest) = self.oauth_identity_with_budget(Duration::from_secs(3))
            {
                self.preferences["oauthCandidate"] = json!(digest);
            }
            return Ok(());
        }
        let native_resume = matches!(self.mode, LaunchMode::Resume(_))
            && self.route.is_none()
            && self.profile.is_none()
            && !self.verify_source;
        let digest = if local_home.is_none() || overridden {
            None
        } else if self.profile.is_some() || self.verify_source {
            self.preferences["agentOAuthIdentity"].as_str().map(str::to_owned)
        } else if native_resume && requires_identity {
            self.google_login_identity()
        } else {
            self.oauth_identity_with_budget(Duration::from_secs(3))
        };
        if requires_identity {
            let account = digest.as_deref().context(UNCONFIRMED_ACCOUNT)?;
            let account_matches = pinned.and_then(Value::as_str) == Some(account);
            let local_rebind = local_home.is_some_and(|home| {
                recoverable_google_binding(metadata, home)
                    && (matches!(self.mode, LaunchMode::Resume(_) | LaunchMode::Fork(_))
                        || metadata["freshPermission"].is_string()
                        || self.route.is_some())
            });
            ensure!(account_matches || local_rebind, UNCONFIRMED_ACCOUNT);
        }
        if let Some(digest) = digest {
            self.preferences["agentOAuthIdentity"] = json!(digest);
        }
        Ok(())
    }
    pub(crate) fn verify_transport(&mut self) -> Result<()> {
        let (target, hash, _) = self.route.as_ref().context("Missing agy source")?;
        ensure!(
            matches!(self.mode, LaunchMode::Resume(_))
                || (self.profile.is_some() && matches!(self.mode, LaunchMode::Fresh)),
            "Missing agy resume identity"
        );
        let home = PathBuf::from(env_value(&self.environment, "HOME").context("Missing agy home")?);
        let profile = self.profile.clone().unwrap_or_else(|| home.join(".gemini"));
        ensure!(
            home.is_absolute()
                && crate::antigravity_catalog::catalog_root(&home, &self.environment)
                    == profile.join("antigravity-cli"),
            "Unconfirmed agy profile"
        );
        self.argv
            .extend([OsString::from("--gemini_dir"), profile.into_os_string()]);
        let verified = if target.source == OAUTH {
            let digest = self.oauth_identity().context("Google OAuth unavailable")?;
            self.preferences["agentOAuthIdentity"] = json!(digest);
            !self.environment.keys().any(|k| override_key(k))
        } else {
            ensure!(
                gateway_matches(&self.environment, &target.model),
                "Antigravity gateway model not confirmed"
            );
            ensure!(
                verified_version(&self.local_status(&["--version"], false)?),
                "Antigravity version not confirmed"
            );
            let status = self
                .local_status(&["login", "--status"], false)
                .context("Antigravity gateway status unavailable")?;
            status
                .strip_prefix("Signed in via Enterprise LLM Gateway (")
                .and_then(|s| s.strip_suffix(")."))
                .is_some_and(|url| {
                    let local = endpoint_hash(url);
                    match &self.search {
                        Some(r) => r.upstream_hash(&local)==Some(hash.as_str()),
                        None => local==*hash,
                    }
                })
        };
        ensure!(verified, "Antigravity source unconfirmed");
        self.verify_source = true;
        Ok(())
    }
}

// Both probes and the one-shot checkpoint process must finish *and* close
// stdout before the original conversation may be resumed. Never log output.
pub(crate) fn bounded_output(
    mut cmd: std::process::Command,
    operation: &str,
    timeout: Duration,
    limit: usize,
) -> Result<Vec<u8>> {
    #[cfg(unix)]
    use std::io::Read;
    use std::process::Stdio;
    let deadline = Instant::now() + timeout;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    let job = windows_probe::Job::prepare(&mut cmd)?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Cannot start Antigravity {operation}"))?;
    let mut output = Vec::new();
    let status = (|| -> Result<std::process::ExitStatus> {
        #[cfg(windows)]
        job.start(&child)?;
        let mut stdout = child.stdout.take().context("Missing agy status pipe")?;
        #[cfg(unix)]
        crate::agent_readiness::make_nonblocking(&stdout)?;
        loop {
            // Drain while running. Wait for EOF before reaping so a descendant
            // retaining stdout cannot outlive the deadline or reuse the group ID.
            #[cfg(unix)]
            let eof = {
                let remaining = limit + 1 - output.len();
                let read = (&mut stdout)
                    .take(remaining as u64)
                    .read_to_end(&mut output);
                ensure!(
                    output.len() <= limit,
                    "Antigravity {operation} output too long"
                );
                match read {
                    Ok(_) => true,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => false,
                    Err(e) => return Err(e.into()),
                }
            };
            #[cfg(windows)]
            let eof = windows_probe::drain(&mut stdout, &mut output, limit)?;
            if eof
                && let Some(status) = child
                    .try_wait()
                    .with_context(|| format!("Antigravity {operation} wait failed"))?
            {
                return Ok(status);
            }
            ensure!(
                Instant::now() < deadline,
                "Antigravity {operation} timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    })();
    #[cfg(windows)]
    drop(job); // Also reap descendants that closed stdout early.
    if status.is_err() {
        // SAFETY: this probe owns its process group and has not been reaped.
        #[cfg(unix)]
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }
    let status = status?;
    ensure!(
        status.success(),
        "Antigravity {operation} exited with {status}"
    );
    Ok(output)
}

#[cfg(all(test, unix))]
mod status_tests {
    use super::*;

    fn plan(dir: &Path) -> LaunchPlan {
        fs::create_dir_all(dir.join("trace")).unwrap();
        LaunchPlan {
            executable: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy-runner.sh"),
            argv: vec![],
            cwd: dir.to_owned(),
            environment: BTreeMap::from([
                ("HOME".into(), dir.as_os_str().to_owned()),
                ("AGY_TEST_TRACES".into(), dir.join("trace").into_os_string()),
                ("PATH".into(), "/bin:/usr/bin".into()),
            ]),
            mode: LaunchMode::Fresh,
            limitations: Vec::new(),
            verify_source: false,
            preferences: Value::Null,
            profile: None,
            search: None,
            route: None,
        }
    }

    #[test]
    fn legacy_google_resume_uses_only_the_original_local_profile() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path();
        let status = |login: &str| fs::write(home.join("agy"), format!(
            "case \"$3\" in --version) echo 1.6.1;; login) echo '{login}';; *) exit 1;; esac"
        ));
        status("Signed in as first (Google OAuth).")?;
        let resume = || {
            let mut launch = plan(home);
            launch.mode = LaunchMode::Resume("original".into());
            launch
        };
        let old = json!({
            "agentOfficialRoot": endpoint_hash(&home.join(".gemini/antigravity-cli").to_string_lossy()),
            "agentOfficial":{"model":"official-b","contextWindow":128000}
        });
        let mut launch = resume();
        launch.bind_native_identity(&old)?;
        let saved = &launch.preferences["agentOAuthIdentity"];
        assert!(saved.as_str().is_some_and(|value| value.len() == 64));
        let mut bound = old.clone();
        bound["agentOAuthIdentity"] = saved.clone();
        resume().bind_native_identity(&bound)?;
        status("Signed in as second (Google OAuth).")?;
        let mut switched = resume();
        switched.bind_native_identity(&bound)?;
        let rebound = &switched.preferences["agentOAuthIdentity"];
        assert!(rebound.as_str().is_some_and(|value| value.len() == 64));
        assert_ne!(rebound, saved);
        assert!(!rebound.to_string().contains("second"));
        assert!(plan(home).bind_native_identity(&old).is_err());
        for (key, value) in [
            ("agentOfficialRoot", json!("foreign")),
            ("agentOAuthIdentity", Value::Null),
        ] {
            let mut invalid = old.clone();
            invalid[key] = value;
            assert!(resume().bind_native_identity(&invalid).is_err(), "{key}");
        }
        status("Not signed in.")?;
        assert!(resume().bind_native_identity(&old).is_err());
        assert!(resume().bind_native_identity(&bound).is_err());
        Ok(())
    }

    #[test]
    fn agy_status_rebinds_to_current_google_account_on_restore() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut launch = plan(root.path());
        let status = |name: &str| fs::write(root.path().join("agy"), format!(
            "case \"$3\" in --version) echo '1.5.30';; login) echo 'Signed in as {name} (Google OAuth).';; *) exit 1;; esac"
        ));
        status("first-fixture")?;
        let old = json!({"agentOfficial":{"model":"official-b","contextWindow":128000}});
        assert!(launch.bind_native_identity(&old).is_err());
        launch.bind_native_identity(&Value::Null)?;
        let binding = launch.preferences.clone();
        assert_eq!(binding["agentOAuthIdentity"].as_str().unwrap().len(), 64);
        assert!(!binding.to_string().contains("first-fixture"));
        launch.mode = LaunchMode::Resume("fixture".into());
        launch.bind_native_identity(&binding)?;
        status("second-fixture")?;
        launch.bind_native_identity(&binding)?;
        let second = launch.preferences["agentOAuthIdentity"].as_str().unwrap().to_owned();
        assert_eq!(second.len(), 64);
        assert_ne!(second, binding["agentOAuthIdentity"].as_str().unwrap());
        assert!(!second.contains("second-fixture"));
        fs::write(
            root.path().join("agy"),
            "case \"$3\" in --version) echo '1.5.30';; login) echo 'Not signed in.';; *) exit 1;; esac",
        )?;
        let error = launch.bind_native_identity(&binding).unwrap_err();
        assert!(!error.to_string().contains("fixture"));
        status("first-fixture")?;
        launch.environment.insert("AGY_LLM_GATEWAY_URL".into(), "http://127.0.0.1".into());
        assert!(launch.bind_native_identity(&binding).is_err());
        Ok(())
    }

    #[test]
    fn agy_status_identity_is_checked_every_time() -> Result<()> {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        for (version, login, ok) in [
            ("1.5.30", "Signed in as fixture (Google OAuth).", true),
            ("1.5.27", "Signed in as fixture (Google OAuth).", false),
            ("1.5.30", "Signed in as   (Google OAuth).", false),
            ("1.5.30", "Signed in as fixture\t (Google OAuth).", false),
            ("1.5.31", "Signed in as fixture (Google OAuth).", true),
            ("1.6.0", "Signed in as fixture (Google OAuth).", true),
            ("1.6.1", "Signed in as fixture (Google OAuth).", true),
            ("2.0.0", "Signed in as fixture (Google OAuth).", false),
            (
                "1.5.30",
                "Signed in via Enterprise LLM Gateway (http://127.0.0.1).",
                false,
            ),
            ("1.5.30", "Not signed in.", false),
        ] {
            fs::write(
                root.path().join("agy"),
                format!(
                    "case \"$3\" in --version) echo '{version}';; login) echo '{login}';; *) exit 1;; esac"
                ),
            )?;
            assert_eq!(plan.oauth_available(), ok);
        }
        Ok(())
    }

    #[test]
    fn agy_compatible_patch_still_requires_the_status_contract() {
        assert!(verified_version("1.5.32"));
        assert!(verified_version("1.6.0"));
        assert!(verified_version("1.6.1"));
        for version in ["1.5.29", "1.5.31-beta", "2.0.0", "1.5.31.extra", "1.5.+33"] {
            assert!(!verified_version(version));
        }
    }

    #[test]
    fn agy_status_accepts_cold_login_within_interactive_budget() -> Result<()> {
        let root=tempfile::tempdir()?;
        let plan=plan(root.path());
        fs::write(root.path().join("agy"),"/bin/sleep 1; echo ready")?;
        assert_eq!(plan.local_status(&["login","--status"],true)?,"ready");
        Ok(())
    }

    #[test]
    fn agy_status_stalled_child_times_out_and_is_reaped() -> Result<()> {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        fs::write(root.path().join("agy"), "echo $$ > pid; exec /bin/sleep 10")?;
        let start = Instant::now();
        let err = plan.local_status(&["login", "--status"], true).unwrap_err();
        assert!(err.to_string().contains("timed out"));
        assert!(start.elapsed() < Duration::from_secs(3));
        let pid = fs::read_to_string(root.path().join("pid"))?
            .trim()
            .parse::<i32>()?;
        // Only our own unreaped direct child could match.
        assert_eq!(
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        Ok(())
    }

    #[test]
    fn agy_status_overflow_is_rejected_before_pipe_blocks() -> Result<()> {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        fs::write(
            root.path().join("agy"),
            "exec /usr/bin/head -c 1048576 /dev/zero",
        )?;
        let error = plan.local_status(&["login", "--status"], true).unwrap_err();
        assert!(error.to_string().contains("too long"), "{error}");
        Ok(())
    }

    #[test]
    fn agy_status_does_not_accept_an_open_writer_after_parent_exits() -> Result<()> {
        let root = tempfile::tempdir()?;
        let plan = plan(root.path());
        fs::write(root.path().join("agy"), "sleep 2 & echo partial; exit 0")?;
        let start = Instant::now();
        assert!(plan.local_status(&["login", "--status"], true).is_err());
        assert!(start.elapsed() < Duration::from_millis(1800));
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod windows_status_tests {
    use super::*;

    #[test]
    fn agy_status_windows_job_pipe_and_identity() -> Result<()> {
        let root = tempfile::Builder::new().prefix("测试 profile ").tempdir()?;
        let dir = root.path();
        let plan = LaunchPlan {
            executable: dir.join("probe.cmd"),
            argv: vec![],
            cwd: dir.to_owned(),
            environment: BTreeMap::from([
                ("HOME".into(), dir.as_os_str().to_owned()),
                ("USERPROFILE".into(), dir.as_os_str().to_owned()),
                ("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap()),
                ("google_application_credentials".into(), "fixture".into()),
                ("agy_llm_gateway_url".into(), "fixture".into()),
            ]),
            mode: LaunchMode::Fresh,
            limitations: Vec::new(),
            verify_source: false,
            preferences: Value::Null,
            profile: None,
            search: None,
            route: None,
        };
        for (version, expected) in [("1.5.30", true), ("1.5.27", false)] {
            fs::write(
                &plan.executable,
                format!(
                    "@echo off\r\nif defined GOOGLE_APPLICATION_CREDENTIALS exit /b 2\r\nif defined AGY_LLM_GATEWAY_URL exit /b 2\r\nif \"%~3\"==\"--version\" (echo {version}& exit /b 0)\r\necho Signed in as fixture (Google OAuth).\r\nexit /b 0\r\n"
                ),
            )?;
            assert_eq!(plan.oauth_available(), expected);
        }
        fs::write(
            &plan.executable,
            "@echo off\r\nfor /L %%i in (1,1,10000) do echo 1234567890\r\n",
        )?;
        let err = plan.local_status(&["login", "--status"], true).unwrap_err();
        assert!(err.to_string().contains("too long"), "{err}");
        // The wrapper exits, but its child inherits stdout and holds a file open.
        fs::write(
            dir.join("hold.cmd"),
            "@echo off\r\ncall :hold >held\r\nexit /b\r\n:hold\r\necho ready>started\r\nfor /L %%i in (1,1,10000000) do rem wait\r\nexit /b\r\n",
        )?;
        fs::write(
            &plan.executable,
            "@echo off\r\nstart \"\" /b \"%SystemRoot%\\System32\\cmd.exe\" /d /c hold.cmd\r\necho partial\r\nexit /b 0\r\n",
        )?;
        let start = Instant::now();
        let err = plan.local_status(&["login", "--status"], true).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(dir.join("started").exists());
        while let Err(err) = fs::remove_file(dir.join("held")) {
            if start.elapsed() > Duration::from_secs(4) {
                return Err(err.into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}
