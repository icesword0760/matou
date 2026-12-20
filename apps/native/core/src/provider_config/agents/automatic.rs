use super::*;
use std::borrow::Cow;

// Only the preset paths are interchangeable. A custom path may belong to a
// different product on the very same host.
pub fn preset_chat_endpoint(endpoint: &str) -> Option<&'static str> {
    match endpoint.trim().trim_end_matches('/') {
        "https://api.deepseek.com/anthropic"
        | "https://api.deepseek.com"
        | "https://api.deepseek.com/v1" => Some("https://api.deepseek.com/v1"),
        "https://open.bigmodel.cn/api/anthropic" | "https://open.bigmodel.cn/api/paas/v4" => {
            Some("https://open.bigmodel.cn/api/paas/v4")
        }
        "https://api.moonshot.cn/anthropic" | "https://api.moonshot.cn/v1" => {
            Some("https://api.moonshot.cn/v1")
        }
        "https://api.minimax.cn/anthropic" | "https://api.minimax.cn/v1" => {
            Some("https://api.minimax.cn/v1")
        }
        _ => None,
    }
}

pub fn preset_limit(endpoint: &str, model: &str) -> Option<u64> {
    let chat = preset_chat_endpoint(endpoint)?;
    if chat == "https://api.deepseek.com/v1"
        && matches!(model, "deepseek-flash" | "deepseek-v4-pro")
    {
        return Some(1_048_576);
    }
    crate::model_windows::known_context_window(model)
}

pub fn preset_efforts(endpoint: &str, model: &str) -> Option<&'static [&'static str]> {
    crate::provider_config::efforts::official(endpoint,model)
}

fn shared(row: &Value) -> bool {
    row["builtIn"] != true
        && row["kind"] != "subscription"
        && row.get("subscription").is_none()
        && row.get("sharedProviderId").is_none()
}

// Derive only for readers: an unrelated save must not freeze a generated list
// or keep offering stale models after credentials or metadata change.
pub(in crate::provider_config) fn effective_provider(row: &Value) -> Cow<'_, Value> {
    let original = Cow::Borrowed(row);
    if !shared(row)
        || !row["agentCatalogs"]["dsh"].is_null()
        || !(row["agentCatalogs"].is_null() || row["agentCatalogs"].is_object())
    {
        return original;
    }
    let Some(base) = row["endpoint"].as_str() else {
        return original;
    };
    let clean = base.trim_end_matches('/');
    let endpoint = if let Some(preset) = preset_chat_endpoint(base) {
        preset
    } else if clean == "https://opencode.ai/inference/go/anthropic" {
        "https://opencode.ai/inference/go/v1"
    } else {
        // Only fill a missing directory. Never replace an explicitly configured path.
        let Some(metadata) = row["modelMetadata"].as_array() else { return original };
        if row["agentCatalogs"].as_object().is_some_and(|c| c.values().any(|v|
            v["models"].as_array().is_some_and(|m| !m.is_empty()))) {
            return original;
        }
        let agent = if clean.ends_with("/v1beta") {
            "antigravity"
        } else if row["cli"] == "claude-code" {
            "claude-code"
        } else if clean.ends_with("/v1") {
            "dsh"
        } else if row["cli"] == "codex" {
            "codex"
        } else {
            return original;
        };
        if !row["agentCatalogs"][agent].is_null() { return original; }
        let models: Vec<_> = metadata.iter().filter(|m| is_chat_model(m)).cloned().collect();
        if models.is_empty() { return original; }
        let mut value = row.clone();
        let mut catalog = json!({"protocol":protocol(agent).unwrap(),"models":models});
        if agent == "antigravity" {
            catalog["endpoint"] = json!(clean.trim_end_matches("/v1beta"));
        }
        value["agentCatalogs"][agent] = catalog;
        return Cow::Owned(value);
    };
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in [
        &row["modelMetadata"],
        &row["agentCatalogs"]["claude-code"]["models"],
    ]
    .into_iter()
    .filter_map(Value::as_array)
    .flatten().filter(|m| is_chat_model(m))
    {
        let Some(id) = item["id"]
            .as_str()
            .map(crate::model_windows::without_context_suffix)
            .filter(|id| valid_model(id))
        else {
            continue;
        };
        let Some(limit) = item["contextWindow"]
            .as_u64()
            .or_else(|| preset_limit(base, id))
            .filter(|v| *v > 0 && *v <= i64::MAX as u64)
        else {
            continue;
        };
        if seen.insert(id) {
            models.push(json!({"id":id,"contextWindow":limit}));
        }
    }
    if row["modelMetadata"].is_null()
        && let Some(id) = row["model"].as_str().filter(|id| valid_model(id))
        && seen.insert(id)
        && let Some(limit) = preset_limit(base, id)
    {
        models.push(json!({"id":id,"contextWindow":limit}));
    }
    if models.is_empty() {
        return original;
    }
    let mut derived = row.clone();
    let mut catalog = json!({"protocol":"openai-completions","models":models});
    if endpoint != base.trim_end_matches('/') {
        catalog["endpoint"] = json!(endpoint);
    }
    derived["agentCatalogs"]["dsh"] = catalog;
    Cow::Owned(derived)
}

// Search is not a Chat conversion. Only use declarations for a matching
// native endpoint. Explicit search directories retain their own address.
pub const DEEPSEEK_SEARCH: &str = "https://api.deepseek.com/anthropic/v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchService {
    Kimi,
    Glm,
    MiniMax,
}
impl SearchService {
    pub fn for_provider(base: &str) -> Option<Self> {
        if base.trim_end_matches('/') == "https://open.bigmodel.cn/api/v1" {
            return Some(Self::Glm);
        }
        match preset_chat_endpoint(base)? {
            "https://api.moonshot.cn/v1" => Some(Self::Kimi),
            "https://open.bigmodel.cn/api/paas/v4" => Some(Self::Glm),
            "https://api.minimax.cn/v1" => Some(Self::MiniMax),
            _ => None,
        }
    }
    pub fn url(self) -> &'static str {
        match self {
            Self::Kimi => "https://api.moonshot.cn/v1/tools/search",
            Self::Glm => "https://open.bigmodel.cn/api/paas/v4/web_search",
            Self::MiniMax => "https://api.minimax.cn/v1/coding_plan/search",
        }
    }
    pub fn at(url: &str) -> Option<Self> {
        [Self::Kimi, Self::Glm, Self::MiniMax]
            .into_iter()
            .find(|s| s.url() == url)
    }
}

pub fn search_catalog(row: &Value, agent: &str) -> Option<Value> {
    let cat = &row["agentCatalogs"][agent];
    if !shared(row) || !matches!(agent, "dsh" | "antigravity" | "codex") {
        return None;
    }
    let base = row["endpoint"].as_str()?;
    if let Some(service) = SearchService::for_provider(base)
        && cat.get("searchModels").is_none()
        && cat.get("searchEndpoint").is_none()
    {
        // A stable service target, never a chat model or a guessed model window.
        return Some(
            json!({"endpoint":service.url(),"service":true,"models":[{"id":"web-search"}]}),
        );
    }
    if preset_chat_endpoint(base) == Some("https://api.deepseek.com/v1")
        && cat.get("searchModels").is_none()
        && cat.get("searchEndpoint").is_none()
    {
        let models: Vec<_> = row["agentCatalogs"]["dsh"]["models"]
            .as_array()?
            .iter()
            .filter(|m| {
                let declaration = row["modelMetadata"]
                    .as_array()
                    .and_then(|ms| ms.iter().find(|v| v["id"] == m["id"]))
                    .and_then(|v| v["webSearch"].as_bool());
                declaration.unwrap_or_else(|| {
                    matches!(m["id"].as_str(), Some("deepseek-flash" | "deepseek-v4-pro"))
                })
            })
            .cloned()
            .collect();
        return (!models.is_empty()).then(|| json!({"endpoint":DEEPSEEK_SEARCH,"models":models}));
    }
    if cat["protocol"] != protocol(agent).ok()? {
        return None;
    }
    let mut endpoint = cat["searchEndpoint"].as_str().unwrap_or(base);
    let models = if let Some(manual) = cat["searchModels"].as_array() {
        manual.clone()
    } else {
        if cat["searchEndpoint"].is_string() {
            return None;
        }
        if agent == "dsh" {
            if preset_chat_endpoint(base) != Some("https://api.deepseek.com/v1") {
                return None;
            }
            endpoint = "https://api.deepseek.com/anthropic/v1";
        } else if cat["endpoint"].as_str().is_some_and(|e| e != base) {
            return None;
        }
        let metadata = row["modelMetadata"].as_array()?;
        cat["models"]
            .as_array()?
            .iter()
            .filter(|m| {
                metadata
                    .iter()
                    .any(|v| v["id"] == m["id"] && v["webSearch"] == true)
            })
            .cloned()
            .collect()
    };
    scoped_endpoint(base, endpoint).ok()?;
    check_search_endpoint(endpoint).ok()?;
    (!models.is_empty()).then(|| json!({"endpoint":endpoint,"models":models}))
}
