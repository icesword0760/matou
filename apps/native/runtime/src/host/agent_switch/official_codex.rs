//! Native official Codex (`codex-native` / `openai-official`) model and effort
//! switching backed strictly by Codex's local `~/.codex/models_cache.json` and
//! `~/.codex/config.toml` plus CLI flags (`--model`, `-c model_reasoning_effort`).
//!
//! Security red line:
//! - Official Codex NEVER routes through any local proxy or rewrites OpenAI
//!   credentials/headers, and NEVER mutates `~/.codex/config.toml`.
//! - Every official model or effort change restarts the card's `codex` process
//!   cleanly with per-run CLI overrides only.

use super::*;
use matou_native_core::provider_config::default_concrete_effort;
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::UNIX_EPOCH,
};

/// Sentinel hash distinguishing native official Codex launches from third-party endpoints.
pub(crate) const OFFICIAL_HASH: &str = "codex-native-official";

const SUPPORTED_EFFORTS: &[&str] = &[
    "none",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "persistent",
];

pub(crate) fn is_supported_effort(level: &str) -> bool {
    SUPPORTED_EFFORTS.contains(&level)
}

pub(crate) fn is_native_meta(metadata: &Value) -> bool {
    let source = metadata["providerSource"].as_str();
    let id = metadata["providerConfigId"].as_str();
    source == Some(crate::codex_launch::NATIVE)
        || (source.is_none()
            && metadata["agentEndpointHash"].is_null()
            && matches!(
                id,
                Some(crate::codex_launch::NATIVE | "openai-official" | "") | None
            ))
}

pub(crate) fn official_target(slug: &str) -> AgentTarget {
    AgentTarget {
        source: crate::codex_launch::NATIVE.into(),
        provider_id: String::new(),
        model: slug.to_owned(),
    }
}

pub(crate) fn official_settings(
    slug: &str,
    effort: Option<&str>,
    context_window: Option<u64>,
    fresh_permission: Option<&str>,
) -> Value {
    let mut settings = json!({
        "provider": "codex",
        "providerSource": crate::codex_launch::NATIVE,
        "providerConfigId": "",
        "model": slug,
        "agentEndpointHash": OFFICIAL_HASH,
        "agentViaChat": Value::Null,
        "agentEffort": effort,
        "reasoningEffort": effort,
        "agentContextWindow": context_window,
    });
    if let Some(mode) = fresh_permission {
        settings["permissionMode"] = json!(mode);
        settings["freshPermission"] = json!(mode);
    }
    settings
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfficialCodexModel {
    pub slug: String,
    pub display_name: String,
    pub context_window: u64,
    pub default_effort: Option<String>,
    pub supported_efforts: Vec<String>,
    pub priority: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OfficialCodexCatalog {
    pub models: Vec<OfficialCodexModel>,
    pub config_model: Option<String>,
    pub config_effort: Option<String>,
    pub config_context_window: Option<u64>,
}

impl OfficialCodexCatalog {
    pub(crate) fn find(&self, slug: &str) -> Option<&OfficialCodexModel> {
        self.models.iter().find(|m| m.slug == slug)
    }

    pub(crate) fn effective_window(&self, model: &OfficialCodexModel) -> u64 {
        self.config_context_window.unwrap_or(model.context_window)
    }

    pub(crate) fn default_effort_for(&self, model: &OfficialCodexModel) -> Option<String> {
        if let Some(level) = model
            .default_effort
            .as_deref()
            .filter(|v| model.supported_efforts.iter().any(|item| item == v))
        {
            return Some(level.to_owned());
        }
        default_concrete_effort(&model.supported_efforts).map(str::to_owned)
    }
}

pub(crate) fn codex_home(env: &BTreeMap<OsString, OsString>, shell_home: &Path) -> PathBuf {
    env.get(OsStr::new("CODEX_HOME"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| shell_home.join(".codex"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct FileStamp {
    exists: bool,
    len: u64,
    modified_nanos: u128,
}

impl FileStamp {
    fn of(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(meta) => Self {
                exists: true,
                len: meta.len(),
                modified_nanos: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos()),
            },
            Err(_) => Self::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CodexCacheKey {
    home: PathBuf,
    models_stamp: FileStamp,
    config_stamp: FileStamp,
}

fn codex_catalog_cache() -> &'static Mutex<HashMap<CodexCacheKey, Option<Arc<OfficialCodexCatalog>>>> {
    static CACHE: OnceLock<Mutex<HashMap<CodexCacheKey, Option<Arc<OfficialCodexCatalog>>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn load_catalog(
    env: &BTreeMap<OsString, OsString>,
    shell_home: &Path,
) -> Option<Arc<OfficialCodexCatalog>> {
    let home = codex_home(env, shell_home);
    let models_path = home.join("models_cache.json");
    let config_path = home.join("config.toml");
    let key = CodexCacheKey {
        models_stamp: FileStamp::of(&models_path),
        config_stamp: FileStamp::of(&config_path),
        home,
    };
    if !key.models_stamp.exists {
        return None;
    }
    let cache = codex_catalog_cache();
    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return hit.clone();
    }
    let parsed = (|| -> Option<Arc<OfficialCodexCatalog>> {
        let cache_text = fs::read_to_string(&models_path).ok()?;
        let models = parse_models_cache(&cache_text);
        if models.is_empty() {
            return None;
        }
        let config_text = fs::read_to_string(&config_path).unwrap_or_default();
        let (config_model, config_effort, config_context_window) = parse_config_toml(&config_text);
        Some(Arc::new(OfficialCodexCatalog {
            models,
            config_model,
            config_effort,
            config_context_window,
        }))
    })();
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    // Evict stale stamps for the same codex home so the cache stays bounded.
    guard.retain(|k, _| k.home != key.home);
    guard.insert(key, parsed.clone());
    parsed
}

fn parse_models_cache(text: &str) -> Vec<OfficialCodexModel> {
    let Ok(doc) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(rows) = doc["models"].as_array() else {
        return Vec::new();
    };
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        if matches!(row["visibility"].as_str(), Some("hide" | "hidden")) {
            continue;
        }
        let Some(slug) = row["slug"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && crate::codex_launch::title_model(s))
        else {
            continue;
        };
        if !seen.insert(slug.to_owned()) {
            continue;
        }
        let display_name = row["display_name"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
            .unwrap_or(slug)
            .to_owned();
        let context_window = row["context_window"]
            .as_u64()
            .filter(|n| *n > 0)
            .unwrap_or(272_000);
        let mut supported_efforts = Vec::new();
        for item in row["supported_reasoning_levels"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if let Some(level) = item["effort"]
                .as_str()
                .or_else(|| item.as_str())
                .filter(|v| is_supported_effort(v))
                && !supported_efforts.iter().any(|existing| existing == level)
            {
                supported_efforts.push(level.to_owned());
            }
        }
        let default_effort = row["default_reasoning_level"]
            .as_str()
            .filter(|v| is_supported_effort(v) && supported_efforts.iter().any(|item| item == v))
            .map(str::to_owned);
        let priority = row["priority"].as_i64().unwrap_or(i64::MAX);
        models.push(OfficialCodexModel {
            slug: slug.to_owned(),
            display_name,
            context_window,
            default_effort,
            supported_efforts,
            priority,
        });
    }
    models.sort_by_key(|m| m.priority);
    models
}

fn parse_config_toml(text: &str) -> (Option<String>, Option<String>, Option<u64>) {
    let mut model = None;
    let mut effort = None;
    let mut context_window = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Only inspect top-level keys before the first [table] section.
        if line.starts_with('[') {
            break;
        }
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = strip_inline_comment(rest).trim();
        match key {
            "model" => {
                if let Some(s) = unquote_toml_string(val)
                    && crate::codex_launch::title_model(&s)
                {
                    model = Some(s);
                }
            }
            "model_reasoning_effort" => {
                if let Some(s) = unquote_toml_string(val)
                    && is_supported_effort(&s)
                {
                    effort = Some(s);
                }
            }
            "model_context_window" => {
                let digits: String = val.chars().filter(|c| *c != '_').collect();
                if let Ok(n) = digits.parse::<u64>()
                    && n > 0
                {
                    context_window = Some(n);
                }
            }
            _ => {}
        }
    }
    (model, effort, context_window)
}

fn strip_inline_comment(s: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_double && !in_single => return &s[..idx],
            _ => {}
        }
    }
    s
}

fn unquote_toml_string(val: &str) -> Option<String> {
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        serde_json::from_str::<String>(val).ok()
    } else if val.len() >= 2 && val.starts_with('\'') && val.ends_with('\'') {
        Some(val[1..val.len() - 1].to_owned())
    } else {
        None
    }
}

/// Check whether `openai-official` has an explicit API key configured in
/// `provider-config.json` (in which case it is a managed API-key route, not
/// native Codex CLI login).
pub(super) fn has_explicit_official_api_key(snapshot: &Value) -> bool {
    snapshot["providers"]["codex"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == "openai-official"))
        .and_then(|row| row["apiKey"].as_str())
        .is_some_and(|key| !key.trim().is_empty())
}

/// Build the official Codex group JSON for menu display.
pub(super) fn official_group_json(
    owner: &ShellOwner,
    session_id: &str,
    catalog: &OfficialCodexCatalog,
    used: u64,
    interactive: bool,
    in_place: bool,
) -> Value {
    let mut models = Vec::with_capacity(catalog.models.len());
    for entry in &catalog.models {
        let target = official_target(&entry.slug);
        let remembered = owner
            .card_effort(session_id, "codex", &target)
            .ok()
            .flatten()
            .flatten()
            .filter(|v| entry.supported_efforts.iter().any(|s| s == v));
        let effort = remembered.or_else(|| catalog.default_effort_for(entry));
        let window = catalog.effective_window(entry);
        let fits_bool = window > 0 && used < window;
        let fits = if interactive {
            json!(fits_bool)
        } else {
            Value::Null
        };
        let mut row = json!({
            "id": entry.slug,
            "displayName": entry.display_name,
            "contextWindow": window,
            "effort": effort,
            "supportedEfforts": entry.supported_efforts,
            "fits": fits,
        });
        if interactive && in_place && fits_bool {
            row["officialInPlace"] = json!(true);
        }
        models.push(row);
    }
    json!({
        "source": crate::codex_launch::NATIVE,
        "providerId": "",
        "name": "OpenAI 官方",
        "endpoint": "",
        "official": true,
        "models": models,
    })
}

/// Populate `result` for a native official Codex card (fresh or bound).
/// Returns `Ok(true)` if the card was handled as official native Codex.
pub(super) fn inspect_native(
    owner: &ShellOwner,
    options: &LaunchOptions,
    snapshot: &Value,
    id: &str,
    run: &str,
    binding: Option<&ProviderBinding>,
    metadata: &Value,
    result: &mut Value,
) -> Result<bool> {
    let Some(status) = owner.codex_native_status(id, run) else {
        return Ok(false);
    };
    let effective_meta = if binding.is_some() {
        metadata
    } else {
        &status.launch_metadata
    };
    if !is_native_meta(effective_meta) {
        return Ok(false);
    }
    if effective_meta["providerConfigId"] == "openai-official"
        && has_explicit_official_api_key(snapshot)
    {
        return Ok(false);
    }
    let Some(catalog) = load_catalog(&owner.launch_environment(), &options.shell_home) else {
        result["current"] =
            json!({"source": crate::codex_launch::NATIVE, "providerId": "", "model": ""});
        result["reason"] = json!("codex-native");
        return Ok(true);
    };
    let is_fresh = binding.is_none() && status.is_fresh;
    let resumable = binding.is_some_and(|b| b.resumable && b.restore_state == "none");
    let fresh_ready = is_fresh
        && status.emitted_output
        && matches!(result["workStatus"].as_str(), Some("idle" | "starting"));
    let interactive = fresh_ready
        || (resumable && matches!(result["workStatus"].as_str(), Some("idle" | "error")));
    if fresh_ready {
        result["workStatus"] = json!("idle");
    }
    let current_slug = status
        .model
        .as_deref()
        .filter(|m| !m.is_empty())
        .or_else(|| effective_meta["model"].as_str().filter(|m| !m.is_empty()))
        .or(catalog.config_model.as_deref())
        .or_else(|| catalog.models.first().map(|m| m.slug.as_str()))
        .unwrap_or_default()
        .to_owned();
    let current_entry = catalog.find(&current_slug);
    let current_target = official_target(&current_slug);
    let remembered = owner
        .card_effort(id, "codex", &current_target)
        .ok()
        .flatten()
        .flatten();
    let levels: Vec<String> = current_entry
        .map(|m| m.supported_efforts.clone())
        .unwrap_or_default();
    let current_effort = status
        .effort
        .as_deref()
        .or_else(|| effective_meta["agentEffort"].as_str())
        .or_else(|| effective_meta["reasoningEffort"].as_str())
        .or(remembered.as_deref())
        .or(catalog.config_effort.as_deref())
        .or_else(|| current_entry.and_then(|m| m.default_effort.as_deref()))
        .filter(|v| levels.is_empty() || levels.iter().any(|item| item == v))
        .map(str::to_owned)
        .or_else(|| default_concrete_effort(&levels).map(str::to_owned));
    let used = if is_fresh { 0 } else { status.used.unwrap_or(0) };

    result["officialCodex"] = json!(true);
    result["freshCard"] = json!(is_fresh);
    if is_fresh {
        result["bindingId"] = json!(format!("fresh:{run}"));
    }
    result["current"] = json!(current_target);
    result["currentName"] = json!("OpenAI 官方");
    result["currentEndpoint"] = json!("");
    result["model"] = json!(current_slug);
    result["used"] = json!(used);
    let in_place = interactive
        && matches!(result["workStatus"].as_str(), Some("idle" | "error"))
        && owner.official_tui_ready(id, run);
    if interactive && !levels.is_empty() {
        result["effortOptions"] = json!(levels);
        if in_place {
            result["hotEffort"] = json!(true);
        }
    }
    result["currentEffort"] = json!(current_effort);

    let official_group = official_group_json(owner, id, &catalog, used, interactive, in_place);
    if let Some(groups) = result["groups"].as_array_mut() {
        // Fresh native cards can also switch cleanly to any configured third-party
        // Codex provider (no thread header has been written yet).
        for group in groups.iter_mut() {
            let allow_third_party = is_fresh
                && interactive
                && (group["source"] != "codex-subscription"
                    || owner
                        .codex_subscription_access()
                        .is_some_and(|a| a.allowed()));
            for m in group["models"].as_array_mut().into_iter().flatten() {
                if allow_third_party && let Some(cap) = m["contextWindow"].as_u64() {
                    m["fits"] = json!(cap > 0);
                }
            }
        }
        groups.retain(|g| g["source"] != crate::codex_launch::NATIVE);
        groups.insert(0, official_group);
    }
    if !interactive {
        result["reason"] = json!("unsupported");
    }
    Ok(true)
}

/// Begin an Official Codex model switch (fresh or bound; Official↔Official or
/// Fresh Official->Third-Party) via clean CLI process restart.
pub(super) fn begin_model_switch(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    session_id: &str,
    request_id: u64,
    expected_run: &str,
    expected_binding: &str,
    revision: u64,
    target: AgentTarget,
) -> Result<PermissionChange> {
    let menu = inspect(owner, options, store, session_id)?;
    ensure!(
        menu["officialCodex"] == true
            && menu["runId"] == expected_run
            && menu["bindingId"] == expected_binding
            && menu["revision"] == revision
            && matches!(menu["workStatus"].as_str(), Some("idle" | "error")),
        "会话或模型状态已变化，请重新选择"
    );
    let current: AgentTarget =
        serde_json::from_value(menu["current"].clone()).context("Missing current Codex model")?;
    ensure!(current != target, "已是当前模型");

    let catalog = load_catalog(&owner.launch_environment(), &options.shell_home)
        .context("未找到 Codex 官方模型目录")?;
    let used = menu["used"].as_u64().unwrap_or(0);
    let is_fresh = menu["freshCard"] == true;
    let current_effort = menu["currentEffort"].as_str();
    owner.remember_effort(session_id, "codex", &current, current_effort)?;

    let binding = if is_fresh {
        ensure!(
            owner.codex_binding(session_id)?.is_none(),
            "会话已开始对话，请重新选择"
        );
        None
    } else {
        let b = owner
            .codex_binding(session_id)?
            .context("Missing Codex binding")?;
        ensure!(b.id == expected_binding, "Codex binding changed");
        Some(b)
    };
    let mode = if let Some(b) = &binding {
        b.metadata["permissionMode"]
            .as_str()
            .context("Missing permission mode")?
            .to_owned()
    } else {
        owner
            .codex_native_status(session_id, expected_run)
            .and_then(|s| s.permission_mode)
            .context("Missing permission mode")?
    };

    let original_settings = official_settings(
        &current.model,
        current_effort,
        catalog
            .find(&current.model)
            .map(|m| catalog.effective_window(m)),
        is_fresh.then_some(mode.as_str()),
    );

    let (requested_endpoint, requested_settings) = if target.source == crate::codex_launch::NATIVE {
        let entry = catalog
            .find(&target.model)
            .context("目标官方 Codex 模型不可用")?;
        let window = catalog.effective_window(entry);
        ensure!(used < window, "目标模型上下文窗口不足");
        let remembered = owner
            .card_effort(session_id, "codex", &target)?
            .flatten()
            .filter(|v| entry.supported_efforts.iter().any(|s| s == v));
        let next_effort = remembered.or_else(|| catalog.default_effort_for(entry));
        (
            OFFICIAL_HASH.to_owned(),
            official_settings(
                &entry.slug,
                next_effort.as_deref(),
                Some(window),
                is_fresh.then_some(mode.as_str()),
            ),
        )
    } else {
        // Switching from Official Codex to a third-party/subscription provider is
        // only permitted on a fresh card (before a thread header locks model_provider).
        ensure!(
            is_fresh,
            "已有对话的 OpenAI 官方 Codex 会话仅支持在官方模型间切换"
        );
        let allocated = assigned(store, "codex", &target)?;
        let (_, to) = store.switch_routes("codex", revision, &target, &target)?;
        if to.is_codex_subscription() {
            ensure!(
                allocated.is_some()
                    && owner
                        .codex_subscription_access()
                        .is_some_and(|a| a.allowed())
                    && store.codex_subscription_route(&target)?.endpoint_hash()
                        == to.endpoint_hash(),
                "Subscription unavailable"
            );
        }
        let mut next = allocated.unwrap_or(to);
        if next.via_chat && !next.is_codex_subscription() && next.effort.is_none() {
            next.effort = store.default_effort_for("codex", &next.target)?;
        }
        if let Some(level) = owner.card_effort(session_id, "codex", &next.target)?.flatten()
            && store
                .session_efforts("codex", &next.binding())?
                .iter()
                .any(|v| v == &level)
        {
            next.effort = Some(level);
        }
        let mut settings = next.binding();
        settings["provider"] = json!("codex");
        settings["permissionMode"] = json!(mode);
        settings["freshPermission"] = json!(mode);
        if store.agent_allocation("codex")?.is_some() {
            settings["agentCodexStable"] = json!(true);
        }
        (next.endpoint_hash(), settings)
    };

    let switch = ModelSwitch {
        request_id,
        original: current,
        original_endpoint: OFFICIAL_HASH.to_owned(),
        requested: target,
        requested_endpoint,
        requested_settings,
        fresh_original: is_fresh.then_some(original_settings),
        reverting: false,
        compact: None,
        checkpoint: None,
    };
    let stop = owner.stop_for_provider_relaunch(session_id)?;
    Ok(PermissionChange {
        claude_carry: None,
        fresh_route: None,
        profile: LaunchProfile::Codex,
        binding,
        mode,
        switch: Some(switch),
        phase: PermissionPhase::Stopping(Some(stop)),
    })
}

/// Begin an Official Codex reasoning effort change (fresh or bound) via clean CLI restart.
pub(super) fn begin_effort_change(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    session_id: &str,
    request_id: u64,
    expected_run: &str,
    expected_binding: &str,
    revision: u64,
    target: AgentTarget,
    level: &str,
) -> Result<PermissionChange> {
    let menu = inspect(owner, options, store, session_id)?;
    ensure!(
        menu["officialCodex"] == true
            && menu["runId"] == expected_run
            && menu["bindingId"] == expected_binding
            && menu["revision"] == revision
            && menu["current"] == json!(target)
            && menu["currentEffort"] != json!(level)
            && matches!(menu["workStatus"].as_str(), Some("idle" | "error")),
        "会话或可用档位已变化，请重新选择"
    );
    let catalog = load_catalog(&owner.launch_environment(), &options.shell_home)
        .context("未找到 Codex 官方模型目录")?;
    let entry = catalog
        .find(&target.model)
        .context("当前官方 Codex 模型不可用")?;
    ensure!(
        entry.supported_efforts.iter().any(|v| v == level),
        "当前模型不支持该推理强度"
    );
    let window = catalog.effective_window(entry);
    let is_fresh = menu["freshCard"] == true;
    let binding = if is_fresh {
        ensure!(
            owner.codex_binding(session_id)?.is_none(),
            "会话已开始对话，请重新选择"
        );
        None
    } else {
        let b = owner
            .codex_binding(session_id)?
            .context("Missing Codex binding")?;
        ensure!(b.id == expected_binding, "Codex binding changed");
        Some(b)
    };
    let mode = if let Some(b) = &binding {
        b.metadata["permissionMode"]
            .as_str()
            .context("Missing permission mode")?
            .to_owned()
    } else {
        owner
            .codex_native_status(session_id, expected_run)
            .and_then(|s| s.permission_mode)
            .context("Missing permission mode")?
    };

    owner.remember_effort(session_id, "codex", &target, Some(level))?;
    let original_settings = official_settings(
        &entry.slug,
        menu["currentEffort"].as_str(),
        Some(window),
        is_fresh.then_some(mode.as_str()),
    );
    let requested_settings = official_settings(
        &entry.slug,
        Some(level),
        Some(window),
        is_fresh.then_some(mode.as_str()),
    );
    let switch = ModelSwitch {
        request_id,
        original: target.clone(),
        original_endpoint: OFFICIAL_HASH.to_owned(),
        requested: target,
        requested_endpoint: OFFICIAL_HASH.to_owned(),
        requested_settings,
        fresh_original: is_fresh.then_some(original_settings),
        reverting: false,
        compact: None,
        checkpoint: None,
    };
    let stop = owner.stop_for_provider_relaunch(session_id)?;
    Ok(PermissionChange {
        claude_carry: None,
        fresh_route: None,
        profile: LaunchProfile::Codex,
        binding,
        mode,
        switch: Some(switch),
        phase: PermissionPhase::Stopping(Some(stop)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_models_cache_filters_hidden_and_sorts_by_priority() {
        let raw = json!({
            "models": [
                {
                    "slug": "gpt-6.2-sol",
                    "display_name": "GPT-6.2-Sol",
                    "visibility": "list",
                    "priority": 3,
                    "context_window": 500000,
                    "default_reasoning_level": "low",
                    "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}, {"effort": "ultra"}]
                },
                {
                    "slug": "gpt-reserve",
                    "display_name": "GPT-Reserve",
                    "visibility": "hide",
                    "priority": 2,
                    "context_window": 272000,
                    "default_reasoning_level": "medium",
                    "supported_reasoning_levels": [{"effort": "medium"}]
                },
                {
                    "slug": "gpt-6.3-astra",
                    "display_name": "GPT-6.3-Astra",
                    "visibility": "list",
                    "priority": 1,
                    "context_window": 272000,
                    "default_reasoning_level": "medium",
                    "supported_reasoning_levels": [{"effort": "low"}, {"effort": "medium"}, {"effort": "high"}, {"effort": "max"}]
                }
            ]
        })
        .to_string();
        let models = parse_models_cache(&raw);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].slug, "gpt-6.3-astra");
        assert_eq!(models[0].display_name, "GPT-6.3-Astra");
        assert_eq!(models[0].context_window, 272_000);
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        assert_eq!(models[1].slug, "gpt-6.2-sol");
        assert_eq!(models[1].context_window, 500_000);
        assert_eq!(models[1].supported_efforts, vec!["low", "high", "ultra"]);
    }

    #[test]
    fn parses_top_level_codex_config_toml_only() {
        let toml = r#"
model_provider = "openai"
model = "gpt-6.3-astra" # active model
model_reasoning_effort = "low"
model_context_window = 872_000

[agents]
model = "should-ignore-nested"
model_reasoning_effort = "max"
"#;
        let (model, effort, window) = parse_config_toml(toml);
        assert_eq!(model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(effort.as_deref(), Some("low"));
        assert_eq!(window, Some(872_000));
    }

    #[test]
    fn identifies_native_official_codex_metadata_without_matching_third_party() {
        assert!(is_native_meta(&json!({"providerConfigId": "codex-native"})));
        assert!(is_native_meta(&json!({"providerConfigId": "openai-official"})));
        assert!(is_native_meta(&json!({
            "providerSource": "codex-native",
            "providerConfigId": "codex-native",
            "agentEndpointHash": OFFICIAL_HASH
        })));
        assert!(!is_native_meta(&json!({
            "providerSource": "codex",
            "providerConfigId": "deepseek-id",
            "agentEndpointHash": "abc123"
        })));
        assert!(!is_native_meta(&json!({
            "providerConfigId": "legacy-third-party-uuid"
        })));
    }

    #[test]
    fn load_catalog_caches_by_file_stamp_and_reloads_when_config_changes() {
        let dir = tempfile::tempdir().unwrap();
        let codex_dir = dir.path().join(".codex");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::write(
            codex_dir.join("models_cache.json"),
            json!({
                "models": [{
                    "slug": "gpt-6.3-astra",
                    "display_name": "GPT-6.3-Astra",
                    "visibility": "list",
                    "priority": 1,
                    "context_window": 272000,
                    "default_reasoning_level": "high",
                    "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]
                }]
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            codex_dir.join("config.toml"),
            "model = \"gpt-6.3-astra\"\nmodel_reasoning_effort = \"low\"\n",
        )
        .unwrap();

        let env = BTreeMap::new();
        let first = load_catalog(&env, dir.path()).expect("initial catalog");
        let second = load_catalog(&env, dir.path()).expect("cached catalog");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.config_effort.as_deref(), Some("low"));

        fs::write(
            codex_dir.join("config.toml"),
            "model = \"gpt-6.3-astra\"\nmodel_reasoning_effort = \"high\"\n",
        )
        .unwrap();
        let reloaded = load_catalog(&env, dir.path()).expect("reloaded catalog");
        assert!(!Arc::ptr_eq(&first, &reloaded));
        assert_eq!(reloaded.config_effort.as_deref(), Some("high"));
    }
}
