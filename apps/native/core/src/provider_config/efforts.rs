//! Preserve declarations separately from the options this transport can send.
use super::*;
use crate::model_windows::without_context_suffix;

const ORDER: &[&str] = &[
    "none", "enabled", "minimal", "low", "medium", "high", "xhigh", "max",
];

pub fn declared_efforts(row: &Value) -> Option<Vec<&str>> {
    let caps = &row["capabilities"];
    let flags = &caps["effort"];
    if flags["supported"] == false {
        return Some(Vec::new());
    }
    let values = [
        &row["supportedEfforts"],
        &row["effort"]["supported_levels"],
        &row["supported_reasoning_levels"],
        &caps["supportedEfforts"],
        &caps["supported_efforts"],
        &caps["reasoning_efforts"],
        &caps["reasoning_effort"],
        &caps["reasoning"]["supported_levels"],
        &caps["reasoning"]["effort"]["supported_levels"],
        &caps["effort"]["levels"],
        &caps["effort"]["supported_levels"],
        &caps["reasoning_effort"]["supported_levels"],
        &caps["reasoning"]["supported_efforts"],
        &caps["supported_reasoning_levels"],
    ]
    .into_iter()
    .find_map(Value::as_array);
    let Some(values) = values else {
        let fields = flags.as_object()?;
        if !fields.values().any(|v| v["supported"].is_boolean()) {
            return None;
        }
        return Some(
            fields
                .iter()
                .filter(|(_, v)| v["supported"] == true)
                .map(|(k, _)| k.as_str())
                .filter(|v| v.len() <= 64 && !v.chars().any(char::is_control))
                .collect(),
        );
    };
    let mut out = Vec::new();
    for level in values
        .iter()
        .filter_map(|v| v.as_str().or_else(|| v["effort"].as_str()))
    {
        if flags[level]["supported"] != false
            && level != "follow"
            && !level.is_empty()
            && level.len() <= 64
            && !level.chars().any(char::is_control)
            && !out.contains(&level)
        {
            out.push(level);
        }
    }
    Some(out)
}

// Only explicit type flags indicate a switch. A reasoning boolean or an
// option to hide reasoning text says nothing about disabling generation.
pub fn thinking_types(row: &Value) -> Option<Vec<&'static str>> {
    let cap = &row["capabilities"]["thinking"];
    let known = ["disabled", "enabled", "adaptive"];
    if let Some(types) = row["thinkingTypes"].as_array() {
        return Some(
            known
                .into_iter()
                .filter(|v| types.iter().any(|t| t == v))
                .collect(),
        );
    }
    if cap["supported"] == false {
        return Some(vec![]);
    }
    if cap["supported"] != true || !cap["types"].is_object() {
        return None;
    }
    Some(
        known
            .into_iter()
            .filter(|v| cap["types"][*v]["supported"] == true)
            .collect(),
    )
}

pub fn deepseek_model(endpoint: &str, model: &str) -> bool {
    preset_chat_endpoint(endpoint) == Some("https://api.deepseek.com/v1")
        && matches!(
            without_context_suffix(model),
            "deepseek-flash" | "deepseek-v4-pro"
        )
}

pub fn canonical_effort<'a>(endpoint: &str, model: &str, level: &'a str) -> &'a str {
    if deepseek_model(endpoint, model) {
        match level {
            "minimal" => "low",
            "medium" | "xhigh" => "high",
            "ultra" => "max",
            _ => level,
        }
    } else {
        level
    }
}

pub(super) fn official(endpoint: &str, model: &str) -> Option<&'static [&'static str]> {
    if deepseek_model(endpoint, model) {
        return Some(&["none", "low", "high", "max"]);
    }
    let id = model.to_ascii_lowercase();
    let base = endpoint.trim_end_matches('/');
    match (preset_chat_endpoint(base).unwrap_or(base), id.as_str()) {
        ("https://open.bigmodel.cn/api/paas/v4", "glm-4.7")
        | ("https://api.minimax.cn/v1", "minimax-m3") => Some(&["none", "enabled"]),
        ("https://open.bigmodel.cn/api/paas/v4", "glm-5.4" | "glm-5.3" | "glm-5.3-flash") => {
            Some(&[])
        }
        (
            "https://api.minimax.cn/v1",
            "minimax-m3.1-flash"
            | "minimax-m4"
            | "minimax-m4-highspeed"
            | "minimax-internal-model"
            | "internal-model",
        ) => Some(CHAT_EFFORTS),
        (
            "https://api.moonshot.cn/v1",
            "kimi-k3.1-pro" | "kimi-k3" | "kimi-k3.1-pro-highspeed" | "kimi-k3-highspeed",
        ) => Some(&["low", "high", "max"]),
        ("https://api.moonshot.cn/v1", "kimi-k2.6") => Some(&["none", "enabled"]),
        ("https://api.moonshot.cn/v1", "kimi-k2.7-code" | "kimi-k2.7-code-highspeed") => Some(&[]),
        (
            "https://api.openai.com/v1" | "https://api.openai.com",
            "gpt-5.4" | "gpt-5.4-mini" | "gpt-5.5",
        ) => Some(&["none", "low", "medium", "high", "xhigh"]),
        ("https://api.openai.com/v1" | "https://api.openai.com", "gpt-5.3-codex") => {
            Some(&["low", "medium", "high", "xhigh"])
        }
        ("https://api.openai.com/v1" | "https://api.openai.com", "gpt-6.3-astra") => {
            Some(CHAT_EFFORTS)
        }
        ("https://api.anthropic.com" | "https://api.anthropic.com/v1", id) => match id {
            "claude-opus-4-6" | "claude-sonnet-4-6" => {
                Some(&["none", "low", "medium", "high", "max"])
            }
            "claude-opus-4-7" | "claude-opus-4-8" => {
                Some(&["none", "low", "medium", "high", "xhigh", "max"])
            }
            "claude-fable-5" | "claude-fable-5-1" | "claude-fable-5-2" | "claude-mythos-5"
            | "claude-mythos-5-1" | "claude-mythos-5-2" | "claude-opus-5-5" | "claude-sonnet-5"
            | "claude-sonnet-5-5" => Some(CHAT_EFFORTS),
            "claude-opus-5" | "claude-haiku-5-5" => {
                Some(&["none", "low", "medium", "high", "xhigh", "max"])
            }
            _ => None,
        },
        _ => None,
    }
}

pub(crate) fn options(
    endpoint: &str,
    model: &str,
    metadata: &Value,
    agent: &str,
    chat: bool,
) -> Option<Vec<&'static str>> {
    let declared = declared_efforts(metadata);
    let model = metadata["resolvedModel"].as_str().unwrap_or(model);
    let preset = official(endpoint, model);
    let types = thinking_types(metadata);
    if agent == "antigravity" && !chat && declared.is_none() && preset.is_none() {
        let levels = antigravity_efforts(model);
        return (!levels.is_empty()).then(|| levels.to_vec());
    }
    let levels = declared
        .as_deref()
        .or(preset)
        .or_else(|| types.as_ref().map(|_| &[][..]))?;
    let switch = types.as_ref().is_some_and(|t| t.contains(&"disabled"));
    let has_levels = levels
        .iter()
        .any(|v| CHAT_EFFORTS.contains(v) || *v == "minimal");
    // The empty official presets are forced-on models. The documentation
    // excludes toggling but does not refute explicitly declared strengths.
    let forced = preset.is_some_and(|p| p.is_empty());
    let mut result = Vec::new();
    for &level in ORDER {
        let supported = match agent {
            "codex-subscription" => crate::dispatch_roles::CODEX_NATIVE_EFFORTS.contains(&level),
            "codex" if !chat => {
                CODEX_EFFORTS.contains(&level)
                    || level == "max"
                        && matches!(
                            endpoint.trim_end_matches('/'),
                            "https://api.openai.com" | "https://api.openai.com/v1"
                        )
                        && preset.is_some_and(|p| p.contains(&"max"))
            }
            "antigravity" if !chat => antigravity_efforts(model).contains(&level),
            "claude-code" if !chat => level != "minimal",
            "codex" | "antigravity" | "claude-code" | "dsh" => true,
            _ => false,
        };
        if !supported
            || (forced && matches!(level, "none" | "enabled"))
            || (!forced && preset.is_some_and(|p| !p.contains(&level)))
        {
            continue;
        }
        if matches!(level, "none" | "enabled")
            && let Some(types) = &types
        {
            if switch
                && (level == "none"
                    || !has_levels
                        && types.contains(&"enabled")
                        && !matches!(
                            endpoint.trim_end_matches('/'),
                            "https://api.anthropic.com" | "https://api.anthropic.com/v1"
                        ))
            {
                result.push(level);
            }
            continue;
        }
        if levels
            .iter()
            .any(|v| canonical_effort(endpoint, model, v) == level)
            || !levels.is_empty()
                && matches!(level, "none" | "enabled")
                && preset.is_some_and(|p| p.contains(&level))
        {
            result.push(level);
        }
    }
    Some(result)
}

pub fn effort_options(provider: &Value, agent: &str, model: &str) -> Option<Vec<&'static str>> {
    let agent = match agent {
        "agy" => "antigravity",
        "claude" => "claude-code",
        other => other,
    };
    let row = agents::effective_provider(provider);
    let fallback = chat_fallback(&row, agent).or_else(|| upstream_fallback(&row,agent));
    let catalog = fallback.unwrap_or(&row["agentCatalogs"][agent]);
    let chat = agent == "dsh"
        || fallback.is_some()
        || row["kind"] == "subscription"
        || row["cli"] == ANTIGRAVITY_SUBSCRIPTION
        || (agent == "claude-code" && (row["viaChat"] == true || row["upstreamProtocol"].is_string()));
    let endpoint = catalog["endpoint"]
        .as_str()
        .or_else(|| row["endpoint"].as_str())
        .unwrap_or_default();
    let id = without_context_suffix(model);
    let metadata = [
        &catalog["models"],
        &row["subscription"]["modelMetadata"],
        &row["modelMetadata"],
    ]
    .into_iter()
    .filter_map(Value::as_array)
    .flatten()
    .find(|m| {
        m["id"]
            .as_str()
            .is_some_and(|s| without_context_suffix(s) == id)
            && (declared_efforts(m).is_some()
                || thinking_types(m).is_some()
                || m["resolvedModel"].is_string())
    })
    .unwrap_or(&Value::Null);
    let client = if row["subscription"]["provider"] == "codex" || row["cli"] == "codex-subscription"
    {
        if agent == "claude-code" {
            // The Claude role editor still uses the narrower subscription mapping.
            return options(endpoint, id, metadata, "codex", false);
        }
        "codex-subscription"
    } else {
        agent
    };
    options(endpoint, id, metadata, client, chat)
}

/// Default concrete effort tier when a model supports explicit levels but has no
/// configured default ("模型默认" is removed from card menus; default to `high`).
pub fn default_concrete_effort<S: AsRef<str>>(levels: &[S]) -> Option<&'static str> {
    for candidate in ["high", "medium", "max", "xhigh", "low", "enabled", "none"] {
        if levels.iter().any(|v| v.as_ref() == candidate) {
            return Some(candidate);
        }
    }
    None
}
