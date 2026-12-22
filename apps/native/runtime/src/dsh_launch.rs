//! Build an independent DSH launch without starting a process or writing a profile.

use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
#[cfg(unix)]
use matou_native_core::provider_launch::resolve_command_with_login_path;
use serde_json::json;

use crate::dsh_events::{js_whitespace, valid_session_id};

use crate::conversation::dsh::handoff;

const TUI: &str = "dsh-tui";
const CONTROL_REQUIRED: [&str; 3] = [
    "MATOU_CONTROL_ENDPOINT",
    "MATOU_CONTROL_TOKEN",
    "MATOU_CONTROL_CALLER_SESSION",
];
pub const FALLBACK_CONTROL_TOKEN: &str = "DSH_MATOU_CONTROL_TOKEN";
pub const DUMP_CONFIG_ARGS: [&str; 2] = [TUI, "--dump-config"];

pub fn matches_shell_command(command: &str) -> bool {
    let mut words = command.split(js_whitespace).filter(|word| !word.is_empty());
    if words.next() != Some("dsh") {
        return false;
    }
    match words.next() {
        None => true,
        Some(TUI) => words.next().is_none(),
        Some("--profile") => words.next() == Some(TUI) && words.next().is_none(),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DshLaunchMode {
    Fresh,
    Resume { expected_session_id: String },
}

impl DshLaunchMode {
    pub fn expected_session_id(&self) -> Option<&str> {
        match self {
            Self::Fresh => None,
            Self::Resume {
                expected_session_id,
            } => Some(expected_session_id),
        }
    }
}

pub struct DshLaunchPlan {
    pub executable: PathBuf,
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    pub environment: BTreeMap<OsString, OsString>,
    pub mode: DshLaunchMode,
}

pub struct DshLaunchInput<'a> {
    pub cwd: &'a Path,
    /// Path reserved by the current run's hook registration.
    pub patch_path: Option<&'a Path>,
    /// An explicit identity from the selected persisted session or binding.
    pub resume_session_id: Option<&'a str>,
    pub inherited_environment: BTreeMap<OsString, OsString>,
    /// Current-run values, including the hook and control registration if available.
    pub run_environment: BTreeMap<OsString, OsString>,
}

/// The caller owns hook registration, writing the patch and spawning the PTY.
pub fn prepare(input: DshLaunchInput<'_>) -> Result<DshLaunchPlan> {
    let mode = if let Some(id) = input.resume_session_id {
        let id = id.trim_matches(js_whitespace);
        // The frozen history catalog exposes only IDs of up to 160 characters.
        ensure!(
            id.len() <= 160 && valid_session_id(id),
            "Invalid DSH session ID"
        );
        DshLaunchMode::Resume {
            expected_session_id: id.to_owned(),
        }
    } else {
        DshLaunchMode::Fresh
    };

    ensure!(
        !input.cwd.as_os_str().is_empty(),
        "DSH working directory is missing"
    );
    let cwd = std::path::absolute(input.cwd)?;
    ensure!(
        cwd.is_dir(),
        "DSH working directory is unavailable: {}",
        cwd.display()
    );

    let mut environment = input.inherited_environment;
    // The second pass binds the run-local patch after the owner injects keys.
    if input.patch_path.is_none() {
        environment.retain(|key, _| {
            !env_key_eq(key, "MATOU_DSH_ROUTE_KEY") && !env_key_eq(key, "MATOU_DSH_SUMMARY_KEY")
        });
    }
    environment.retain(|key, _| {
        !CONTROL_REQUIRED
            .iter()
            .chain([
                &"MATOU_CONTROL_PROTOCOL",
                &"MATOU_CONTROL_CALLER_RUN",
                &"MATOU_CONTROL_ASSET_ROOT",
                &"MATOU_CONTROL_NODE_EXECUTABLE",
                &"MATOU_CONTROL_RUNTIME",
                &"MATOU_AGENT_STATUS_DIR",
                &"MATOU_FOREMAN_ROLES_FILE",
                &"MATOU_PROVIDER_HOOK_URL",
                &"MATOU_PROVIDER_HOOK_TOKEN",
                &"MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE",
            ])
            .any(|name| env_key_eq(key, name))
    });
    for (key, value) in input.run_environment {
        if cfg!(windows)
            && let Some(name) = key.to_str()
        {
            environment.retain(|old, _| !env_key_eq(old, name));
        }
        environment.insert(key, value);
    }
    // Caller-session markers are dropped for every independent agent. The DSH
    // bridge registers its backup token only inside the foreground shell.
    environment.retain(|key, _| {
        ![
            "MATOU_CODEX_ROUTE_KEY",
            FALLBACK_CONTROL_TOKEN,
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
            "TERM",
            "TERM_PROGRAM",
            "TERM_PROGRAM_VERSION",
            "TERMINAL_EMULATOR",
            "KITTY_WINDOW_ID",
            "TMUX",
            "TMUX_PANE",
            "ZELLIJ",
            "ZELLIJ_SESSION_NAME",
            "WT_SESSION",
            "ZED_TERM",
            "VTE_VERSION",
            "LC_TERMINAL",
            "LC_TERMINAL_VERSION",
            "ConEmuANSI",
            "ConEmuPID",
            "ConEmuTask",
            "MSYSTEM",
            "DSH_TUI_FORCE_EXTENDED_KEYS",
            "DSH_TUI_DISABLE_EXTENDED_KEYS",
            "DSH_TUI_DISABLE_WIN32_INPUT_MODE",
        ]
        .iter()
        .any(|name| env_key_eq(key, name))
    });
    environment.insert("TERM".into(), "xterm-256color".into());
    // DSH uses this identity for synchronized output and scroll regions.
    // Leave the version unset so DSH skips version-gated progress reporting.
    environment.insert("TERM_PROGRAM".into(), "ghostty".into());
    // Matou encodes input using standard VT sequences.
    environment.insert("DSH_TUI_DISABLE_EXTENDED_KEYS".into(), "1".into());
    #[cfg(windows)]
    environment.insert("DSH_TUI_DISABLE_WIN32_INPUT_MODE".into(), "1".into());
    // DSH has no Claude timezone preference. Inherited user TZ is left intact.
    #[cfg(unix)]
    environment.insert("PWD".into(), cwd.clone().into_os_string());

    let executable = discover_executable(&cwd, &mut environment)?;
    let mut argv = vec![TUI.into()];
    if let Some(path) = input.patch_path.filter(|path| !path.as_os_str().is_empty()) {
        argv.extend([OsString::from("--patch"), path.as_os_str().to_owned()]);
    }
    if let Some(id) = mode.expected_session_id() {
        argv.extend([OsString::from("--resume"), id.into()]);
    }
    Ok(DshLaunchPlan {
        executable,
        argv,
        cwd,
        environment,
        mode,
    })
}

fn env_key_eq(key: &OsStr, name: &str) -> bool {
    if cfg!(windows) {
        key.to_str()
            .is_some_and(|key| key.eq_ignore_ascii_case(name))
    } else {
        key == OsStr::new(name)
    }
}

fn env_value<'a>(environment: &'a BTreeMap<OsString, OsString>, name: &str) -> Option<&'a OsStr> {
    if cfg!(windows) {
        environment
            .iter()
            .find_map(|(key, value)| env_key_eq(key, name).then_some(value.as_os_str()))
    } else {
        environment.get(OsStr::new(name)).map(OsString::as_os_str)
    }
}

fn discover_executable(
    cwd: &Path,
    environment: &mut BTreeMap<OsString, OsString>,
) -> Result<PathBuf> {
    let command = matou_native_core::agent_cli::AgentCli::Dsh.command(environment);
    let path = Path::new(&command);
    #[cfg(unix)]
    let executable = resolve_command_with_login_path(path, cwd, environment).ok();
    #[cfg(not(unix))]
    let executable = crate::codex_launch::resolve_executable(path, cwd, environment);
    executable.with_context(|| {
        let command = command.to_string_lossy();
        if env_value(environment, "MATOU_LOCALE") == Some(OsStr::new("en")) {
            format!("DSH CLI ({command}) was not found. Install it and ensure `{command}` is on PATH, then try again.")
        } else {
            format!("未检测到 DSH（命令：{command}）。请先安装并确保 `{command}` 在 PATH 中，再重试。")
        }
    })
}

fn has_managed_control(environment: &BTreeMap<OsString, OsString>, run_id: &str) -> bool {
    !run_id.is_empty()
        && env_value(environment, "MATOU_CONTROL_PROTOCOL") == Some(OsStr::new("1"))
        && env_value(environment, "MATOU_CONTROL_CALLER_RUN") == Some(OsStr::new(run_id))
        && CONTROL_REQUIRED
            .iter()
            .all(|key| env_value(environment, key).is_some_and(|value| !value.is_empty()))
}

/// Static section used by the bridge for the exact foreground agent. It has no
/// interpolated run values. The bridge also waits for shell registration.
pub fn system_instructions(
    environment: &BTreeMap<OsString, OsString>,
    run_id: &str,
) -> Option<&'static str> {
    has_managed_control(environment, run_id).then_some(include_str!(
        "../control-assets/providers/dsh-system-message.md"
    ))
}

/// The native shell registration forwards only this alias after DSH scrubs
/// credentials. Foreground ownership is established by the bridge for each call.
pub fn foreground_shell_token<'a>(
    environment: &'a BTreeMap<OsString, OsString>,
    run_id: &str,
    owns_foreground: bool,
) -> Option<(&'static str, &'a OsStr)> {
    if !owns_foreground || !has_managed_control(environment, run_id) {
        return None;
    }
    env_value(environment, "MATOU_CONTROL_TOKEN").map(|token| (FALLBACK_CONTROL_TOKEN, token))
}

/// Resolve mt's caller token after DSH has optionally scrubbed the primary name.
pub fn control_token(environment: &BTreeMap<OsString, OsString>) -> Option<&OsStr> {
    ["MATOU_CONTROL_TOKEN", FALLBACK_CONTROL_TOKEN]
        .into_iter()
        .find_map(|key| env_value(environment, key).filter(|value| !value.is_empty()))
}

/// Render the per-run observation overlay from the CLI's literal config dump.
/// The bridge installs the scoped instruction section and shell registration.
pub fn observation_patch(
    dump: &str,
    bridge_path: &str,
    hook_url: &str,
    run_id: &str,
) -> Result<String> {
    observation_profile(dump, bridge_path, hook_url, run_id, None)
}

pub(crate) fn observation_profile(
    dump: &str,
    bridge_path: &str,
    hook_url: &str,
    run_id: &str,
    managed: Option<&handoff::Settings>,
) -> Result<String> {
    let mut lines = dump
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    ensure!(
        lines.any(|line| line == "- id: dsh-tui"),
        "DSH profile has no top-level dsh-tui entry"
    );
    let row: Vec<_> = lines.take_while(|line| !line.starts_with("- ")).collect();
    let config_at = row
        .iter()
        .position(|line| *line == "  config:")
        .context("DSH TUI config must be a literal mapping for a temporary overlay")?;
    let mut inject = Vec::new();
    if let Some(index) = row.iter().position(|line| line.starts_with("  inject:")) {
        ensure!(
            row[index] == "  inject:",
            "DSH TUI inject must be a literal service list"
        );
        for service in row[index + 1..]
            .iter()
            .map_while(|line| line.strip_prefix("    - "))
        {
            let service = service.trim_end_matches(js_whitespace);
            ensure!(
                service
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphabetic)
                    && service.bytes().all(config_key_byte),
                "DSH TUI inject must be a literal service list"
            );
            inject.push(service);
        }
    }

    let mut patch = vec![
        "- insert:".into(),
        "    - id: matou-dsh-observer".into(),
        format!("      name: {}", json!(bridge_path)),
        "      config:".into(),
        format!("        hookUrl: {}", json!(hook_url)),
        format!("        runId: {}", json!(run_id)),
        "- id: dsh-tui".into(),
        "  inject:".into(),
    ];
    let mut seen = HashSet::new();
    patch.extend(
        inject
            .into_iter()
            .chain(["matouDshBridge"])
            .chain(managed.map(|_| "matouWriter"))
            .filter(|name| seen.insert(*name))
            .map(|name| format!("    - {name}")),
    );
    patch.push("  config:".into());
    let mut dropping = false;
    for line in &row[config_at + 1..] {
        if let Some(rest) = line.strip_prefix("  ")
            && rest.chars().next().is_some_and(|c| !js_whitespace(c))
        {
            break;
        }
        if let Some((key, _)) = line
            .strip_prefix("    ")
            .and_then(|line| line.split_once(':'))
            && !key.is_empty()
            && key.bytes().all(config_key_byte)
        {
            dropping = matches!(
                key,
                "backend" | "taskNotifications" | "upstreamRetry" | "contextBar"
            ) || (managed.is_some() && matches!(
                key, "workspace" | "sessionId" | "provider" | "model" | "effort" | "preset"
            ));
        }
        if !dropping {
            patch.push((*line).into());
        }
    }
    if let Some(settings) = managed {
        patch.extend([
            format!("    sessionId: {}", json!(&settings.session_id)),
            format!("    provider: {}", json!(&settings.provider)),
            format!("    model: {}", json!(&settings.model)),
        ]);
        if let Some(effort) = &settings.effort {
            patch.push(format!("    effort: {}", json!(effort)));
        }
    }
    patch.extend([
        "    backend: dsh".into(),
        "    taskNotifications: \"off\"".into(),
        "    upstreamRetry: false".into(),
        "    contextBar: false".into(),
        String::new(),
    ]);
    patch.push(terminal_compatibility(dump));
    if let Some(settings) = managed
        && settings.provider == "deepseek-official"
    {
        patch.push(managed_defaults(dump, settings)?);
    }
    Ok(patch.join("\n"))
}

mod optional_packages;
pub(crate) use optional_packages::terminal_compatibility;

// The TUI has a separate provider default, even when the selected model and
// the effort shown in its status bar are correct. A resumed history can omit
// the effort. Keep the existing endpoint expression and override only effort.
pub(crate) fn managed_defaults(dump: &str, settings: &handoff::Settings) -> Result<String> {
    let mut out = String::from("- id: llm-deepseek\n  config:\n");
    let mut lines = dump.lines().skip_while(|s| *s != "- id: llm-deepseek");
    ensure!(lines.next().is_some()
        && lines.next() == Some("  name: '@deepseek-ai/dsh-llm-deepseek-api-key'")
        && lines.next() == Some("  config:"), "Unverified DSH model profile");
    let mut keys = HashSet::new();
    for line in lines.take_while(|s| s.starts_with("  ")) {
        let (key, value) = line.strip_prefix("    ").and_then(|s| s.split_once(": "))
            .context("DSH provider settings must be a literal mapping")?;
        ensure!(keys.insert(key), "Duplicate DSH provider setting");
        match (key, value) {
            ("reasoningEffort", _) => continue,
            ("apiKeyEnv", "DEEPSEEK_API_KEY") | ("thinking", "enabled")
            | ("baseURL", "!!js process.env.DEEPSEEK_BASE_URL" | "https://api.deepseek.com/anthropic") => {}
            _ => anyhow::bail!("Cannot preserve custom DSH provider settings"),
        }
        out.push_str(line);
        out.push('\n');
    }
    ensure!(keys.contains("apiKeyEnv"), "No verified DSH environment route");
    if let Some(effort) = &settings.effort {
        out.push_str(&format!("    reasoningEffort: {}\n", json!(effort)));
    }
    Ok(out)
}

fn config_key_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

// Appended only to the per-run observer patch. DSH resolves the key from
// this process at request time, never from a saved account or YAML literal.
pub(crate) fn model_patch(
    dump: &str,
    route: &matou_native_core::provider_config::AgentRoute,
) -> Result<String> {
    // Profile probes must never put a logical account pin in a child patch.
    let base = if needs_adapter(route) { "http://127.0.0.1:1/v1" } else { &route.endpoint };
    model_patch_at(dump, route, base)
}

pub(crate) fn needs_adapter(route: &matou_native_core::provider_config::AgentRoute) -> bool {
    route.is_managed_subscription()
        || route.needs_adapter()
        || crate::http_proxy::is_opencode_endpoint(&route.endpoint)
        || route.thinking_switch
        || route
            .effort
            .as_deref()
            .is_some_and(|v| !matches!(v, "low" | "medium" | "high"))
}

pub(crate) fn model_patch_at(
    dump: &str,
    route: &matou_native_core::provider_config::AgentRoute,
    base: &str,
) -> Result<String> {
    let summary = route.compaction.as_deref().filter(|r| needs_adapter(r))
        .map(|_| "http://127.0.0.1:1/v1");
    model_patch_with_choices(dump, route, base, &[], summary)
}

// DSH reads the last selection from history before it applies the run's
// selection. Both must exist in that process's provider catalog.
pub(crate) fn model_patch_with_choices(
    dump: &str,
    route: &matou_native_core::provider_config::AgentRoute,
    base: &str,
    choices: &[serde_json::Value],
    summary_base: Option<&str>,
) -> Result<String> {
    for id in ["llm-pi-ai", "agent-default-model"] {
        // Cordis replaces the entire config mapping. Refuse custom entries
        // rather than dropping options or copying private provider settings.
        let mut lines = dump.lines();
        let header = format!("- id: {id}");
        ensure!(
            dump.lines().filter(|line| *line == header).count() == 1 && lines.any(|s| s == header),
            "DSH profile requires exactly one {id}"
        );
        let mut config = false;
        for line in lines.take_while(|line| !line.starts_with("- ")) {
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            ensure!(
                !line.starts_with("  disabled:") || line == "  disabled: false",
                "DSH model plugin {id} is disabled or conditional"
            );
            if line.starts_with("  config:") {
                ensure!(
                    line == "  config:" || line == "  config: {}",
                    "Unsupported DSH model config"
                );
                config = true;
            } else if !line.starts_with("    ") {
                config = false;
            } else if config {
                let key = line
                    .strip_prefix("    ")
                    .and_then(|s| s.split_once(':'))
                    .map(|p| p.0);
                ensure!(
                    id == "agent-default-model"
                        && matches!(key, Some("provider" | "model" | "reasoningEffort")),
                    "DSH custom model configuration cannot safely be overlaid"
                );
            }
        }
    }
    let provider = format!("matou-{}", &route.endpoint_hash()[..16]);
    let mut model = json!({"id":route.target.model,"name":route.target.model,
        "contextWindow":route.context_window.unwrap_or(route.capacity)});
    let mut selection = json!({"provider":provider,"model":route.target.model});
    if let Some(effort) = &route.effort
        && !needs_adapter(route)
    {
        model["reasoningEfforts"] = json!({effort:effort});
        selection["reasoningEffort"] = json!(effort);
    }
    let models = if choices.is_empty() { vec![model] } else { choices.to_vec() };
    let mut providers = json!({(provider.clone()):{"api":"openai-completions","apiKeyEnv":"MATOU_DSH_ROUTE_KEY",
        "baseURL":base,"models":models}});
    if !choices.is_empty() && let Some(level)=route.effort.as_deref()
        && choices.iter().all(|m|m["reasoningEfforts"][level].is_string()) && route.compaction.is_none() {
        providers[&provider]["reasoning"] = json!(level);
    }
    let mut summary_patch = String::new();
    if let Some(summary) = &route.compaction {
        let model = json!({"id":summary.target.model,"name":summary.target.model,"contextWindow":summary.capacity});
        let same = !needs_adapter(route) && summary_base.is_none()
            && summary.target.source == route.target.source
            && summary.target.provider_id == route.target.provider_id;
        let summary_provider = if same {
            if summary.target.model != route.target.model && !choices.iter().any(|m|m["id"]==summary.target.model) {
                providers[&provider]["models"]
                    .as_array_mut()
                    .unwrap()
                    .push(model);
            }
            provider.clone()
        } else {
            let key = format!("matou-summary-{}", &summary.endpoint_hash()[..16]);
            providers[&key] = json!({"api":"openai-completions","apiKeyEnv":"MATOU_DSH_SUMMARY_KEY",
                "baseURL":summary_base.unwrap_or(&summary.endpoint),"models":[model]});
            key
        };
        let window = route.context_window.unwrap_or(route.capacity);
        if dump.contains("@deepseek-ai/dsh-agent-preset'") {
            ensure!(
                cfg!(any(target_os = "macos", target_os = "windows")),
                "DSH standard compaction requires a verified platform"
            );
            summary_patch = matou_native_core::provider_config::standard_summary(
                dump,
                &provider,
                &route.target.model,
                window,
                &summary_provider,
                &summary.target.model,
                if route.target == summary.target {
                    window
                } else {
                    summary.capacity
                },
            )?;
        } else {
            let config = matou_native_core::provider_config::dsh_summary_config(
                dump,
                &provider,
                &route.target.model,
                window,
                &summary_provider,
                &summary.target.model,
                if route.target == summary.target {
                    window
                } else {
                    summary.capacity
                },
            )?;
            summary_patch = format!("- id: compaction-basic\n  config: {config}\n");
        }
    }
    Ok(format!(
        "- id: llm-pi-ai\n  config:\n    providers: {providers}\n- id: agent-default-model\n  config: {selection}\n{summary_patch}"
    ))
}

// DSH records provider and model together. The provider is the same private
// endpoint-derived adapter identifier used by model_patch, never a URL or key.
pub(crate) fn require_standard(patch: &str, metadata: &serde_json::Value) -> Result<String> {
    let target = &metadata["agentCompaction"];
    let same = metadata["dshEffortAdapter"]!=true && target["source"] == metadata["providerSource"]
        && target["providerId"] == metadata["providerConfigId"];
    let main = switch_selection(metadata).context("Missing DSH main selection")?;
    let hash = metadata["agentCompactionHash"]
        .as_str()
        .and_then(|v| v.get(..16))
        .context("Missing DSH summary binding")?;
    let provider = if same {
        format!("matou-{hash}")
    } else {
        format!("matou-summary-{hash}")
    };
    let expected = json!({"provider":provider,"model":target["model"],"mainProvider":main["provider"],"mainModel":main["model"]});
    let (observer, tui) = patch
        .split_once("- id: dsh-tui\n")
        .context("Missing DSH TUI")?;
    Ok(format!(
        "{observer}        standardSummary: {expected}\n- id: dsh-tui\n{tui}"
    ))
}

fn switch_selection(metadata: &serde_json::Value) -> Option<serde_json::Value> {
    let hash = metadata["agentEndpointHash"].as_str()?.get(..16)?;
    let mut choice =
        json!({"provider":format!("matou-{hash}"),"model":metadata["model"].as_str()?});
    if let Some(level) = metadata["agentEffort"].as_str() && metadata["dshEffortAdapter"]!=true {
        choice["reasoningEffort"] = json!(level);
    }
    Some(choice)
}

pub(crate) fn matches_selection(metadata: &serde_json::Value, hud: &serde_json::Value) -> bool {
    switch_selection(metadata).is_some_and(|choice| {
        choice["provider"] == hud["provider"]
            && choice["model"] == hud["model"]
            && choice["reasoningEffort"] == hud["effort"]
    })
}

pub(crate) fn initial_selection_patch(patch: &str, metadata: &serde_json::Value) -> Result<String> {
    let choice = switch_selection(metadata).context("Incomplete DSH selection")?;
    let (observer, tui) = patch.split_once("- id: dsh-tui\n").context("Missing TUI patch")?;
    Ok(format!("{observer}        initialChoice: {choice}\n- id: dsh-tui\n{tui}"))
}

pub(crate) fn switch_patch(patch: &str, id: &str, metadata: &serde_json::Value) -> Result<String> {
    let choice = switch_selection(metadata).context("Incomplete DSH selection")?;
    let (observer, tui) = patch
        .split_once("- id: dsh-tui\n")
        .context("Missing TUI patch")?;
    // Keep Cordis consistent too. This alone does NOT turn off auto recap:
    // 0.19 reads that preference from its own TUI settings document.
    let tui = tui
        .lines()
        .filter(|line| !line.starts_with("    recapOnOpen:"))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(format!(
        "{observer}        switchId: {}\n        switchChoice: {choice}\n- id: dsh-tui\n{tui}\n    recapOnOpen: false\n",
        json!(id)
    ))
}

// dsh-tui 0.19 can send a recap on --resume before the first keystroke.
// Its settings service falls back to defaults for an invalid user layer.
// Accept only the sparse layer verified in the isolated CLI contract until
// the TUI exposes a resolved readback. Never edit or replicate this document.
pub(crate) fn silent_resume(environment: &BTreeMap<OsString, OsString>) -> bool {
    #[derive(serde::Deserialize)]
    struct Settings {
        version: u32,
        values: Values,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Values {
        recap_on_open: bool,
    }
    let Some(home) = environment
        .get(OsStr::new("HOME"))
        .or_else(|| environment.get(OsStr::new("USERPROFILE")))
        .map(Path::new)
    else {
        return false;
    };
    if !home.is_absolute() {
        return false;
    }
    let file = home.join(".dsh-tui/settings.json");
    if !file
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 65536)
    {
        return false;
    }
    std::fs::read(file)
        .ok()
        .and_then(|data| serde_json::from_slice::<Settings>(&data).ok())
        .is_some_and(|s| s.version == 1 && !s.values.recap_on_open)
}

const PROFILE_FILE: &str = "dsh-profile.json";

fn valid_profile(name: &str) -> bool {
    name.len() <= 100
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !name.ends_with('.')
}

/// An existing conversation without a recorded profile predates selection:
/// it was always launched with dsh-tui, not today's new-session preference.
pub(crate) fn profile_for_run(root: &Path, binding: Option<&serde_json::Value>) -> Result<String> {
    let name = if let Some(metadata) = binding {
        match metadata.get("dshProfile") {
            Some(v) => v
                .as_str()
                .context("Invalid DSH profile binding")?
                .to_owned(),
            None => TUI.to_owned(),
        }
    } else {
        match std::fs::read(root.join(PROFILE_FILE)) {
            Ok(bytes) => {
                serde_json::from_slice::<String>(&bytes).context("Invalid DSH profile selection")?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => TUI.to_owned(),
            Err(e) => return Err(e.into()),
        }
    };
    ensure!(valid_profile(&name), "Invalid DSH profile name");
    Ok(name)
}

fn save_profile(root: &Path, name: &str) -> Result<()> {
    use std::io::Write;
    ensure!(valid_profile(name), "Invalid DSH profile name");
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    file.write_all(&serde_json::to_vec(name)?)?;
    file.as_file().sync_all()?;
    file.persist(root.join(PROFILE_FILE))?;
    Ok(())
}

// Keep a fingerprint only, never the configuration dump. Comments include
// transient patch paths and do not describe the effective provider.
pub(crate) fn profile_hash(dump: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    let mut routing = false;
    for line in dump.lines() {
        if line.starts_with("- ") {
            routing = matches!(
                line,
                "- id: llm-pi-ai"
                    | "- id: agent-default-model"
                    | "- id: credentials"
                    | "- id: dsh-tui"
            );
        }
        if routing && !line.trim().is_empty() && !line.trim_start().starts_with('#') {
            hash.update(line.as_bytes());
            hash.update(b"\n");
        }
    }
    format!("{:x}", hash.finalize())
}

pub(crate) fn check_profile(dump: &str, binding: Option<&serde_json::Value>) -> Result<()> {
    let mut rows = dump.lines().filter(|line| *line == "- id: dsh-tui");
    ensure!(
        rows.next().is_some() && rows.next().is_none(),
        "DSH profile requires exactly one TUI"
    );
    ensure!(
        !dump
            .lines()
            .skip_while(|l| *l != "- id: dsh-tui")
            .skip(1)
            .take_while(|l| !l.starts_with("- "))
            .any(|l| l.starts_with("  disabled:") && l != "  disabled: false"),
        "DSH TUI is disabled"
    );
    if let Some(expected) = binding.and_then(|m| m.get("dshProfileHash")) {
        ensure!(
            *expected == profile_hash(dump),
            "DSH 配置已变化，请恢复原配置或新建会话。DSH profile changed; restore it or start a new session."
        );
    }
    Ok(())
}

impl DshLaunchPlan {
    pub(crate) fn select_profile(mut self, name: &str) -> Result<Self> {
        ensure!(valid_profile(name), "Invalid DSH profile name");
        self.argv[0] = name.into();
        Ok(self)
    }
}

fn tui_bundle(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    if !meta.is_file() || meta.len() > 256 * 1024 {
        return false;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return false;
    };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    doc["dsh"]["profile"]["bundles"]
        .as_array()
        .is_some_and(|items| items.iter().any(|v| v == "@deepseek-harness-tui/dsh-tui"))
}

/// Inspect package manifests only, not patches or credential stores. DSH itself
/// validates the effective TUI configuration when the user selects a name.
pub fn profiles(root: &Path, env: &BTreeMap<OsString, OsString>) -> Result<(String, Vec<String>)> {
    let home = env_value(env, "DSH_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env_value(env, if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|v| Path::new(v).join(".dsh"))
        })
        .context("Missing DSH home")?;
    ensure!(home.is_absolute(), "Invalid DSH home");
    let mut names = Vec::new();
    for entry in std::fs::read_dir(home.join("profiles"))?.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if valid_profile(&name)
            && entry.file_type().is_ok_and(|t| t.is_dir())
            && tui_bundle(&entry.path().join("package.json"))
        {
            names.push(name);
        }
    }
    names.sort();
    Ok((profile_for_run(root, None)?, names))
}

/// Run on the settings worker; no profile edits, prompts or session starts.
pub fn choose_profile(
    root: &Path,
    name: &str,
    environment: BTreeMap<OsString, OsString>,
) -> Result<()> {
    ensure!(
        profiles(root, &environment)?.1.iter().any(|n| n == name),
        "Unknown DSH profile"
    );
    let plan = prepare(DshLaunchInput {
        cwd: root,
        patch_path: None,
        resume_session_id: None,
        inherited_environment: environment,
        run_environment: Default::default(),
    })?
    .select_profile(name)?;
    let dump = crate::host::dump_dsh_config(&plan, root)?;
    check_profile(&dump, None)?;
    observation_patch(&dump, "observer", "local", "check")?;
    save_profile(root, name)
}

#[cfg(test)]
mod opencode_transport_tests {
    use super::*;
    use matou_native_core::provider_config::{AgentRoute, AgentTarget};

    fn route(endpoint: &str) -> AgentRoute {
        AgentRoute {
            via_chat: false,
            upstream_protocol: None,
            thinking_switch: false,
            target: AgentTarget {
                source: "codex".into(),
                provider_id: "fixture".into(),
                model: "chat-model".into(),
            },
            endpoint: endpoint.into(),
            api_key: "synthetic-provider-key".into(),
            capacity: 128000,
            compaction: None,
            effort: None,
            context_window: None,
        }
    }

    #[test]
    fn opencode_chat_requires_adapter_only_for_the_provider_hostname() {
        for endpoint in [
            "https://opencode.ai/inference/go/v1",
            "https://gateway.opencode.ai/custom/v1",
            "https://OPENCODE.AI/inference/go/v1",
        ] {
            assert!(needs_adapter(&route(endpoint)), "{endpoint}");
        }
        for endpoint in [
            "https://notopencode.ai/v1",
            "https://opencode.ai.example.com/v1",
            "https://example.com/opencode.ai/v1",
            "https://example.com/v1?host=opencode.ai",
            "https://127.0.0.1/v1",
            "invalid-opencode.ai",
        ] {
            assert!(!needs_adapter(&route(endpoint)), "{endpoint}");
        }
    }

    #[test]
    fn opencode_patch_uses_loopback_chat_and_runtime_key_reference() -> Result<()> {
        let route = route("https://opencode.ai/inference/go/v1");
        let dump = "- id: llm-pi-ai\n- id: agent-default-model\n";
        let mut environment = BTreeMap::new();
        let bridges = crate::dsh_bridges::Bridges::prepare(Some(&route), &environment, None)?;
        let patch = bridges.apply(
            &route,
            dump,
            &mut environment,
            &mut route.binding(),
            &mut Vec::new(),
            &[],
        )?;
        let providers: serde_json::Value = serde_json::from_str(
            patch
                .lines()
                .find_map(|line| line.strip_prefix("    providers: "))
                .context("Missing run provider")?,
        )?;
        let provider = providers.as_object().unwrap().values().next().unwrap();
        assert_eq!(provider["api"], "openai-completions");
        let bridge = bridges
            .hot()
            .expect("OpenCode requires a passthrough adapter");
        assert_eq!(provider["baseURL"], format!("{}/v1", bridge.base_url));
        assert_eq!(provider["apiKeyEnv"], "MATOU_DSH_ROUTE_KEY");
        assert_eq!(
            environment[OsStr::new("MATOU_DSH_ROUTE_KEY")],
            OsStr::new(&bridge.token)
        );
        assert!(!environment.values().any(|v| v == "synthetic-provider-key"));
        assert!(!patch.contains(&bridge.token));
        assert!(!patch.contains("synthetic-provider-key"));
        assert!(!patch.contains("https://opencode.ai"));
        assert!(model_patch(dump, &route)?.contains("http://127.0.0.1:1/v1"));
        Ok(())
    }
}

#[cfg(test)]
mod native_profiles {
    use super::*;
    #[test]
    fn silent_resume_checks_recap_not_other_tui_preferences() -> Result<()> {
        let root = tempfile::tempdir()?;
        let home = root.path();
        let env = BTreeMap::from([("HOME".into(),home.as_os_str().to_owned())]);
        let folder = home.join(".dsh-tui");
        std::fs::create_dir(&folder)?;
        for (values,expected) in [(json!({"scrollGutter":false,"recapOnOpen":false}),true),
            (json!({"scrollGutter":true}),false), (json!({"recapOnOpen":true}),false),
            (json!({"recapOnOpen":"false"}),false)] {
            std::fs::write(folder.join("settings.json"),json!({"version":1,"values":values}).to_string())?;
            assert_eq!(silent_resume(&env),expected);
        }
        Ok(())
    }

    #[test]
    fn cold_restore_uses_bound_profile_even_after_default_changes() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(profile_for_run(root.path(), None).unwrap(), TUI);
        save_profile(root.path(), "studio").unwrap();
        assert_eq!(profile_for_run(root.path(), None).unwrap(), "studio");
        let binding = json!({"dshProfile":"studio"});
        save_profile(root.path(), "other").unwrap();
        assert_eq!(
            profile_for_run(root.path(), Some(&binding)).unwrap(),
            "studio"
        );
        assert_eq!(profile_for_run(root.path(), Some(&json!({}))).unwrap(), TUI);
        for bad in ["--help", "../x", ".", "a/b", "", "a b", "a\\b"] {
            assert!(save_profile(root.path(), bad).is_err());
            assert!(profile_for_run(root.path(), Some(&json!({"dshProfile":bad}))).is_err());
        }
        assert_eq!(profile_for_run(root.path(), None).unwrap(), "other");
    }
    #[cfg(unix)]
    #[test]
    fn only_verified_profiles_change_the_next_launch() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for profile in ["studio", "headless", "--version", "other"] {
            let dir = root.join("profiles").join(profile);
            std::fs::create_dir_all(&dir).unwrap();
            let manifest = if profile == "other" {
                json!({})
            } else {
                json!({"dsh":{"profile":{"bundles":["@deepseek-harness-tui/dsh-tui"]}}})
            };
            std::fs::write(dir.join("package.json"), manifest.to_string()).unwrap();
        }
        let cli = root.join("stub");
        std::fs::write(
            &cli,
            r#"#!/bin/sh
[ "$#" = 2 ] && [ "$2" = --dump-config ] || exit 17
case "$1" in
  studio) printf '%s\n' '- id: dsh-tui' '  config:' '    backend: dsh';;
  headless) printf '%s\n' '- id: headless-runner';;
  *) exit 9;;
esac
"#,
        )
        .unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let environment = BTreeMap::from([
            ("HOME".into(), root.as_os_str().to_owned()),
            ("DSH_HOME".into(), root.as_os_str().to_owned()),
            ("MATOU_DSH_COMMAND".into(), cli.into_os_string()),
        ]);
        assert_eq!(
            profiles(root, &environment).unwrap().1,
            ["headless", "studio"]
        );
        choose_profile(root, "studio", environment.clone()).unwrap();
        assert!(choose_profile(root, "headless", environment.clone()).is_err());
        assert!(choose_profile(root, "missing", environment.clone()).is_err());
        let name = profile_for_run(root, None).unwrap();
        assert_eq!(name, "studio");
        let patch = root.join("run.yml");
        let plan = prepare(DshLaunchInput {
            cwd: root,
            patch_path: Some(&patch),
            resume_session_id: Some("example"),
            inherited_environment: environment,
            run_environment: Default::default(),
        })
        .unwrap()
        .select_profile(&name)
        .unwrap();
        assert_eq!(
            plan.argv,
            [
                OsStr::new("studio"),
                OsStr::new("--patch"),
                patch.as_os_str(),
                OsStr::new("--resume"),
                OsStr::new("example")
            ]
        );
    }

    #[test]
    fn changed_profile_identity_blocks_resume() {
        let dump = "- id: dsh-tui\n  config:\n    backend: dsh\n- id: agent-default-model\n  config:\n    provider: local-a\n";
        let binding = json!({"dshProfileHash":profile_hash(dump)});
        assert!(check_profile(dump, Some(&binding)).is_ok());
        assert!(check_profile(&dump.replace("local-a", "local-b"), Some(&binding)).is_err());
        assert!(check_profile(&dump.replace("dsh-tui", "headless"), None).is_err());
        assert!(
            check_profile(
                &dump.replace("  config:", "  disabled: true\n  config:"),
                None
            )
            .is_err()
        );
    }
}
