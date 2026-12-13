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
            );
        }
        if !dropping {
            patch.push((*line).into());
        }
    }
    patch.extend([
        "    backend: dsh".into(),
        "    taskNotifications: \"off\"".into(),
        "    upstreamRetry: false".into(),
        "    contextBar: false".into(),
        String::new(),
    ]);
    Ok(patch.join("\n"))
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
    if let Some(effort) = &route.effort {
        model["reasoningEfforts"] = json!({effort:effort});
        selection["reasoningEffort"] = json!(effort);
    }
    let mut providers = json!({(provider.clone()):{"api":"openai-completions","apiKeyEnv":"MATOU_DSH_ROUTE_KEY",
        "baseURL":route.endpoint,"models":[model]}});
    let mut summary_patch = String::new();
    if let Some(summary) = &route.compaction {
        let model = json!({"id":summary.target.model,"name":summary.target.model,"contextWindow":summary.capacity});
        let same = summary.target.source == route.target.source
            && summary.target.provider_id == route.target.provider_id;
        let summary_provider = if same {
            if summary.target.model != route.target.model {
                providers[&provider]["models"]
                    .as_array_mut()
                    .unwrap()
                    .push(model);
            }
            provider.clone()
        } else {
            let key = format!("matou-summary-{}", &summary.endpoint_hash()[..16]);
            providers[&key] = json!({"api":"openai-completions","apiKeyEnv":"MATOU_DSH_SUMMARY_KEY",
                "baseURL":summary.endpoint,"models":[model]});
            key
        };
        let window = route.context_window.unwrap_or(route.capacity);
        if dump.contains("@deepseek-ai/dsh-agent-preset'") {
            ensure!(
                cfg!(target_os = "macos"),
                "DSH standard compaction requires macOS"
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
    let same = target["source"] == metadata["providerSource"]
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
    if let Some(level) = metadata["agentEffort"].as_str() {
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
    #[serde(deny_unknown_fields, rename_all = "camelCase")]
    struct Values {
        recap_on_open: bool,
    }
    let Some(home) = environment.get(OsStr::new("HOME")).map(Path::new) else {
        return false;
    };
    if !cfg!(target_os = "macos") || !home.is_absolute() {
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
