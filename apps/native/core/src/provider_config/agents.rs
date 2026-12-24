//! Agent choices reference a single existing provider row. Only the launch
//! resolver reads its key. Official accounts never participate in this lookup.
use super::*;
mod allocation;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentTarget {
    pub source: String,
    pub provider_id: String,
    pub model: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AgentChoice {
    pub target: AgentTarget,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<AgentTarget>,
}

// Intentionally neither Debug nor Serialize.
pub struct AgentRoute {
    /// A shared Chat Completions endpoint supplies this agent's native protocol.
    pub via_chat: bool,
    /// The upstream wire format when neither native nor Chat is available.
    pub upstream_protocol: Option<String>,
    pub thinking_switch: bool,
    pub target: AgentTarget,
    pub endpoint: String,
    pub api_key: String,
    pub capacity: u64,
    pub compaction: Option<Box<AgentRoute>>,
    pub effort: Option<String>,
    pub context_window: Option<u64>,
}

fn protocol(agent: &str) -> Result<&'static str> {
    match agent {
        "antigravity" => Ok("gemini"),
        "claude-code" => Ok("anthropic-messages"),
        "codex" => Ok("openai-responses"),
        "dsh" => Ok("openai-completions"),
        _ => anyhow::bail!("Unknown agent"),
    }
}

pub(super) fn valid_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 256
        && !model.starts_with('-')
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:".contains(&b))
        && !model.split('/').any(|part| matches!(part, "" | "." | ".."))
}

pub(super) fn update_catalogs(
    row: &mut Map<String, Value>,
    input: &Value,
    same_endpoint: bool,
) -> Result<()> {
    if !same_endpoint {
        row.shift_remove("agentCatalogs");
    }
    let Some(catalogs) = input.get("agentCatalogs") else {
        return Ok(());
    };
    ensure!(
        row.get("builtIn") != Some(&Value::Bool(true)),
        "Official accounts cannot be shared"
    );
    let base = row
        .get("endpoint")
        .and_then(Value::as_str)
        .context("Missing provider endpoint")?
        .to_owned();
    let saved = row
        .entry("agentCatalogs")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .context("Invalid agent catalogs")?;
    for (agent, catalog) in require_object(catalogs, "Invalid agent catalogs")? {
        ensure!(
            catalog["protocol"] == protocol(agent)?,
            "Incompatible model protocol"
        );
        ensure!(
            catalog
                .as_object()
                .is_some_and(|obj| obj.keys().all(|key| matches!(
                    key.as_str(),
                    "protocol" | "endpoint" | "models" | "searchEndpoint" | "searchModels"
                ))),
            "Invalid catalog fields"
        );
        ensure!(catalog["models"].is_array(), "Missing agent models");
        ensure!(
            agent != "claude-code"
                || (catalog["searchModels"].is_null() && catalog["searchEndpoint"].is_null()),
            "Use Claude web search assignments"
        );
        let entry = saved
            .entry(agent)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("Invalid agent catalog")?;
        entry.insert("protocol".into(), catalog["protocol"].clone());
        for field in ["endpoint", "searchEndpoint"] {
            if let Some(value) = catalog.get(field) {
                if value.is_null() || value == "" {
                    entry.shift_remove(field);
                } else {
                    let url = value.as_str().context("Invalid catalog endpoint")?;
                    scoped_endpoint(&base, url)?;
                    entry.insert(field.into(), json!(url));
                }
            }
        }
        for field in ["models", "searchModels"] {
            let Some(value) = catalog.get(field) else {
                continue;
            };
            let mut ids = std::collections::HashSet::new();
            let mut updated = Vec::new();
            for model in value.as_array().context("Invalid model list")? {
                let id = model["id"].as_str().context("Missing agent model ID")?;
                ensure!(
                    valid_model(id)
                        && ids.insert(id)
                        && model["contextWindow"]
                            .as_u64()
                            .is_some_and(|n| n > 0 && i64::try_from(n).is_ok())
                        && model.as_object().is_some_and(|m| m.len()==2 || field=="models" && m.len()==3 && model["supportedEfforts"].is_array()),
                    "Invalid agent model"
                );
                let mut item = entry
                    .get(field)
                    .and_then(Value::as_array)
                    .and_then(|list| list.iter().find(|m| m["id"] == model["id"]))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                item["id"] = model["id"].clone();
                item["contextWindow"] = model["contextWindow"].clone();
                if let Some(levels)=declared_efforts(model) {
                    item["supportedEfforts"]=json!(levels);
                }
                updated.push(item);
            }
            entry.insert(field.into(), Value::Array(updated));
        }
        if entry.contains_key("searchEndpoint")
            || entry
                .get("searchModels")
                .and_then(Value::as_array)
                .is_some_and(|list| !list.is_empty())
        {
            check_search_endpoint(
                entry
                    .get("searchEndpoint")
                    .and_then(Value::as_str)
                    .unwrap_or(&base),
            )?;
        }
    }
    Ok(())
}

fn safe_endpoint(endpoint: &str) -> Result<url::Url> {
    ensure!(
        !endpoint.contains(['\\', '\r', '\n', '\t']) && endpoint.trim() == endpoint,
        "Invalid endpoint"
    );
    let url = url::Url::parse(endpoint).ok().context("Invalid endpoint")?;
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && (url.scheme() == "https"
                || url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]"))),
        "Unsafe model endpoint"
    );
    Ok(url)
}

// Subscription login/session hosts do not implement the API-key adapters.
// This is independent of the provider that owns the user's primary model.
fn check_search_endpoint(endpoint: &str) -> Result<()> {
    let url = safe_endpoint(endpoint)?;
    let host = url
        .host_str()
        .context("Missing search host")?
        .trim_end_matches('.');
    let subscription = [
        "chatgpt.com",
        "auth.openai.com",
        "chat.openai.com",
        "claude.ai",
        "accounts.google.com",
        "oauth2.googleapis.com",
        "cloudcode-pa.googleapis.com",
        "daily-cloudcode-pa.googleapis.com",
        "autopush-cloudcode-pa.googleapis.com",
    ];
    ensure!(
        !subscription
            .iter()
            .any(|domain| host == *domain || host.ends_with(&format!(".{domain}"))),
        "Web search requires an API key endpoint, not a subscription endpoint"
    );
    Ok(())
}

fn scoped_endpoint(base: &str, selected: &str) -> Result<()> {
    ensure!(
        safe_endpoint(base)?.origin() == safe_endpoint(selected)?.origin(),
        "Agent endpoint must use the provider origin"
    );
    Ok(())
}

/// Self-heal saved Anthropic catalog entries where a catalog-only sibling path
/// (`/models` or `/api/paas/v4/models`) previously stripped the `/anthropic` base.
fn canonical_catalog_endpoint<'a>(
    base: &'a str,
    selected: &'a str,
    protocol: Option<&str>,
) -> &'a str {
    if protocol == Some("anthropic-messages") {
        let base_clean = base.trim().trim_end_matches('/');
        let sel_clean = selected.trim().trim_end_matches('/');
        if (base_clean == "https://api.deepseek.com/anthropic"
            && sel_clean == "https://api.deepseek.com")
            || (base_clean == "https://open.bigmodel.cn/api/anthropic"
                && sel_clean == "https://open.bigmodel.cn/api/paas/v4")
        {
            return base;
        }
    }
    selected
}

/// Prefer a native directory, then an explicit or derived Chat directory.
/// Search declarations never override the main model.
pub fn chat_fallback<'a>(row: &'a Value, agent: &str) -> Option<&'a Value> {
    let cat = &row["agentCatalogs"]["dsh"];
    let native = &row["agentCatalogs"][agent];
    let search_only = native["models"].as_array().is_some_and(Vec::is_empty)
        && native["searchModels"]
            .as_array()
            .is_some_and(|m| !m.is_empty())
        && native["endpoint"].is_null()
        && protocol(agent).is_ok_and(|p| native["protocol"] == p);
    (matches!(agent, "codex" | "antigravity" | "claude-code")
        && (native.is_null() || search_only)
        && !claude_directory(row, agent)
        && row["builtIn"] != true
        && row["kind"] != "subscription"
        && row.get("subscription").is_none()
        && cat["protocol"] == "openai-completions"
        && cat["models"].as_array().is_some_and(|m| m.iter().any(is_chat_model)))
    .then_some(cat)
}


pub fn is_chat_model(model: &Value) -> bool {
    if model.get("type").is_some_and(|t| t != "chat") {
        return false;
    }
    let id = model["id"].as_str().unwrap_or_default().to_ascii_lowercase();
    // Older saved catalogs kept the ID but dropped the model type.
    !id.ends_with("-decision")
        && ![
            "-decision-",
            "embedding",
            "-tts",
            "whisper",
            "rerank",
            "moderation",
            "gpt-image-",
            "dall-e",
            "matou-chatgpt/",
            "matou-antigravity/",
        ]
        .iter()
        .any(|pattern| id.contains(pattern))
}

// Rows owned by the original Messages editor may predate agentCatalogs.
// A separately declared Chat/Gemini directory can also be the only upstream.
fn claude_directory(row: &Value, agent: &str) -> bool {
    if agent != "claude-code" || !(row["cli"] == agent || row["cli"].is_null()) {
        return false;
    }
    let Some(base) = row["endpoint"].as_str() else { return false };
    let base = base.trim_end_matches('/');
    if base.ends_with("/anthropic") || base == "https://api.anthropic.com/v1" {
        return true;
    }
    let catalogs = &row["agentCatalogs"];
    (row["model"].is_string() || row["modelMetadata"].is_array())
        && !["dsh", "antigravity"].iter().any(|key| {
            catalogs[*key]["models"].as_array().is_some_and(|items| !items.is_empty())
        })
}

pub fn upstream_fallback<'a>(row: &'a Value, agent: &str) -> Option<&'a Value> {
    if row["builtIn"] == true || row["kind"] == "subscription" || row.get("subscription").is_some()
        || row["agentCatalogs"][agent]["models"].as_array().is_some_and(|m| !m.is_empty())
        || claude_directory(row, agent) || chat_fallback(row, agent).is_some()
    {
        return None;
    }
    ["claude-code", "antigravity", "codex"].into_iter().find_map(|source| {
        let catalog = &row["agentCatalogs"][source];
        (catalog["protocol"] == protocol(source).ok()?
            && catalog["models"].as_array().is_some_and(|models| models.iter().any(is_chat_model)))
            .then_some(catalog)
    })
}

mod automatic;
pub use automatic::{SearchService,DEEPSEEK_SEARCH, preset_efforts, preset_chat_endpoint, preset_limit, search_catalog};
pub(super) use automatic::effective_provider;

pub const ANTIGRAVITY_SUBSCRIPTION: &str = "antigravity-subscription";

pub const CODEX_SUBSCRIPTION: &str = "codex-subscription";

/// Only the account's own directory can make a subscription model selectable.
/// Never present bundled model IDs as account entitlements.
pub fn codex_subscription_catalog(row: &Value) -> Option<Value> {
    (row["subscription"]["provider"] == "codex").then(|| managed_subscription_catalog(row, "codex")).flatten()
}

pub fn managed_subscription_catalog(row: &Value, agent: &str) -> Option<Value> {
    let wire = protocol(agent).ok()?;
    let source = match row["subscription"]["provider"].as_str()? { "codex" => CODEX_SUBSCRIPTION, "antigravity" => ANTIGRAVITY_SUBSCRIPTION, _ => return None };
    let sub = &row["subscription"];
    let id = row["id"].as_str().filter(|id| !id.is_empty())?;
    if row["kind"] != "subscription"
        || !matches!(sub["provider"].as_str(), Some("codex" | "antigravity"))
        || sub["account"]["status"] != "ready"
        || row["builtIn"] == true
    {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut models = vec![];
    for model in sub["modelMetadata"].as_array()? {
        let Some(name) = model["id"].as_str().filter(|name| valid_model(name)) else {
            continue;
        };
        if !is_chat_model(model) { continue; }
        if !seen.insert(name) {
            return None;
        }
        if validate_subscription_role(sub, std::slice::from_ref(model), name, None).is_err()
            || name.starts_with("matou-")
        {
            continue;
        }
        let valid_limit = |v: &Value| v.as_u64().filter(|n| *n > 0 && i64::try_from(*n).is_ok());
        let limit = match (
            valid_limit(&model["contextWindow"]),
            valid_limit(&model["maxContextWindow"]),
        ) {
            (Some(a), Some(b)) => a.max(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => continue,
        };
        let mut item = json!({"id":name,"contextWindow":limit});
        if let Some(levels) = model["supportedEfforts"].as_array() {
            item["supportedEfforts"] = json!(
                levels
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|k| if sub["provider"] == "codex" {crate::dispatch_roles::CODEX_NATIVE_EFFORTS.contains(k)} else {CHAT_EFFORTS.contains(k)})
                    .collect::<Vec<_>>()
            );
        }
        models.push(item);
    }
    if models.is_empty() {
        return None;
    }
    Some(
        json!({"cli":source,"name":row["name"],"id":id,"agentCatalogs":{agent:{"protocol":wire,"models":models}}}),
    )
}

fn subscription_route(state: &Value, target: &AgentTarget) -> Result<AgentRoute> {
    use sha2::{Digest, Sha256};
    ensure!(
        matches!(target.source.as_str(), CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION),
        "Not a managed subscription"
    );
    let mut accounts = state["providers"]["claude-code"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["id"] == target.provider_id);
    let row = accounts.next().context("Missing managed subscription")?;
    ensure!(accounts.next().is_none(), "Ambiguous managed subscription");
    let identity = subscription_identity(row).context("Missing subscription identity")?;
    let directory = managed_subscription_catalog(row, "codex").context("Subscription unavailable")?;
    ensure!(directory["cli"] == target.source, "Subscription provider changed");
    let provider = row["subscription"]["provider"].as_str().context("Missing subscription provider")?;
    let capacity = directory["agentCatalogs"]["codex"]["models"]
        .as_array()
        .and_then(|list| list.iter().find(|item| item["id"] == target.model))
        .and_then(|item| item["contextWindow"].as_u64())
        .context("Selected model is not available for this account")?;
    // This is a local identity stamp, not a routable URL or a credential.
    let pin = Sha256::digest(serde_json::to_vec(&(
        &target.provider_id,
        identity.credential_name,
        identity.auth_index,
        identity.email,
    ))?);
    Ok(AgentRoute {
        target: target.clone(),
        endpoint: format!("matou-subscription://{provider}/{pin:x}"),
        api_key: String::new(),
        capacity,
        thinking_switch: false,
        via_chat: false,
        upstream_protocol: None,
        compaction: None,
        effort: None,
        context_window: None,
    })
}

fn resolve(state: &Value, agent: &str, target: &AgentTarget) -> Result<AgentRoute> {
    if matches!(target.source.as_str(), CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION) {
        protocol(agent)?;
        return subscription_route(state, target);
    }
    resolve_catalog(state, agent, target, false)
}

// The original Claude editor already records Messages models and their limits.
// A different protocol, a search route or a different endpoint always needs
// its own explicitly confirmed catalog.
fn claude_metadata<'a>(row: &'a Value, agent: &str, source: &str) -> Option<&'a Value> {
    (agent == "claude-code" && source == agent && row["agentCatalogs"][agent].is_null()
        && chat_fallback(row, agent).is_none() && upstream_fallback(row, agent).is_none())
        .then_some(&row["modelMetadata"])
}

// Search uses its own compatible directory, never the Chat conversion alone.
fn resolve_catalog(
    state: &Value,
    agent: &str,
    target: &AgentTarget,
    search: bool,
) -> Result<AgentRoute> {
    ensure!(
        CLIS.contains(&target.source.as_str())
            && !target.provider_id.is_empty()
            && valid_model(&target.model),
        "Invalid provider target"
    );
    let mut rows = state["providers"][&target.source]
        .as_array()
        .context("Unavailable provider group")?
        .iter()
        .filter(|r| r["id"] == target.provider_id);
    let row = rows.next().context("Missing provider")?;
    ensure!(
        rows.next().is_none()
            && row["builtIn"] != true
            && row["kind"] != "subscription"
            && row.get("subscription").is_none(),
        "Ambiguous or official provider"
    );
    resolve_row(&effective_provider(row), agent, target, search)
}

fn resolve_row(row: &Value, agent: &str, target: &AgentTarget, search: bool) -> Result<AgentRoute> {
    let chat = chat_fallback(row, agent).filter(|_| !search);
    let fallback = upstream_fallback(row,agent).filter(|_| !search);
    let catalog = chat.or(fallback).unwrap_or(&row["agentCatalogs"][agent]);
    let metadata = claude_metadata(row, agent, &target.source).filter(|_| !search);
    ensure!(
        search || chat.is_some() || fallback.is_some() || metadata.is_some() || catalog["protocol"] == protocol(agent)?,
        "Provider protocol not confirmed"
    );
    let search_info = search.then(|| search_catalog(row, agent)).flatten();
    let models = if search {
        &search_info.as_ref().context("No compatible search model")?["models"]
    } else {
        metadata.unwrap_or(&catalog["models"])
    };
    let capacity = if search_info.as_ref().is_some_and(|info|info["service"]==true) {
        ensure!(target.model=="web-search", "Invalid search service target");
        8192 // query_text byte limit; not displayed as a model context window
    } else {models
        .as_array()
        .and_then(|models| models.iter().find(|m| m["id"] == target.model && is_chat_model(m)))
        .and_then(|m| m["contextWindow"].as_u64())
        .filter(|n| *n > 0)
        .context("Model or context limit not confirmed")?};
    let endpoint = row["endpoint"].as_str().context("No endpoint")?;
    let selected = match search_info.as_ref().unwrap_or(catalog).get("endpoint") {
        Some(value) => {
            let raw = value.as_str().context("Invalid catalog endpoint")?;
            if search_info.is_none() {
                canonical_catalog_endpoint(endpoint, raw, catalog["protocol"].as_str())
            } else {
                raw
            }
        }
        None => endpoint,
    };
    scoped_endpoint(endpoint, selected)?;
    if search || chat.is_some() || fallback.is_some() {
        check_search_endpoint(selected)?;
    }
    let key = row["apiKey"]
        .as_str()
        .filter(|key| !key.is_empty() && key.bytes().all(|b| (0x21..=0x7e).contains(&b)))
        .context("Missing provider API key")?;
    Ok(AgentRoute {
        via_chat: chat.is_some(),
        upstream_protocol: fallback.and_then(|c|c["protocol"].as_str()).map(str::to_owned),
        thinking_switch: deepseek_model(selected,&target.model)
            || effort_options(row,agent,&target.model).is_some_and(|v|v.contains(&"enabled"))
            || row["modelMetadata"].as_array().and_then(|a|a.iter().find(|m|m["id"]==target.model))
                .and_then(thinking_types).is_some_and(|t|t.contains(&"disabled")),
        target: target.clone(),
        endpoint: selected.to_owned(),
        api_key: key.to_owned(),
        capacity,
        compaction: None,
        effort: None,
        context_window: None,
    })
}

pub(super) fn referenced(state: &Value, source: &str, id: &str) -> bool {
    if source == "claude-code" && (referenced(state, CODEX_SUBSCRIPTION, id) || referenced(state, ANTIGRAVITY_SUBSCRIPTION, id)) {
        return true;
    }
    state["agentSettings"]
        .as_object()
        .into_iter()
        .flat_map(|a| a.values())
        .any(|slots| {
            allocation::SLOTS
                .iter()
                .any(|slot| allocation::references(&slots[*slot], source, id))
                || ["default", "draft"].iter().any(|slot| {
                    ["target", "compaction"].iter().any(|key| {
                        let target = &slots[*slot][key];
                        target["source"] == source && target["providerId"] == id
                    })
                })
        })
}

impl ProviderConfigStore {
    pub fn codex_subscription_route(&self, target: &AgentTarget) -> Result<AgentRoute> {
        self.managed_subscription_route(target)
    }

    pub fn managed_subscription_route(&self, target: &AgentTarget) -> Result<AgentRoute> {
        subscription_route(&self.routing_state()?, target)
    }

    /// Resolve menu availability against a single settings revision. Never
    /// forward provider rows, subscription metadata or unvalidated URLs.
    pub fn agent_model_menu(&self, agent: &str, binding: &Value) -> Result<Value> {
        protocol(agent)?;
        let state = self.routing_state()?;
        let default = state["agentSettings"][agent]["default"]
            .as_object()
            .map(|_| public_choice(&state["agentSettings"][agent]["default"])["target"].take())
            .unwrap_or(Value::Null);
        let mut menu = json!({"revision":state["revision"].as_u64(),"default":default});
        let mut groups = Vec::new();
        for source in CLIS {
            for row in state["providers"][source].as_array().into_iter().flatten() {
                let Some(id) = row["id"].as_str() else {
                    continue;
                };
                let name = row["name"].as_str().unwrap_or(id);
                if source == "claude-code" && row["kind"] == "subscription" {
                    if let Some(directory) = managed_subscription_catalog(row, agent) {
                        let subscription_source = directory["cli"].as_str().unwrap();
                        let own_brand = row["subscription"]["provider"].as_str() == Some(agent);
                        let is_default =
                            default["source"] == subscription_source && default["providerId"] == id;
                        let is_current = binding["providerSource"] == subscription_source
                            && binding["providerConfigId"] == id;
                        if is_default {
                            menu["defaultName"] = json!(name);
                        }
                        if is_current {
                            menu["currentName"] = json!(name);
                        }
                        if !own_brand || is_default || is_current {
                            groups.push(json!({"source":subscription_source,"providerId":id,"name":name,"endpoint":"","models":directory["agentCatalogs"][agent]["models"]}));
                        }
                    }
                    continue;
                }
                let is_current = if agent == "claude-code" {
                    binding["providerConfigId"] == claude_reference(source, id)
                } else {
                    binding["providerConfigId"] == id
                        && (binding["providerSource"] == source
                            || (binding["providerSource"].is_null() && agent == source))
                };
                if is_current {
                    menu["currentName"] = json!(name);
                }
                if row["builtIn"] == true
                    || row["kind"] == "subscription"
                    || row.get("subscription").is_some()
                    || row.get("sharedProviderId").is_some()
                {
                    continue;
                }
                if default["providerId"] == id && default["source"] == source {
                    menu["defaultName"] = json!(name);
                }
                let mut models = Vec::new();
                let mut endpoint = None;
                let mut via_chat = false;
                let mut upstream_protocol = None;
                let effective = effective_provider(row);
                let row = effective.as_ref();
                let catalog = claude_metadata(row, agent, source)
                    .or_else(|| chat_fallback(row, agent).or_else(|| upstream_fallback(row, agent)).map(|cat| &cat["models"]))
                    .unwrap_or(&row["agentCatalogs"][agent]["models"]);
                let unique = state["providers"][source].as_array().unwrap().iter().filter(|p| p["id"] == id).count() == 1;
                for model in catalog.as_array().into_iter().flatten().filter(|m| is_chat_model(m)) {
                    let Some(model_id) = model["id"].as_str() else {
                        continue;
                    };
                    let target = AgentTarget {
                        source: source.into(),
                        provider_id: id.into(),
                        model: model_id.into(),
                    };
                    let route = (unique && !id.is_empty() && valid_model(model_id))
                        .then(|| resolve_row(row, agent, &target, false).ok()).flatten();
                    if let Some(valid) = &route {
                        endpoint = Some(valid.endpoint.clone());
                        via_chat = valid.via_chat;
                        upstream_protocol = valid.upstream_protocol.clone();
                    }
                    models.push(json!({"id":model_id,"contextWindow":route.map(|r|r.capacity)}));
                }
                if !models.is_empty() {
                    groups.push(json!({"source":source,"providerId":id,"name":name,"endpoint":endpoint,"models":models,"viaChat":via_chat,"upstreamProtocol":upstream_protocol}));
                }
            }
        }
        menu["groups"] = Value::Array(groups);
        Ok(menu)
    }

    /// Managed Claude roles may use an account instead of a catalog API key.
    /// Never construct an API route for these accounts.
    pub fn claude_switch_capacity(
        &self,
        revision: Option<u64>,
        target: &AgentTarget,
        active: &crate::provider_launch::ClaudeGatewayRole,
    ) -> Result<u64> {
        let state = self.routing_state()?;
        ensure!(
            revision.is_none_or(|r| state["revision"] == r),
            "Provider settings changed"
        );
        ensure!(
            active.provider_id() == claude_reference(&target.source, &target.provider_id)
                && active.catalog_model() == target.model,
            "Claude assignment changed"
        );
        let c = &active.connection;
        if c.subscription.is_some() || c.official_oauth.is_some() {
            ensure!(
                matches!(target.source.as_str(), "claude-code" | CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION) && c.api_key.is_empty(),
                "Invalid managed source"
            );
            let mut rows = state["providers"]["claude-code"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|row| row["id"] == target.provider_id);
            let row = rows.next().context("Missing account")?;
            ensure!(rows.next().is_none(), "Ambiguous account");
            if let Some(sub) = &c.subscription {
                if target.source != "claude-code" {
                    let directory = managed_subscription_catalog(row,"claude-code").context("Subscription unavailable")?;
                    ensure!(directory["cli"] == target.source,"Subscription provider changed");
                }
                ensure!(
                    c.official_oauth.is_none()
                        && sub.provider_id == target.provider_id
                        && sub.model.as_ref() == Some(&target.model)
                        && subscription_identity(row).is_some()
                        && row["subscription"]["provider"] == sub.provider
                        && active.matches_subscription(&row["subscription"])
                        && row["subscription"]["modelMetadata"]
                            .as_array()
                            .is_some_and(|ms| ms.iter().any(|m| m["id"] == target.model)),
                    "Subscription binding changed"
                );
            } else {
                ensure!(
                    target.provider_id == "anthropic-official"
                        && row["builtIn"] == true
                        && row["endpoint"]
                            .as_str()
                            .is_some_and(|s| s.trim_end_matches('/') == "https://api.anthropic.com")
                        && c.endpoint.as_str() == "https://api.anthropic.com/"
                        && row["apiKey"].as_str().is_none_or(|s| s.trim().is_empty()),
                    "Official binding changed"
                );
            }
            return active
                .context_window
                .filter(|n| *n > 0)
                .context("Unknown managed capacity");
        }
        let route = resolve(&state, "claude-code", target)?;
        ensure!(
            c.api_key == route.api_key
                && c.via_chat == route.via_chat
                && c.upstream_protocol == route.upstream_protocol
                && c.endpoint.as_str().trim_end_matches('/')
                    == route.endpoint.trim_end_matches('/'),
            "Claude API binding changed"
        );
        Ok(route.capacity)
    }

    /// Validate both routes against the one revision shown at confirmation.
    pub fn switch_routes(
        &self,
        agent: &str,
        revision: u64,
        original: &AgentTarget,
        requested: &AgentTarget,
    ) -> Result<(AgentRoute, AgentRoute)> {
        let state = self.routing_state()?;
        ensure!(
            state["revision"].as_u64() == Some(revision),
            "Provider settings changed"
        );
        Ok((
            resolve(&state, agent, original)?,
            resolve(&state, agent, requested)?,
        ))
    }

    pub fn resolve_agent(&self, agent: &str, target: &AgentTarget) -> Result<AgentRoute> {
        resolve(&self.routing_state()?, agent, target)
    }

    pub fn preview_agent_choice(&self, agent: &str, choice: &AgentChoice) -> Result<AgentRoute> {
        resolve_choice(&self.routing_state()?, agent, choice)
    }

    // Keep menu capability checks on one snapshot, and reuse launch validation.
    pub fn session_efforts(&self,agent:&str,saved:&Value) -> Result<Vec<String>> {
        let state=self.read()?;
        let Some(route) = agent_route(&state,agent,Some(saved))? else {return Ok(vec![])};
        let source=if route.is_managed_subscription() {"claude-code"} else {&route.target.source};
        let row=state["providers"][source].as_array().and_then(|rows|rows.iter().find(|r|r["id"]==route.target.provider_id)).context("Missing provider")?;
        Ok(effort_options(row,agent,&route.target.model).unwrap_or_default().into_iter().map(str::to_owned).collect())
    }

    /// Resolve the default concrete effort tier (`high` preferred) for a
    /// third-party route whose configured effort is unset.
    pub fn default_effort_for(&self, agent: &str, target: &AgentTarget) -> Result<Option<String>> {
        let state = self.read()?;
        let source = if matches!(target.source.as_str(), CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION) {
            "claude-code"
        } else {
            target.source.as_str()
        };
        let Some(row) = state["providers"][source]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == target.provider_id))
        else {
            return Ok(None);
        };
        let levels = effort_options(row, agent, &target.model).unwrap_or_default();
        Ok(default_concrete_effort(&levels).map(str::to_owned))
    }

    pub fn agent_default(&self, agent: &str) -> Result<Option<AgentRoute>> {
        self.agent_launch(agent, None)
    }

    /// Some(metadata) always means an existing card, including a legacy card.
    pub fn agent_launch(&self, agent: &str, binding: Option<&Value>) -> Result<Option<AgentRoute>> {
        agent_route(&self.routing_state()?, agent, binding)
    }

    pub fn save_agent_choice(
        &self,
        agent: &str,
        draft: bool,
        choice: Option<&AgentChoice>,
    ) -> Result<Value> {
        self.write_choice(agent, draft, choice, false)
    }

    /// A settings edit may persist a draft, commit it or discard only that tab.
    pub fn edit_agent_choice(
        &self,
        agent: &str,
        draft: bool,
        choice: Option<&AgentChoice>,
    ) -> Result<Value> {
        ensure!(
            agent != "claude-code" || choice.is_none(),
            "Use Claude model assignments"
        );
        self.write_choice(agent, draft, choice, true)
    }

    /// Edit only the explicitly confirmed protocol and models on this row.
    pub fn patch_agent_catalog(&self, input: &Value) -> Result<Value> {
        let source = input["cli"].as_str().context("Missing provider group")?;
        let id = input["id"].as_str().context("Missing provider ID")?;
        ensure!(
            CLIS.contains(&source)
                && input["agentCatalogs"]
                    .as_object()
                    .is_some_and(|v| v.len() == 1)
                && input.as_object().is_some_and(|v| v.len() == 4),
            "Invalid catalog edit"
        );
        self.mutate(|state| {
            ensure!(
                input["revision"].is_u64() && state["revision"] == input["revision"],
                "Provider settings changed"
            );
            let row = state["providers"][source]
                .as_array_mut()
                .and_then(|rows| rows.iter_mut().find(|r| r["id"] == id))
                .context("Missing provider")?;
            ensure!(
                row["kind"] != "subscription" && row.get("subscription").is_none(),
                "Official accounts cannot be shared"
            );
            update_catalogs(
                row.as_object_mut().context("Invalid provider")?,
                input,
                true,
            )?;
            for (agent, catalog) in input["agentCatalogs"].as_object().unwrap() {
                for (field, search) in [("models", false), ("searchModels", true)] {
                    if let Some(model) = catalog[field].as_array().and_then(|models| models.first())
                    {
                        resolve_catalog(
                            state,
                            agent,
                            &AgentTarget {
                                source: source.into(),
                                provider_id: id.into(),
                                model: model["id"].as_str().unwrap().into(),
                            },
                            search,
                        )?;
                    }
                }
            }
            validate_references(state, source, id, true)?;
            bump_revision(state);
            snapshot(state)
        })
    }

    fn write_choice(
        &self,
        agent: &str,
        draft: bool,
        choice: Option<&AgentChoice>,
        editor: bool,
    ) -> Result<Value> {
        protocol(agent)?;
        self.mutate(|state| {
            ensure!(
                allocation::SLOTS
                    .iter()
                    .all(|slot| state["agentSettings"][agent][*slot].is_null()),
                "Edit the existing allocation instead"
            );
            if let Some(choice) = choice {
                if native_primary(agent, choice) {
                    validate_native(state, choice)?;
                } else {
                    let route = resolve(state, agent, &choice.target)?;
                    ensure!(
                        choice
                            .context_window
                            .is_none_or(|n| n > 0 && n <= route.capacity)
                            && choice.compact_at.is_none_or(|n| (1..=100).contains(&n))
                            && choice.effort.as_deref().is_none_or(|s| matches!(
                                s,
                                "low" | "medium" | "high" | "xhigh" | "max" | "minimal" | "none" | "enabled"
                            )),
                        "Invalid agent preferences"
                    );
                    if editor || !draft || choice.compaction.is_some() {
                        resolve_choice(state, agent, choice)?;
                    }
                }
            }
            let settings = state
                .as_object_mut()
                .unwrap()
                .entry("agentSettings")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("Invalid agent settings")?;
            let slots = settings
                .entry(agent)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("Invalid agent preferences")?;
            if editor && !draft {
                slots.shift_remove("draft");
            }
            let slot = if draft { "draft" } else { "default" };
            if let Some(choice) = choice {
                let saved = slots
                    .entry(slot)
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .context("Invalid agent choice")?;
                if agent == "antigravity" {
                    // A previously saved manual-only destination is not consent to automatic delivery.
                    saved.shift_remove("autoCompaction");
                    if !draft && choice.compaction.is_some() {
                        saved.insert("autoCompaction".into(), Value::Bool(true));
                    }
                }
                let incoming = serde_json::to_value(choice)?;
                for field in [
                    "effort",
                    "contextWindow",
                    "compactionEffort",
                    "compactAt",
                    "compaction",
                ] {
                    saved.shift_remove(field);
                }
                copy_present(
                    saved,
                    &incoming,
                    &[
                        "effort",
                        "contextWindow",
                        "compactionEffort",
                        "compactAt",
                        "compaction",
                    ],
                );
                let target = saved
                    .entry("target")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .context("Invalid saved target")?;
                copy_present(
                    target,
                    &incoming["target"],
                    &["source", "providerId", "model"],
                );
            } else {
                slots.shift_remove(slot);
            }
            bump_revision(state);
            snapshot(state)
        })
    }
}

const AGENTS: [&str; 4] = ["claude-code", "antigravity", "codex", "dsh"];

fn public_choice(value: &Value) -> Value {
    let mut result = Map::new();
    copy_present(
        &mut result,
        value,
        &["effort", "contextWindow", "compactionEffort", "compactAt"],
    );
    let mut target = Map::new();
    copy_present(
        &mut target,
        &value["target"],
        &["source", "providerId", "model"],
    );
    result.insert("target".into(), Value::Object(target));
    if !value["compaction"].is_null() {
        let mut summary = Map::new();
        copy_present(
            &mut summary,
            &value["compaction"],
            &["source", "providerId", "model"],
        );
        result.insert("compaction".into(), Value::Object(summary));
    }
    Value::Object(result)
}

pub(super) fn public_settings(settings: &Value) -> Value {
    let mut result = json!({});
    if settings["antigravity"]["default"]["autoCompaction"] == true {
        result["antigravity"]["autoCompaction"] = Value::Bool(true);
    }
    for agent in AGENTS {
        for slot in allocation::SLOTS {
            if let Some(value) = allocation::public(&settings[agent][slot]) {
                result[agent][slot] = value;
            }
        }
        for slot in ["default", "draft"] {
            if settings[agent][slot].is_object() {
                result[agent][slot] = public_choice(&settings[agent][slot]);
            }
        }
    }
    result
}

pub(super) fn public_catalogs(catalogs: &Value) -> Value {
    let mut result = json!({});
    for agent in AGENTS {
        let catalog = &catalogs[agent];
        if !catalog["models"].is_array() {
            continue;
        }
        result[agent] = json!({"protocol":catalog["protocol"].as_str()});
        for field in ["models", "searchModels"] {
            if let Some(models) = catalog[field].as_array() {
                result[agent][field]=Value::Array(models.iter().filter(|m| field == "searchModels" || is_chat_model(m)).map(|m|{
                    let mut item=json!({"id":m["id"].as_str(),"contextWindow":m["contextWindow"].as_u64()});
                    if let Some(levels)=declared_efforts(m) {item["supportedEfforts"]=json!(levels);}
                    item
                }).collect());
            }
        }
        for field in ["endpoint", "searchEndpoint"] {
            if let Some(endpoint) = catalog[field].as_str().filter(|s| safe_endpoint(s).is_ok()) {
                result[agent][field] = json!(endpoint);
            }
        }
    }
    result
}

pub(super) fn validate_references(
    state: &Value,
    source: &str,
    id: &str,
    same_endpoint: bool,
) -> Result<()> {
    if source == "claude-code" {
        for alias in [CODEX_SUBSCRIPTION, ANTIGRAVITY_SUBSCRIPTION] {
            if referenced(state, alias, id) {
                validate_references(state, alias, id, same_endpoint)?;
            }
        }
    }
    if matches!(source, "codex" | "antigravity" | "dsh")
        && state["activeProviderIds"]["claude-code"] == claude_reference(source, id)
    {
        let active = state["providers"][source]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == id))
            .context("Missing shared Claude provider")?;
        ensure!(
            same_endpoint
                && (chat_fallback(&effective_provider(active), "claude-code").is_some()
                    || (active["agentCatalogs"]["claude-code"].is_null()
                        && upstream_fallback(&effective_provider(active), "claude-code").is_some())
                    || active["agentCatalogs"]["claude-code"]["models"]
                        .as_array()
                        .is_some_and(|m| !m.is_empty())),
            "Provider is active in Claude assignments"
        );
    }
    if !referenced(state, source, id) {
        return Ok(());
    }
    ensure!(
        same_endpoint,
        "Provider address is referenced by agent settings"
    );
    for agent in AGENTS {
        for slot in allocation::SLOTS {
            let value = &state["agentSettings"][agent][slot];
            if allocation::references(value, source, id) {
                allocation::validate(state, agent, value)?;
            }
        }
        for slot in ["default", "draft"] {
            let value = &state["agentSettings"][agent][slot];
            if ["target", "compaction"]
                .iter()
                .any(|key| value[key]["source"] == source && value[key]["providerId"] == id)
            {
                let choice: AgentChoice = serde_json::from_value(public_choice(value))
                    .ok()
                    .context("Invalid agent reference")?;
                if native_primary(agent, &choice) {
                    validate_native(state, &choice)?;
                    continue;
                }
                let route = resolve(state, agent, &choice.target)?;
                if choice.compaction.is_some() {
                    resolve_choice(state, agent, &choice)?;
                }
                ensure!(
                    choice.context_window.is_none_or(|n| n <= route.capacity),
                    "Saved context exceeds model capacity"
                );
            }
        }
    }
    Ok(())
}

// Only levels observed in gateway generationConfig, not the subscription catalog.
pub fn antigravity_efforts(model: &str) -> &'static [&'static str] {
    match model {
        "gemini-4-neon"
        | "gemini-4-carbon"
        | "gemini-4-argon"
        | "gemini-4-hydrogen"
        | "gemini-4-flash"
        | "gemini-3.1-pro-preview" => &["low", "medium", "high"],
        _ => &[],
    }
}

pub const CHAT_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
pub const CODEX_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh"];

fn validate_launch(agent: &str, choice: &AgentChoice, capacity: u64, via_chat: bool) -> Result<()> {
    ensure!(
        choice.compact_at.is_none(),
        "A compression threshold cannot select a compression model"
    );
    if agent == "antigravity" && (choice.context_window.is_some() || choice.compaction.is_some()) {
        ensure!(
            ProviderConfigStore::AGY_MANAGED,
            "Card-local Antigravity settings require verified platform support"
        );
    }
    if let Some(n) = choice.context_window {
        ensure!(
            (agent != "antigravity"
                || n == capacity
                || matches!(n, 128_000 | 256_000 | 512_000 | 1_000_000))
                && n > 0
                && n <= capacity
                && i64::try_from(n).is_ok(),
            "Unsupported context window"
        );
    }
    if let Some(level) = choice.effort.as_deref() {
        let supported = match agent {
            "codex" if !via_chat => crate::dispatch_roles::CODEX_NATIVE_EFFORTS.contains(&level),
            "antigravity" if !via_chat => antigravity_efforts(&choice.target.model).contains(&level),
            "claude-code"|"codex"|"antigravity"|"dsh"=> EFFORTS.contains(&level) && level!="follow",
            _=>false,
        };
        ensure!(supported, "Unsupported agent reasoning effort");
    }
    Ok(())
}

impl AgentRoute {
    pub fn is_managed_subscription(&self) -> bool { self.subscription_prefix().is_some() }
    pub fn subscription_prefix(&self) -> Option<&'static str> { match self.target.source.as_str() { CODEX_SUBSCRIPTION => Some("matou-chatgpt/"), ANTIGRAVITY_SUBSCRIPTION => Some("matou-antigravity/"), _ => None } }
    pub fn needs_adapter(&self) -> bool { self.via_chat || self.upstream_protocol.is_some() }
    pub fn is_codex_subscription(&self) -> bool {
        self.target.source == CODEX_SUBSCRIPTION
    }

    pub fn endpoint_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let identity = self.upstream_protocol.as_ref().map(|p| format!("{}\0{p}",self.endpoint));
        format!("{:x}", Sha256::digest(identity.as_deref().unwrap_or(&self.endpoint).as_bytes()))
    }

    pub fn binding(&self) -> Value {
        let mut binding = json!({"providerSource":self.target.source,"providerConfigId":self.target.provider_id,
            "agentEndpointHash":self.endpoint_hash(),"model":self.target.model,
            "agentEffort":self.effort,"agentContextWindow":self.context_window});
        if self.via_chat {
            binding["agentViaChat"] = json!(true);
        }
        if let Some(summary) = &self.compaction {
            if summary.via_chat {
                binding["agentCompactionViaChat"] = json!(true);
            }
            binding["agentCompaction"] = json!(summary.target);
            if let Some(level) = &summary.effort {
                binding["agentCompactionEffort"] = json!(level);
            }
            binding["agentCompactionHash"] = json!(summary.endpoint_hash());
        }
        binding
    }
}

pub(crate) fn agent_route(
    state: &Value,
    agent: &str,
    binding: Option<&Value>,
) -> Result<Option<AgentRoute>> {
    protocol(agent)?;
    let choice = if let Some(saved) = binding {
        if saved.get("providerSource").is_none() && saved.get("agentEndpointHash").is_none() {
            ensure!(
                saved.get("agentCompaction").is_none()
                    && saved.get("agentCompactionHash").is_none()
                    && saved["agentViaChat"].is_null()
                    && saved["agentCompactionViaChat"].is_null()
                    && saved["agentWebSearch"].is_null()
                    && saved["agentWebSearchHash"].is_null()
                    && saved["agentWebSearchEffort"].is_null(),
                "Incomplete saved primary route"
            );
            return Ok(None);
        }
        serde_json::from_value::<AgentChoice>(json!({
            "target":{"source":saved["providerSource"],"providerId":saved["providerConfigId"],"model":saved["model"]},
            "effort":saved["agentEffort"],"contextWindow":saved["agentContextWindow"],"compaction":saved["agentCompaction"],"compactionEffort":saved["agentCompactionEffort"]
        })).ok().context("Incomplete saved agent binding")?
    } else {
        let value = &state["agentSettings"][agent]["default"];
        if value.is_null() {
            return Ok(None);
        }
        serde_json::from_value(public_choice(value))
            .ok()
            .context("Invalid agent default")?
    };
    if binding.is_none() && native_primary(agent, &choice) {
        validate_native(state, &choice)?;
        return Ok(None);
    }
    let route = resolve_choice(state, agent, &choice)?;
    if let Some(saved) = binding {
        ensure!(
            saved["agentCompactionHash"]
                == json!(route.compaction.as_ref().map(|r| r.endpoint_hash()))
                && (saved["agentCompactionViaChat"] == true)
                    == route.compaction.as_ref().is_some_and(|r| r.via_chat),
            "Saved compaction address changed"
        );
        ensure!(
            saved["agentEndpointHash"] == route.endpoint_hash()
                && (saved["agentViaChat"] == true) == route.via_chat,
            "Saved provider address changed"
        );
    }
    Ok(Some(route))
}

pub fn codex_compaction_endpoint(endpoint: &str) -> bool {
    let Ok(url) = url::Url::parse(endpoint) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.');
    url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https"
            || url.scheme() == "http" && matches!(host, "127.0.0.1" | "[::1]"))
        && !["openai.com", "chatgpt.com"]
            .iter()
            .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

// Main and summary can use different transports and model declarations.
// A saved legacy choice is readable; it is never used to populate a menu.
fn resolved_effort(state: &Value, agent: &str, route: &AgentRoute, level: &str) -> Result<String> {
    let target=&route.target;
    let storage = if route.is_managed_subscription() { "claude-code" } else { &target.source };
    let row=state["providers"][storage].as_array()
        .and_then(|rows|rows.iter().find(|r|r["id"]==target.provider_id))
        .context("Missing provider for reasoning level")?;
    let canonical=canonical_effort(&route.endpoint,&target.model,level);
    let allowed=match effort_options(row,agent,&target.model) {
        Some(options)=>options.contains(&canonical),
        None=>match agent {
            "antigravity"=>antigravity_efforts(&target.model).contains(&level),
            "dsh"=>matches!(level,"low"|"medium"|"high"),
            "codex"=>CODEX_EFFORTS.contains(&level),
            _=>CHAT_EFFORTS.contains(&level),
        },
    };
    ensure!(allowed,"Unsupported reasoning effort for the selected model");
    Ok(canonical.to_owned())
}

fn resolve_choice(state: &Value, agent: &str, choice: &AgentChoice) -> Result<AgentRoute> {
    let mut route = resolve(state, agent, &choice.target)?;
    validate_launch(agent, choice, route.capacity, route.needs_adapter() || route.is_managed_subscription())?;
    route.effort = choice.effort.as_deref()
        .map(|level|resolved_effort(state,agent,&route,level)).transpose()?;
    if let Some(target) = &choice.compaction {
        ensure!(
            matches!(agent, "dsh" | "antigravity" | "codex"),
            "Separate compaction model unsupported"
        );
        let mut summary = resolve(state, agent, target)?;
        if agent == "codex" {
            ensure!(
                (route.is_managed_subscription() || codex_compaction_endpoint(&route.endpoint))
                    && (summary.is_managed_subscription()
                        || codex_compaction_endpoint(&summary.endpoint)),
                "Separate Codex compaction requires managed primary and summary destinations"
            );
        }
        if let Some(level) = &choice.compaction_effort {
            ensure!(agent!="dsh", "Unsupported compaction effort");
            summary.effort=Some(resolved_effort(state,agent,&summary,level)?);
        }
        route.compaction = Some(Box::new(summary));
    } else {
        ensure!(
            choice.compaction_effort.is_none(),
            "Choose a compaction model first"
        );
    }
    route.context_window = choice.context_window;
    Ok(route)
}

// Claude's existing role/search/compaction selectors accept a single provider
// identifier. Project a stable, group-qualified reference in memory only.

pub fn claude_reference(source: &str, id: &str) -> String {
    if matches!(source,"claude-code" | CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION) {
        return id.to_owned();
    }
    use sha2::{Digest, Sha256};
    format!(
        "matou-shared-{:x}",
        Sha256::digest(format!("{source}\0{id}"))
    )
}

// Only launch sees the Claude-specific path. In the editable snapshot the
// original row must retain its base address for all other adapters.
pub(crate) fn project_claude(state: &mut Value) -> Result<()> {
    project_claude_catalog(state)?;
    for row in state["providers"]["claude-code"]
        .as_array_mut()
        .into_iter()
        .flatten()
    {
        let catalog = if row["viaChat"] == true || row["upstreamProtocol"].is_string() {
            let effective = effective_provider(row);
            let Some(cat) = chat_fallback(&effective, "claude-code")
                .or_else(|| upstream_fallback(&effective, "claude-code")) else { continue };
            cat.clone()
        } else {
            row["agentCatalogs"]["claude-code"].clone()
        };
        if !matches!(catalog["protocol"].as_str(), Some("anthropic-messages" | "gemini" | "openai-responses" | "openai-completions"))
            || row["builtIn"] == true
            || row["kind"] == "subscription"
            || row.get("subscription").is_some()
            || !catalog["models"].as_array().is_some_and(|a| !a.is_empty())
        {
            continue;
        }
        if let Some(endpoint) = catalog.get("endpoint") {
            let raw_endpoint = endpoint
                .as_str()
                .context("Invalid Claude catalog endpoint")?;
            let base_endpoint = row["endpoint"]
                .as_str()
                .context("Missing provider endpoint")?;
            let healed = canonical_catalog_endpoint(
                base_endpoint,
                raw_endpoint,
                catalog["protocol"].as_str(),
            )
            .to_owned();
            scoped_endpoint(base_endpoint, &healed)?;
            row["endpoint"] = json!(healed);
        }
    }
    Ok(())
}

pub(super) fn project_claude_catalog(state: &mut Value) -> Result<()> {
    let mut additions = Vec::new();
    for row in state["providers"]["codex"].as_array().into_iter().flatten() {
        let source = "codex";
        let effective = effective_provider(row);
        let row = effective.as_ref();
        let catalog =
            chat_fallback(row, "claude-code").or_else(|| upstream_fallback(row,"claude-code")).unwrap_or(&row["agentCatalogs"]["claude-code"]);
        let Some(models) = catalog["models"].as_array().filter(|m| !m.is_empty()) else {
            continue;
        };
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let Some(model) = models.iter().find(|model| is_chat_model(model) && model["contextWindow"].as_u64().is_some_and(|n| n > 0)) else { continue };
        let target = AgentTarget {
            source: source.into(),
            provider_id: id.into(),
            model: model["id"].as_str().unwrap_or_default().into(),
        };
        let Ok(route) = resolve(state, "claude-code", &target) else {
            continue;
        };
        let reference = claude_reference(source, id);
        let mut models = public_catalogs(&row["agentCatalogs"])
            [match catalog["protocol"].as_str() {
                Some("openai-completions") => "dsh",
                Some("openai-responses") => "codex",
                Some("gemini") => "antigravity",
                _ => "claude-code",
            }]["models"].clone();
        // The Claude projection otherwise loses model-specific declarations
        // when a shared Chat catalog only contains IDs and context windows.
        for model in models.as_array_mut().into_iter().flatten() {
            if let Some(raw)=row["modelMetadata"].as_array().and_then(|list|list.iter().find(|item|item["id"]==model["id"])) {
                if model.get("supportedEfforts").is_none() && let Some(levels)=declared_efforts(raw) {
                    model["supportedEfforts"]=json!(levels);
                }
                if let Some(types)=thinking_types(raw) {model["thinkingTypes"]=json!(types);}
            }
        }
        additions.push(json!({"cli":"claude-code","id":reference,"sharedProviderId":id,"name":row["name"],
            "endpoint":route.endpoint,"apiKey":route.api_key,"model":route.target.model,"modelMetadata":models,"viaChat":route.via_chat,"upstreamProtocol":route.upstream_protocol}));
    }
    let Some(rows) = state["providers"]["claude-code"].as_array_mut() else {
        return Ok(());
    };
    for row in rows.iter_mut() {
        let effective = effective_provider(row);
        if let Some(cat) = chat_fallback(&effective, "claude-code")
            .or_else(|| upstream_fallback(&effective, "claude-code"))
        {
            let catalog = cat.clone();
            drop(effective);
            row["viaChat"] = json!(catalog["protocol"] == "openai-completions");
            if row["viaChat"] != true {
                row["upstreamProtocol"] = catalog["protocol"].clone();
            }
            row["modelMetadata"] = models::normalize_metadata(&catalog["models"]).unwrap_or_else(|| json!([]));
            continue;
        }
        if row["agentCatalogs"]["claude-code"]["protocol"] != "anthropic-messages"
            || row["builtIn"] == true
            || row["kind"] == "subscription"
        {
            continue;
        }
        let models = public_catalogs(&row["agentCatalogs"]);
        for model in models["claude-code"]["models"]
            .as_array()
            .into_iter()
            .flatten()
        {
            if row["modelMetadata"].is_null() {
                row["modelMetadata"] = json!([]);
            }
            let list = row["modelMetadata"]
                .as_array_mut()
                .context("Invalid Claude model catalog")?;
            if let Some(existing) = list.iter_mut().find(|m| m["id"] == model["id"]) {
                existing["contextWindow"] = model["contextWindow"].clone();
                if let Some(levels)=model.get("supportedEfforts"){existing["supportedEfforts"]=levels.clone();}
            } else {
                list.push(model.clone());
            }
        }
    }
    for addition in additions {
        ensure!(
            !rows.iter().any(|r| r["id"] == addition["id"]),
            "Ambiguous shared Claude provider"
        );
        rows.push(addition);
    }
    Ok(())
}

/// Cordis replaces an entire config. Only a unique, active literal plugin may
/// receive an override. Preset-owned implementations require a separate adapter.
pub fn dsh_summary_config(
    dump: &str,
    main_provider: &str,
    main_model: &str,
    window: u64,
    summary_provider: &str,
    summary_model: &str,
    summary_window: u64,
) -> Result<Value> {
    let mut lines = dump.lines();
    let mut found = None;
    while let Some(line) = lines.next() {
        if line != "- id: compaction-basic" {
            continue;
        }
        ensure!(found.is_none(), "Multiple DSH compaction plugins");
        let section = std::iter::once(line)
            .chain(lines.clone().take_while(|s| !s.starts_with("- ")))
            .collect::<Vec<_>>()
            .join("\n");
        ensure!(
            !section.contains("!!") && !section.contains("<<:"),
            "Dynamic DSH compaction config is unsupported"
        );
        let entries: Vec<Value> = serde_yaml_ng::from_str(&section)
            .ok()
            .context("DSH compaction requires a literal configuration")?;
        let entry = &entries[0];
        ensure!(
            entry["name"] == "@deepseek-ai/dsh-compaction-basic"
                && entry.get("disabled").is_none_or(|v| v == false),
            "DSH compaction-basic is disabled or controlled by an isolated preset"
        );
        found = Some(entry.get("config").cloned().unwrap_or_else(|| json!({})));
    }
    let mut config = found.context("DSH compaction-basic is missing")?;
    ensure!(config.is_object(), "Invalid DSH compaction configuration");
    ensure!(
        dump.matches("@deepseek-ai/dsh-compaction-basic").count() == 1
            && !dump.contains("@deepseek-ai/dsh-agent-preset"),
        "DSH compaction owner is ambiguous or controlled by an isolated preset"
    );
    let mut active = &Value::Null;
    if let Some(policies) = config.get("modelPolicies") {
        for policy in policies.as_array().context("Invalid DSH model policies")? {
            if policy["provider"] == main_provider && policy["model"] == main_model {
                ensure!(
                    active.is_null()
                        && policy.get("summarizationProvider").is_none()
                        && policy.get("summarizationModel").is_none(),
                    "The primary model has a conflicting DSH compaction policy"
                );
                active = policy;
            }
        }
    }
    let headroom = active
        .get("headroomTokens")
        .or_else(|| config.get("headroomTokens"))
        .map_or(Some(65536), Value::as_u64)
        .context("Invalid DSH headroom")?;
    let output = active
        .get("maxTokens")
        .or_else(|| config.get("maxTokens"))
        .map_or(Some(headroom), Value::as_u64)
        .context("Invalid DSH summary limit")?;
    ensure!(
        window > headroom && summary_window > output,
        "Insufficient DSH context for compaction"
    );
    config["summarizationProvider"] = json!(summary_provider);
    config["summarizationModel"] = json!(summary_model);
    Ok(config)
}

/// Compare the fully resolved CLI configuration, not just patch text. Never
/// include a dump, a provider row or a YAML parse error in a public diagnostic.
pub fn verify_dsh_summary_patch(patch: &str, dump: &str) -> Result<()> {
    ensure!(
        !dump.contains("@deepseek-ai/dsh-agent-preset"),
        "DSH preset owns compaction. Keep native compaction for this profile."
    );
    ensure!(
        dump.matches("@deepseek-ai/dsh-compaction-basic").count() == 1,
        "Cannot confirm a unique DSH compaction plugin"
    );
    verify_dsh_models(patch, dump)
}

pub fn verify_dsh_models(patch: &str, dump: &str) -> Result<()> {
    let expected: Vec<Value> = serde_yaml_ng::from_str(patch)
        .ok()
        .context("Invalid model patch")?;
    for entry in expected {
        let id = entry["id"].as_str().context("Missing DSH plugin ID")?;
        let key = format!("- id: {id}");
        let mut lines = dump.lines();
        ensure!(
            dump.lines().filter(|line| *line == key).count() == 1 && lines.any(|line| line == key),
            "DSH model plugin unavailable or ambiguous"
        );
        let section = std::iter::once(key.as_str())
            .chain(lines.take_while(|line| !line.starts_with("- ")))
            .collect::<Vec<_>>()
            .join("\n");
        let rows: Vec<Value> = serde_yaml_ng::from_str(&section)
            .ok()
            .context("Cannot confirm active DSH model configuration")?;
        let row = &rows[0];
        ensure!(
            row["name"] == format!("@deepseek-ai/dsh-{id}")
                && row.get("disabled").is_none_or(|v| v == false)
                && row["config"] == entry["config"],
            "DSH did not adopt the requested model configuration"
        );
    }
    Ok(())
}

// A native preference deliberately has no model, account or transport identity.
// Only a verified statusline can establish these on a running card.
fn native_primary(agent: &str, c: &AgentChoice) -> bool {
    agent == "antigravity" && c.target.source == "agy-native"
}
fn validate_native(state: &Value, c: &AgentChoice) -> Result<()> {
    ensure!(
        c.target.model.is_empty()
            && c.target.provider_id.is_empty()
            && c.context_window.is_none()
            && c.effort.is_none()
            && c.compact_at.is_none(),
        "Invalid native assignment"
    );
    if let Some(target) = &c.compaction {
        let summary=resolve(state,"antigravity",target)?;
        ensure!(ProviderConfigStore::AGY_MANAGED,"Unsupported summary model");
        if let Some(level)=&c.compaction_effort { resolved_effort(state,"antigravity",&summary,level)?; }
    } else {
        ensure!(c.compaction_effort.is_none(), "Missing summary model");
    }
    Ok(())
}

impl ProviderConfigStore {
    pub fn agy_auto_compaction(&self, target: &AgentTarget) -> Result<bool> {
        let state = self.read()?;
        let saved = &state["agentSettings"]["antigravity"]["default"];
        Ok(saved["autoCompaction"] == true && saved["compaction"] == json!(target))
    }

    pub fn agy_summary(&self, saved: Option<&Value>) -> Result<Option<AgentRoute>> {
        let state = self.routing_state()?;
        let (target, level) = if let Some(meta) = saved {
            (&meta["agentCompaction"], &meta["agentCompactionEffort"])
        } else {
            let c = &state["agentSettings"]["antigravity"]["default"];
            (&c["compaction"], &c["compactionEffort"])
        };
        if target.is_null() {
            return Ok(None);
        }
        let mut route = resolve(
            &state,
            "antigravity",
            &serde_json::from_value(target.clone())?,
        )?;
        if let Some(meta) = saved {
            ensure!(
                meta["agentCompactionHash"] == route.endpoint_hash()
                    && (meta["agentCompactionViaChat"] == true) == route.via_chat,
                "Summary destination changed"
            );
        }
        if !level.is_null() {
            let e = level.as_str().context("Invalid summary effort")?;
            route.effort=Some(resolved_effort(&state,"antigravity",&route,e)?);
        }
        Ok(Some(route))
    }
}

#[cfg(test)]
mod unified_catalog_tests {
    use super::*;
    #[test]
    fn managed_accounts_offer_verified_models_to_every_agent() {
        for provider in ["codex","antigravity"] {
            let row = json!({"id":"account","kind":"subscription","subscription":{"provider":provider,"account":{"status":"ready"},"modelMetadata":[{"id":"chat-model","contextWindow":128000},{"id":"embedding-large","contextWindow":1000}]}});
            for agent in ["claude-code","antigravity","codex","dsh"] {
                let cat = managed_subscription_catalog(&row,agent).unwrap();
                assert_eq!(cat["agentCatalogs"][agent]["protocol"],protocol(agent).unwrap());
                assert_eq!(cat["agentCatalogs"][agent]["models"].as_array().unwrap().len(),1);
            }
            let mut unavailable = row.clone();
            unavailable["subscription"]["account"]["status"] = json!("expired");
            assert!(managed_subscription_catalog(&unavailable,"dsh").is_none());
            unavailable = row.clone();
            unavailable["builtIn"] = json!(true);
            assert!(managed_subscription_catalog(&unavailable,"codex").is_none());
        }
    }
    #[test]
    fn non_chat_types_and_names_are_excluded() {
        for model in [json!({"id":"chat","type":"decision"}),json!({"id":"chat","type":"embedding"}),json!({"id":"gpt-image-1"}),json!({"id":"audio-tts"}),json!({"id":"whisper-1"})] { assert!(!is_chat_model(&model)); }
        assert!(is_chat_model(&json!({"id":"chat","type":"chat"})));
    }

    #[test]
    fn legacy_decision_models_stay_out_of_shared_chat_directories() {
        let row = json!({
            "cli": "claude-code",
            "endpoint": "https://opencode.ai/inference/go/anthropic",
            "modelMetadata": [
                {"id":"gemini-decision-1", "contextWindow":262144},
                {"id":"gpt-6-luna-decision", "contextWindow":1050000},
                {"id":"gpt-6-luna", "contextWindow":1050000}
            ]
        });
        let directory = effective_provider(&row);
        assert_eq!(
            directory["agentCatalogs"]["dsh"]["models"],
            json!([{"id":"gpt-6-luna", "contextWindow":1050000}])
        );
        assert!(!is_chat_model(&json!({"id":"vendor/Model-Decision-2"})));
        assert!(is_chat_model(&json!({"id":"chat-decisionmaking"})));
    }
    #[test]
    fn single_messages_catalog_is_shared_without_search() {
        let row = json!({"cli":"claude-code","endpoint":"https://example.com/anthropic","apiKey":"test","modelMetadata":[{"id":"chat","contextWindow":10000}]});
        let row = effective_provider(&row);
        for agent in ["antigravity","codex","dsh"] {
            let target = AgentTarget{source:"claude-code".into(),provider_id:"custom".into(),model:"chat".into()};
            let route = resolve_row(&row,agent,&target,false).unwrap();
            assert_eq!(route.upstream_protocol.as_deref(),Some("anthropic-messages"));
            assert!(route.needs_adapter());
            assert!(search_catalog(&row,agent).is_none());
        }
    }
    #[test]
    fn owning_editor_and_explicit_single_transport_are_not_confused() {
        let mut row = json!({"cli":"claude-code","endpoint":"https://api.anthropic.com/v1",
            "modelMetadata":[{"id":"model","contextWindow":128000}]});
        let native = effective_provider(&row);
        assert_eq!(native["agentCatalogs"]["claude-code"]["protocol"], "anthropic-messages");
        assert!(chat_fallback(&native, "claude-code").is_none());
        row["endpoint"] = json!("https://example.com/custom");
        for agent in ["antigravity", "dsh"] {
            row["agentCatalogs"] = json!({agent:{"protocol":protocol(agent).unwrap(),"models":row["modelMetadata"]}});
            let catalog = chat_fallback(&row, "claude-code").or_else(|| upstream_fallback(&row,"claude-code")).unwrap();
            assert_eq!(catalog["protocol"],protocol(agent).unwrap());
        }
    }

    #[test]
    fn opencode_saved_metadata_derives_chat_sibling() {
        let row = json!({"cli":"claude-code","endpoint":"https://opencode.ai/inference/go/anthropic","modelMetadata":[{"id":"chat","contextWindow":10000},{"id":"judge","type":"decision","contextWindow":10000}]});
        let row = effective_provider(&row);
        assert_eq!(row["agentCatalogs"]["dsh"]["endpoint"],"https://opencode.ai/inference/go/v1");
        assert_eq!(row["agentCatalogs"]["dsh"]["models"].as_array().unwrap().len(),1);
    }

    #[test]
    fn deepseek_anthropic_catalog_self_heals_root_catalog_endpoint() {
        let mut state = json!({
            "providers": {
                "claude-code": [{
                    "id": "ds-direct",
                    "cli": "claude-code",
                    "name": "DeepSeek Enterprise",
                    "endpoint": "https://api.deepseek.com/anthropic",
                    "apiKey": "sk-test",
                    "model": "deepseek-flash",
                    "modelMetadata": [{"id": "deepseek-flash", "contextWindow": 1048576}],
                    "agentCatalogs": {
                        "claude-code": {
                            "protocol": "anthropic-messages",
                            "endpoint": "https://api.deepseek.com/",
                            "models": [{"id": "deepseek-flash", "contextWindow": 1048576}]
                        }
                    }
                }]
            }
        });
        let target = AgentTarget {
            source: "claude-code".into(),
            provider_id: "ds-direct".into(),
            model: "deepseek-flash".into(),
        };
        let route = resolve(&state, "claude-code", &target).unwrap();
        assert_eq!(route.endpoint, "https://api.deepseek.com/anthropic");
        project_claude(&mut state).unwrap();
        assert_eq!(
            state["providers"]["claude-code"][0]["endpoint"],
            "https://api.deepseek.com/anthropic"
        );
    }
}
