//! Prepare a fresh Codex TUI for the owner to launch on an existing card.
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
#[cfg(unix)]
use matou_native_core::provider_launch::resolve_command_with_login_path;
use matou_native_core::{
    provider_launch::{EFFORTS, validate_cwd},
    pty::{LaunchProfile, ShellLaunch, get_var},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::codex_permissions;

pub(crate) mod compaction;

// Matou binding only; never supplied as a Codex model_provider override.
pub(crate) const NATIVE: &str = "codex-native";

pub(crate) const STARTUP_GRACE: Duration = Duration::from_millis(150);

pub(crate) struct CodexLaunch {
    pub launch: ShellLaunch,
    pub router: Option<compaction::Router>,
    pub search: Option<crate::agent_search::Router>,
    pub provider_config_id: String,
    pub agent_binding: Option<Value>,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub permission_mode: &'static str,
    pub permission_warning: Option<&'static str>,
}

pub(crate) fn first_screen_ready(elapsed: Duration, emitted_output: bool) -> bool {
    elapsed >= STARTUP_GRACE && emitted_output
}

pub(crate) fn shell_environment_path_arg(name: &str, path: &Path) -> Option<String> {
    let path = std::path::absolute(path).ok()?;
    let path = path.to_str()?;
    #[cfg(windows)]
    let path = path.replace('\\', "/");
    Some(format!(
        "shell_environment_policy.set.{name}={}",
        json!(path)
    ))
}

pub(crate) fn finish_argv(
    argv: &mut Vec<String>,
    status_directory: Option<&Path>,
    roles_file: &Path,
    subcommand: Option<Vec<String>>,
) {
    if let Some(status_arg) =
        status_directory.and_then(|path| shell_environment_path_arg("MATOU_AGENT_STATUS_DIR", path))
    {
        argv.extend(["-c".into(), status_arg]);
    }
    // The first save can happen after this process starts. Its role file is
    // independent of whether the optional HUD status directory is writable.
    if let Some(roles_arg) = shell_environment_path_arg("MATOU_FOREMAN_ROLES_FILE", roles_file) {
        argv.extend(["-c".into(), roles_arg]);
    }
    argv.extend(subcommand.into_iter().flatten());
}

#[derive(Debug)]
struct MissingCommand(String);

impl std::fmt::Display for MissingCommand {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for MissingCommand {}

pub(crate) fn failure_message(error: &anyhow::Error) -> String {
    if let Some(missing) = error.downcast_ref::<MissingCommand>() {
        return missing.to_string();
    }
    let reason = error.root_cause().to_string();
    if std::env::var("MATOU_LOCALE").as_deref() == Ok("en") {
        format!("Codex failed to start: {reason}")
    } else {
        format!("Codex 启动失败：{reason}")
    }
}

#[cfg(test)]
pub(crate) fn prepare(
    data_root: &Path,
    cwd: &Path,
    permission_mode: Option<&Value>,
    environment: BTreeMap<OsString, OsString>,
    cols: u16,
    rows: u16,
) -> Result<CodexLaunch> {
    prepare_for_card(
        data_root,
        cwd,
        permission_mode,
        environment,
        cols,
        rows,
        None,
        None,
    )
}

pub(crate) fn prepare_for_card(
    data_root: &Path,
    cwd: &Path,
    permission_mode: Option<&Value>,
    mut environment: BTreeMap<OsString, OsString>,
    cols: u16,
    rows: u16,
    binding: Option<&Value>,
    access: Option<&compaction::SubscriptionAccess>,
) -> Result<CodexLaunch> {
    validate_cwd(cwd)?;
    let command = matou_native_core::agent_cli::AgentCli::Codex.command(&environment);
    let path = Path::new(&command);
    let cwd = std::path::absolute(cwd)?;
    #[cfg(unix)]
    let executable = resolve_command_with_login_path(path, &cwd, &mut environment).ok();
    #[cfg(not(unix))]
    let executable = resolve_executable(path, &cwd, &environment);
    let executable = executable.with_context(|| {
        // Show the command name in the prompt without exposing a local path.
        let command = path.file_name().unwrap_or(OsStr::new("codex")).to_string_lossy();
        MissingCommand(if environment.get(OsStr::new("MATOU_LOCALE")).is_some_and(|value| value == "en") {
            format!("Codex CLI ({command}) was not found. Install it and ensure `{command}` is on PATH, then try again.")
        } else {
            format!("未检测到 Codex（命令：{command}）。请先安装并确保 `{command}` 在 PATH 中，再重试。")
        })
    })?;

    use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
    let store = ProviderConfigStore::new(data_root, ProviderConfigLocale::En);
    let mut route = if binding.is_some_and(|b| b["providerSource"] == NATIVE) {
        None
    } else {
        store.agent_launch("codex", binding)?
    };
    if let Some(r) = &mut route
        && r.needs_adapter()
        && !r.is_managed_subscription()
        && r.effort.is_none()
    {
        r.effort = store.default_effort_for("codex", &r.target)?;
    }
    let allocation = if binding.is_none() {
        store.agent_allocation("codex")?
    } else {
        None
    };
    let provider = if let Some(route) = &route {
        json!({"id":route.target.provider_id,"model":route.target.model,"reasoningEffort":route.effort})
    } else if let Some(b) = binding.filter(|b| b["providerConfigId"] == NATIVE || b["providerSource"] == NATIVE) {
        json!({
            "id": NATIVE,
            "model": b["model"].as_str().unwrap_or_default(),
            "reasoningEffort": b["agentEffort"].as_str().or_else(|| b["reasoningEffort"].as_str()).unwrap_or_default(),
        })
    } else if let Some(plan) = &allocation {
        // A native default deliberately has no AgentRoute. It does not mean
        // the legacy active API gateway should supply a key, URL or model.
        let index = plan["defaultIndex"]
            .as_u64()
            .context("Missing Codex default")? as usize;
        ensure!(
            plan["rows"][index]["target"]["source"] == NATIVE,
            "Codex default changed"
        );
        json!({"id": NATIVE})
    } else {
        active_provider(data_root)?
    };
    ensure!(
        provider["kind"] != "subscription",
        "Subscription launch service is unavailable"
    );
    let field = |key: &str| provider[key].as_str().unwrap_or_default().trim();
    let model = field("model");
    let mut argv = vec!["-c".into(), "check_for_update_on_startup=false".into()];
    // Codex records the provider ID in the thread header. Only newly allocated
    // managed cards get a logical ID. Legacy sessions retain their endpoint ID.
    let stable = route.is_some()
        && match binding {
            Some(meta) => meta["agentCodexStable"] == true,
            None => allocation.is_some(),
        };
    ensure!(
        route
            .as_ref()
            .is_none_or(|r| !r.is_managed_subscription() || stable),
        "Codex subscription requires a managed thread"
    );
    let router = match &route {
        Some(route) => {
            managed_provider_for_card(route, &mut argv, &mut environment, stable, access)?
        }
        None => None,
    };
    // Codex 0.169 offers to replace GPT-5.5 on startup. On a managed
    // connection the proposed successor may not even be allocated. Keep
    // the explicit selection for this launch only, including cold resumes.
    if stable && model == "gpt-5.5" {
        argv.extend(["-c".into(), r#"notice.model_migrations={"gpt-5.5"="gpt-6-sol"}"#.into()]);
    }
    if (route.is_some() || provider["id"] == NATIVE) && title_model(model) && default_title(&cwd, &environment) {
        argv.extend(["-c".into(), MODEL_TITLE.into()]);
    }
    if let Some(status_line) = status_line_arg(&cwd, &environment) {
        argv.extend(["-c".into(), status_line]);
    }
    let native_official = route.is_none() && provider["id"] == NATIVE;
    let reasoning_effort = Some(field("reasoningEffort")).filter(|effort| {
        !effort.is_empty()
            && *effort != "follow"
            && (route.is_some()
                || EFFORTS.contains(effort)
                || (native_official
                    && crate::host::agent_switch::official_codex::is_supported_effort(effort)))
    });
    // Persist only CLI-visible effort here. The bridge's actual choice lives in
    // agentEffort; permission restarts compare reasoningEffort with CLI events.
    let reasoning_effort = reasoning_effort.filter(|v| {
        (native_official && crate::host::agent_switch::official_codex::is_supported_effort(v))
            || matou_native_core::provider_config::CODEX_EFFORTS.contains(v)
            || *v == "max"
                && route.as_ref().map_or_else(
                    || {
                        matou_native_core::provider_config::effort_options(
                            &provider, "codex", model,
                        )
                        .is_some_and(|levels| levels.contains(v))
                    },
                    |r| !r.needs_adapter(),
                )
    });
    if let Some(effort) = reasoning_effort {
        argv.extend([
            "-c".into(),
            format!("model_reasoning_effort={}", json!(effort)),
        ]);
    }
    if !model.is_empty() {
        argv.extend(["--model".into(), model.into()]);
    }
    let (permission_mode, permission_warning) =
        codex_permissions::append_args(&mut argv, permission_mode, &cwd, &environment);
    environment.insert("TERM".into(), "xterm-256color".into());
    for (name, value) in [
        ("OPENAI_API_KEY", field("apiKey")),
        ("OPENAI_BASE_URL", field("endpoint").trim_end_matches('/')),
    ] {
        if !value.is_empty() {
            environment.insert(name.into(), value.into());
        }
    }
    let mut agent_binding = route.as_ref().map(|r| r.binding());
    if agent_binding.is_none()
        && let Some(b) = binding.filter(|b| b["providerSource"] == NATIVE)
    {
        agent_binding = Some(json!({
            "providerSource": NATIVE,
            "providerConfigId": "",
            "model": model,
            "agentEffort": reasoning_effort,
            "reasoningEffort": reasoning_effort,
            "agentEndpointHash": crate::host::agent_switch::official_codex::OFFICIAL_HASH,
            "agentContextWindow": b["agentContextWindow"],
        }));
    }
    let search = if let Some(s) = store.agent_search("codex", binding)? {
        let metadata = agent_binding.get_or_insert_with(|| {
            json!({
                "providerSource": NATIVE,
                "providerConfigId": "",
                "model": model,
                "agentEffort": reasoning_effort,
                "reasoningEffort": reasoning_effort,
                "agentEndpointHash": crate::host::agent_switch::official_codex::OFFICIAL_HASH,
            })
        });
        if route.is_some() && stable {
            metadata["agentCodexStable"] = json!(true);
        }
        Some(crate::agent_search::codex_with_access(
            &s,
            metadata,
            &mut argv,
            &mut environment,
            access.cloned(),
        )?)
    } else {
        if let Some(metadata) = &mut agent_binding
            && route.is_some()
            && stable
        {
            metadata["agentCodexStable"] = json!(true);
        }
        None
    };
    Ok(CodexLaunch {
        router,
        search,
        launch: ShellLaunch {
            profile: LaunchProfile::Codex,
            executable,
            argv,
            cwd,
            data_root: data_root.to_owned(),
            inherited_env: BTreeMap::new(),
            env: environment,
            cols,
            rows,
        },
        agent_binding,
        provider_config_id: field("id").to_owned(),
        model: model.to_owned(),
        reasoning_effort: reasoning_effort.map(str::to_owned),
        permission_mode,
        permission_warning,
    })
}

// Both endpoint-bound and stable providers use the same stock TUI. The
// provider boundary is enforced separately, never inferred from the slug.
pub(crate) fn title_model(model: &str) -> bool {
    model.len() <= 256
        && model.split('/').all(|part| {
            part.as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
                && part
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && !part.contains("..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        })
}

pub(crate) const STABLE_PROVIDER: &str = "matou_managed";

#[cfg(test)]
fn managed_provider(
    route: &matou_native_core::provider_config::AgentRoute,
    argv: &mut Vec<String>,
    environment: &mut BTreeMap<OsString, OsString>,
) -> Result<Option<compaction::Router>> {
    managed_provider_for_card(route, argv, environment, false, None)
}

fn managed_provider_for_card(
    route: &matou_native_core::provider_config::AgentRoute,
    argv: &mut Vec<String>,
    environment: &mut BTreeMap<OsString, OsString>,
    stable: bool,
    access: Option<&compaction::SubscriptionAccess>,
) -> Result<Option<compaction::Router>> {
    let router = compaction::Router::start_with_access(route, environment, access)?;
    let (base, key) = match &router {
        Some(local) => (local.base_url.as_str(), &local.token),
        None => (route.endpoint.trim_end_matches('/'), &route.api_key),
    };
    // A dedicated Responses provider never selects the user's ChatGPT login.
    let name = if stable {
        STABLE_PROVIDER.to_owned()
    } else {
        format!("matou_{}", &route.endpoint_hash()[..16])
    };
    let mut overrides = vec![
        format!("model_provider={}", json!(name)),
        format!("model_providers.{name}.name={}", json!(name)),
        format!("model_providers.{name}.base_url={}", json!(base)),
        format!("model_providers.{name}.env_key=\"MATOU_CODEX_ROUTE_KEY\""),
        format!("model_providers.{name}.wire_api=\"responses\""),
        format!("model_providers.{name}.requires_openai_auth=false"),
    ];
    if route.is_managed_subscription() {
        // The engine owns quota/cooldown. Never replay a failed prompt.
        overrides.push(format!("model_providers.{name}.request_max_retries=0"));
        overrides.push(format!("model_providers.{name}.stream_max_retries=0"));
    }
    if route.needs_adapter() {
        // The native hosted web_search tool is not a Chat tool. A separate
        // search assignment, when present, is installed independently.
        overrides.push("web_search=\"disabled\"".into());
    }
    if router.is_some() {
        // Never send the local exchange (including its run token) through an
        // inherited HTTP proxy. Preserve exclusions for all other destinations.
        let mut bypass = get_var(environment, "NO_PROXY")
            .or_else(|| get_var(environment, "no_proxy"))
            .unwrap_or_default()
            .to_owned();
        if !bypass.is_empty() {
            bypass.push(",");
        }
        bypass.push("127.0.0.1");
        environment.insert("NO_PROXY".into(), bypass.clone());
        if !cfg!(windows) {
            environment.insert("no_proxy".into(), bypass);
        }
        overrides.push("shell_environment_policy.set.MATOU_CODEX_ROUTE_KEY=\"\"".into());
        overrides.push(format!(
            "model_providers.{name}.capabilities.remote_compaction=\"unsupported\""
        ));
        overrides.push(format!("model_providers.{name}.supports_websockets=false"));
    }
    if let Some(window) = route.context_window {
        overrides.push(format!("model_context_window={window}"));
    }
    for arg in overrides {
        argv.extend(["-c".into(), arg]);
    }
    environment.retain(|key, _| {
        ![
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "CODEX_API_KEY",
            "MATOU_CODEX_ROUTE_KEY",
        ]
        .iter()
        .any(|k| key.eq_ignore_ascii_case(OsStr::new(k)))
    });
    environment.insert("MATOU_CODEX_ROUTE_KEY".into(), key.clone().into());
    Ok(router)
}

pub(crate) fn config_root<'a>(get: impl Fn(&str) -> Option<&'a OsStr>) -> Option<PathBuf> {
    let get = |key| get(key).filter(|value| !value.is_empty());
    if let Some(root) = get("CODEX_HOME") {
        return Some(PathBuf::from(root));
    }
    #[cfg(windows)]
    let home = get("USERPROFILE").or_else(|| get("HOME"));
    #[cfg(not(windows))]
    let home = get("HOME");
    home.map(|home| Path::new(home).join(".codex"))
}

#[derive(Default, Deserialize)]
struct StatusLineConfig {
    tui: Option<CodexTuiConfig>,
    project_root_markers: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct CodexTuiConfig {
    status_line: Option<Vec<String>>,
}

fn read_status_line_config(root: &Path) -> Option<StatusLineConfig> {
    match fs::read_to_string(root.join("config.toml")) {
        Ok(contents) => toml::from_str(&contents).ok(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(StatusLineConfig::default()),
        Err(_) => None,
    }
}

pub(crate) const MODEL_TITLE: &str = r#"tui.terminal_title=["thread-id","model"]"#;

pub(crate) fn default_title(cwd: &Path, env: &BTreeMap<OsString, OsString>) -> bool {
    let Some(home) = config_root(|key| get_var(env, key)) else {
        return false;
    };
    // Include profile-specific settings. Never change a user's title format.
    fn clear(dir: &Path) -> bool {
        fn contains_title(value: &toml::Value) -> bool {
            value.as_table().is_some_and(|table| {
                table.contains_key("terminal_title") || table.values().any(contains_title)
            })
        }
        match fs::read_to_string(dir.join("config.toml")) {
            Ok(text) => toml::from_str::<toml::Value>(&text).is_ok_and(|v| !contains_title(&v)),
            Err(err) => err.kind() == io::ErrorKind::NotFound,
        }
    }
    let root = cwd.join(home);
    let Some(cfg) = read_status_line_config(&root) else {
        return false;
    };
    let markers = cfg
        .project_root_markers
        .unwrap_or_else(|| vec![".git".into()]);
    let project = cwd
        .ancestors()
        .find(|dir| markers.iter().any(|name| dir.join(name).exists()))
        .unwrap_or(cwd);
    clear(&root)
        && cwd
            .ancestors()
            .take_while(|dir| dir.starts_with(project))
            .all(|dir| clear(&dir.join(".codex")))
}

fn status_line_arg(cwd: &Path, environment: &BTreeMap<OsString, OsString>) -> Option<String> {
    let root = config_root(|key| get_var(environment, key))
        .map(|root| cwd.join(root))
        .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))?;
    let config = read_status_line_config(&root)?;
    let cwd = cwd.canonicalize().ok()?;
    let root = root.canonicalize().unwrap_or(root);
    let default_markers = [".git".to_owned()];
    let markers = config
        .project_root_markers
        .as_deref()
        .unwrap_or(&default_markers);
    let project_root = cwd
        .ancestors()
        .find(|dir| {
            markers.iter().any(|marker| {
                let path = dir.join(marker);
                path.exists() && (marker != ".git" || !path.is_dir() || path.join("HEAD").exists())
            })
        })
        .unwrap_or(&cwd);
    for dir in cwd
        .ancestors()
        .take_while(|dir| dir.starts_with(project_root))
    {
        let project_config = dir.join(".codex");
        if project_config != root
            && project_config.canonicalize().ok().as_ref() != Some(&root)
            && read_status_line_config(&project_config)?
                .tui
                .and_then(|tui| tui.status_line)
                .is_some()
        {
            // Codex decides whether to trust a project layer and apply its settings.
            return None;
        }
    }

    let items = config
        .tui
        .and_then(|tui| tui.status_line)
        .unwrap_or_else(|| vec!["fast-mode".into()]);
    let has_speed = items.iter().any(|item| item == "fast-mode");
    let mut added_speed = false;
    let items: Vec<_> = items
        .iter()
        .filter_map(|item| {
            let item = match item.as_str() {
                "model" | "model-name" | "current-dir" | "thread-name" | "git-branch"
                | "context-remaining" | "context-used" | "context-usage" => return None,
                "model-with-reasoning" if has_speed => return None,
                "model-with-reasoning" => "fast-mode",
                item => item,
            };
            if item == "fast-mode" && std::mem::replace(&mut added_speed, true) {
                return None;
            }
            Some(item)
        })
        .collect();
    Some(format!("tui.status_line={}", json!(items)))
}

pub(crate) fn active_provider(data_root: &Path) -> Result<Value> {
    let state: Value = match fs::read(data_root.join("provider-config.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("Invalid provider configuration JSON"))?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => Value::Null,
        Err(error) => return Err(error).context("Read provider configuration"),
    };
    if state["version"] == 1
        && let Some(providers) = state["providers"]["codex"].as_array()
        && let Some(active_ids) = state["activeProviderIds"].as_object()
        && let Some(first) = providers.first()
    {
        let selected = active_ids.get("codex").and_then(Value::as_str);
        let provider = providers
            .iter()
            .find(|entry| entry["id"].as_str().is_some_and(|id| Some(id) == selected))
            .unwrap_or(first);
        ensure!(
            provider["id"].is_string(),
            "Invalid Codex provider configuration"
        );
        return Ok(provider.clone());
    }
    Ok(json!({"id": "openai-official", "endpoint": "https://api.openai.com/v1"}))
}

pub(crate) fn resolve_executable(
    path: &Path,
    cwd: &Path,
    environment: &BTreeMap<OsString, OsString>,
) -> Option<PathBuf> {
    #[cfg(windows)]
    let check = |path: PathBuf| {
        if path.extension().is_some() {
            return executable_at(path);
        }
        let extensions = get_var(environment, "PATHEXT").unwrap_or(OsStr::new(".EXE;.CMD;.BAT"));
        std::env::split_paths(extensions)
            .filter_map(|extension| extension.to_str()?.strip_prefix('.').map(str::to_owned))
            .filter(|extension| {
                ["exe", "cmd", "bat"]
                    .iter()
                    .any(|allowed| extension.eq_ignore_ascii_case(allowed))
            })
            .chain(["exe".to_owned(), "cmd".to_owned()])
            .find_map(|extension| executable_at(path.with_extension(extension)))
    };
    #[cfg(not(windows))]
    let check = executable_at;
    if path.file_name() != Some(path.as_os_str()) {
        return check(cwd.join(path));
    }
    get_var(environment, "PATH")
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| check(cwd.join(dir).join(path)))
}

fn executable_at(path: PathBuf) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
        if unsafe { libc::access(name.as_ptr(), libc::X_OK) } != 0 {
            return None;
        }
    }
    Some(path)
}

#[cfg(windows)]
pub(crate) fn is_batch(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cmd") || extension.eq_ignore_ascii_case("bat")
        })
}

const WINDOWS_BATCH_COMMAND_LINE_BUDGET: usize = 7_500;
const WINDOWS_NATIVE_COMMAND_LINE_BUDGET: usize = 30_000;
const CMD_WRAPPER_OVERHEAD: usize = 256;

fn command_line_units(executable: &Path, argv: &[String]) -> usize {
    executable
        .to_string_lossy()
        .encode_utf16()
        .count()
        + argv
            .iter()
            .map(|argument| argument.encode_utf16().count() + 1)
            .sum::<usize>()
}

pub(crate) fn codex_command_line_over_budget(
    executable: &Path,
    argv: &[String],
    batch: bool,
) -> Option<usize> {
    #[cfg(windows)]
    {
        codex_command_line_over_budget_for_platform(executable, argv, batch, true)
    }
    #[cfg(not(windows))]
    {
        let _ = (executable, argv, batch);
        None
    }
}

pub(crate) fn codex_command_line_over_budget_for_platform(
    executable: &Path,
    argv: &[String],
    batch: bool,
    windows: bool,
) -> Option<usize> {
    if !windows {
        return None;
    }
    let length = command_line_units(executable, argv)
        + batch.then_some(CMD_WRAPPER_OVERHEAD).unwrap_or_default();
    let budget = if batch {
        WINDOWS_BATCH_COMMAND_LINE_BUDGET
    } else {
        WINDOWS_NATIVE_COMMAND_LINE_BUDGET
    };
    (length > budget).then_some(length)
}

#[cfg(windows)]
pub(crate) fn run_batch_agent(args: impl IntoIterator<Item = OsString>) -> i32 {
    let mut args = args.into_iter();
    let Some(path) = args.next().map(PathBuf::from) else {
        return 2;
    };
    if !path.is_absolute() || !is_batch(&path) || !path.is_file() {
        eprintln!(
            "Codex batch agent path is invalid: {}",
            path.to_string_lossy()
        );
        return 2;
    }
    match std::process::Command::new(path).args(args).status() {
        Ok(status) => {
            let code = status.code().unwrap_or(1);
            if code != 0 {
                eprintln!("Codex batch agent exited with code {code}");
            }
            code
        }
        Err(error) => {
            if error
                .to_string()
                .contains("batch file arguments are invalid")
            {
                eprintln!(
                    "Codex batch agent could not start because a batch argument contains a newline"
                );
            } else {
                eprintln!("Codex batch agent could not start: {error}");
            }
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_native_assignment_never_injects_legacy_active_provider() -> Result<()> {
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let root = tempfile::tempdir()?;
        let store = ProviderConfigStore::new(root.path(), ProviderConfigLocale::En);
        let gateway = store.upsert(&json!({"cli":"codex","name":"fixture","model":"legacy",
            "apiKey":"fixture-key","endpoint":"http://127.0.0.1:19101/v1"}))?;
        let mut state = store.snapshot()?;
        let native = json!({"target":{"source":"codex-native","providerId":"","model":""}});
        let plan = json!({"rows":[native],"defaultIndex":0});
        store.edit_agent_allocation(
            "codex",
            false,
            state["revision"].as_u64().unwrap(),
            Some(&plan),
        )?;
        let file = root.path().join("provider-config.json");
        state = serde_json::from_slice(&fs::read(&file)?)?;
        state["activeProviderIds"]["codex"] = gateway["id"].clone();
        fs::write(&file, serde_json::to_vec(&state)?)?;
        assert_eq!(active_provider(root.path())?["model"], "legacy");
        let env = BTreeMap::from([
            (
                "MATOU_CODEX_COMMAND".into(),
                std::env::current_exe()?.into_os_string(),
            ),
            ("CODEX_HOME".into(), root.path().into()),
        ]);
        for binding in [None, Some(json!({"providerConfigId":"codex-native"}))] {
            let launch = prepare_for_card(
                root.path(),
                root.path(),
                None,
                env.clone(),
                80,
                24,
                binding.as_ref(),
                None,
            )?;
            assert_eq!(launch.provider_config_id, "codex-native");
            assert!(launch.model.is_empty());
            for key in ["OPENAI_BASE_URL", "OPENAI_API_KEY", "MATOU_CODEX_ROUTE_KEY"] {
                assert!(!launch.launch.env.contains_key(OsStr::new(key)));
            }
        }
        Ok(())
    }

    #[test]
    fn codex_status_line_preserves_custom_items_and_honors_project_layers() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let project = temp.path().join("project");
        let cwd = project.join("nested");
        let config_root = temp.path().join("codex-home");
        fs::create_dir_all(&cwd)?;
        fs::create_dir(&config_root)?;
        let environment = BTreeMap::from([("CODEX_HOME".into(), config_root.clone().into())]);
        let arg = || status_line_arg(&cwd, &environment);
        let config = config_root.join("config.toml");

        assert_eq!(arg().as_deref(), Some(r#"tui.status_line=["fast-mode"]"#));
        for (contents, expected) in [
            (
                r#"[tui]
status_line = ["approval-mode", "model-with-reasoning", "current-dir",
               "model-name", "thread-name", "git-branch", "context-usage", "codex-version"]"#,
                Some(r#"tui.status_line=["approval-mode","fast-mode","codex-version"]"#),
            ),
            (
                r#"tui.status_line = ["model-with-reasoning", "approval-mode", "fast-mode", "fast-mode", "model"]"#,
                Some(r#"tui.status_line=["approval-mode","fast-mode"]"#),
            ),
            ("tui.status_line = []", Some("tui.status_line=[]")),
            ("[tui", None),
        ] {
            fs::write(&config, contents)?;
            assert_eq!(arg().as_deref(), expected, "{contents}");
            assert_eq!(fs::read_to_string(&config)?, contents);
        }

        fs::write(&config, "")?;
        fs::write(project.join(".git"), "gitdir: /fixture/gitdir")?;
        fs::create_dir(project.join(".codex"))?;
        let project_config = project.join(".codex/config.toml");
        fs::write(&project_config, "tui.status_line_use_colors = true")?;
        assert_eq!(arg().as_deref(), Some(r#"tui.status_line=["fast-mode"]"#));
        fs::write(&project_config, "tui.status_line = []")?;
        assert_eq!(arg(), None);
        assert_eq!(fs::read_to_string(project_config)?, "tui.status_line = []");
        Ok(())
    }

    #[test]
    fn codex_foreman_argv_keeps_environment_overrides_before_resume_and_fork() -> Result<()> {
        let temp = tempfile::Builder::new().prefix("派活 argv ").tempdir()?;
        let status = temp.path().join("agent-status/session");
        let roles = temp.path().join("dispatch-roles.json");
        fs::create_dir_all(&status)?;
        fs::write(&roles, "{}")?;
        let config = |name: &str, path: &Path| {
            let path = path.to_str().unwrap();
            #[cfg(windows)]
            let path = path.replace('\\', "/");
            format!("shell_environment_policy.set.{name}={}", json!(path))
        };
        let status_arg = config("MATOU_AGENT_STATUS_DIR", &status);
        let roles_arg = config("MATOU_FOREMAN_ROLES_FILE", &roles);
        let base = vec!["--model".to_owned(), "fixture-model".to_owned()];
        for subcommand in [None, Some("resume"), Some("fork")] {
            let tail = subcommand.map(|name| vec![name.to_owned(), "session-id".into()]);
            let mut argv = base.clone();
            finish_argv(&mut argv, Some(&status), &roles, tail.clone());
            let mut expected = base.clone();
            expected.extend([
                "-c".into(),
                status_arg.clone(),
                "-c".into(),
                roles_arg.clone(),
            ]);
            expected.extend(tail.clone().into_iter().flatten());
            assert_eq!(argv, expected);
            println!("{} argv = {argv:?}", subcommand.unwrap_or("fresh"));

            let mut argv = base.clone();
            finish_argv(&mut argv, None, &roles, tail.clone());
            assert_eq!(
                argv,
                base.iter()
                    .cloned()
                    .chain(["-c".into(), roles_arg.clone()])
                    .chain(tail.clone().into_iter().flatten())
                    .collect::<Vec<_>>()
            );

            let mut argv = base.clone();
            finish_argv(
                &mut argv,
                Some(&status),
                &temp.path().join("missing.json"),
                tail.clone(),
            );
            let mut expected = base.clone();
            expected.extend([
                "-c".into(),
                status_arg.clone(),
                "-c".into(),
                config(
                    "MATOU_FOREMAN_ROLES_FILE",
                    &temp.path().join("missing.json"),
                ),
            ]);
            expected.extend(tail.into_iter().flatten());
            assert_eq!(argv, expected);
        }
        Ok(())
    }

    #[test]
    fn command_line_budget_counts_utf16_units_and_cmd_overhead() {
        let executable = Path::new(r"C:\Program Files\nodejs\codex.cmd");
        let argv = vec!["-c".into(), "x".repeat(7_300)];
        let length =
            codex_command_line_over_budget_for_platform(executable, &argv, true, true)
                .expect("batch command line exceeds budget");
        assert!(length > WINDOWS_BATCH_COMMAND_LINE_BUDGET);
        assert_eq!(
            codex_command_line_over_budget_for_platform(executable, &argv, true, false),
            None
        );
        let unicode = vec!["😀".repeat(100)];
        assert_eq!(
            command_line_units(Path::new("codex.exe"), &unicode),
            "codex.exe".encode_utf16().count() + 1 + 200
        );
    }

    #[test]
    fn native_codex_supports_independent_mcp_web_search_without_proxying_main_traffic() -> Result<()> {
        let root = tempfile::tempdir()?;
        let store = matou_native_core::provider_config::ProviderConfigStore::new(
            root.path(),
            matou_native_core::provider_config::ProviderConfigLocale::En,
        );
        let ds = store.upsert(&json!({
            "cli": "claude-code",
            "name": "DeepSeek",
            "endpoint": "https://api.deepseek.com/anthropic",
            "apiKey": "fixture-search-key",
            "model": "deepseek-flash",
            "modelMetadata": [{"id": "deepseek-flash", "contextWindow": 1048576}]
        }))?;
        let rev = store.snapshot()?["revision"].as_u64().unwrap();
        let plan = json!({
            "defaultIndex": 0,
            "rows": [{"target": {"source": "codex-native", "providerId": "", "model": ""}}],
            "webSearch": {"source": "claude-code", "providerId": ds["id"], "model": "deepseek-flash"}
        });
        store.edit_agent_allocation("codex", false, rev, Some(&plan))?;
        let env = BTreeMap::from([
            (
                "MATOU_CODEX_COMMAND".into(),
                std::env::current_exe()?.into_os_string(),
            ),
            ("CODEX_HOME".into(), root.path().into()),
        ]);
        let fresh = prepare_for_card(
            root.path(),
            root.path(),
            None,
            env.clone(),
            80,
            24,
            None,
            None,
        )?;
        assert!(fresh.router.is_none());
        assert!(fresh.search.is_some());
        assert!(fresh.launch.argv.iter().any(|a| a == "web_search=\"disabled\""));
        assert!(fresh.launch.argv.iter().any(|a| a.starts_with("mcp_servers.matou_web_")));
        assert!(!fresh.launch.argv.iter().any(|a| a.starts_with("model_provider=")));
        let binding = fresh.agent_binding.as_ref().unwrap();
        assert_eq!(binding["providerSource"], "codex-native");
        assert_eq!(binding["agentWebSearch"]["model"], "deepseek-flash");

        // Cold resume preserves native official mode (including ultra effort) and MCP search.
        let mut resume_meta = binding.clone();
        resume_meta["model"] = json!("gpt-6.3-astra");
        resume_meta["agentEffort"] = json!("ultra");
        let resumed = prepare_for_card(
            root.path(),
            root.path(),
            None,
            env,
            80,
            24,
            Some(&resume_meta),
            None,
        )?;
        assert!(resumed.router.is_none());
        assert!(resumed.search.is_some());
        assert_eq!(resumed.reasoning_effort.as_deref(), Some("ultra"));
        assert!(resumed.launch.argv.iter().any(|a| a == "web_search=\"disabled\""));
        Ok(())
    }
}
