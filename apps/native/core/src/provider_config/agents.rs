//! Agent choices reference a single existing provider row. Only the launch
//! resolver reads its key. Official accounts never participate in this lookup.
use super::*;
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
        let models = catalog["models"]
            .as_array()
            .context("Missing agent models")?;
        let mut ids = std::collections::HashSet::new();
        for model in models {
            let id = model["id"].as_str().context("Missing agent model ID")?;
            ensure!(
                valid_model(id)
                    && ids.insert(id)
                    && model["contextWindow"].as_u64().is_some_and(|n| n > 0)
                    && model.as_object().is_some_and(|m| m.len() == 2),
                "Invalid agent model"
            );
        }
        let entry = saved
            .entry(agent)
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .context("Invalid agent catalog")?;
        entry.insert("protocol".into(), catalog["protocol"].clone());
        let mut updated = Vec::new();
        for model in models {
            let mut item = entry
                .get("models")
                .and_then(Value::as_array)
                .and_then(|list| list.iter().find(|m| m["id"] == model["id"]))
                .cloned()
                .unwrap_or_else(|| json!({}));
            item["id"] = model["id"].clone();
            item["contextWindow"] = model["contextWindow"].clone();
            updated.push(item);
        }
        entry.insert("models".into(), Value::Array(updated));
    }
    Ok(())
}

fn resolve(state: &Value, agent: &str, target: &AgentTarget) -> Result<AgentRoute> {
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
    let catalog = &row["agentCatalogs"][agent];
    ensure!(
        catalog["protocol"] == protocol(agent)?,
        "Provider protocol not confirmed"
    );
    let capacity = catalog["models"]
        .as_array()
        .and_then(|models| models.iter().find(|m| m["id"] == target.model))
        .and_then(|m| m["contextWindow"].as_u64())
        .filter(|n| *n > 0)
        .context("Model or context limit not confirmed")?;
    let endpoint = row["endpoint"].as_str().context("No endpoint")?;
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
    let key = row["apiKey"]
        .as_str()
        .filter(|key| !key.is_empty() && key.bytes().all(|b| (0x21..=0x7e).contains(&b)))
        .context("Missing provider API key")?;
    Ok(AgentRoute {
        target: target.clone(),
        endpoint: endpoint.to_owned(),
        api_key: key.to_owned(),
        capacity,
        compaction: None,
        effort: None,
        context_window: None,
    })
}

pub(super) fn referenced(state: &Value, source: &str, id: &str) -> bool {
    state["agentSettings"]
        .as_object()
        .into_iter()
        .flat_map(|a| a.values())
        .any(|slots| {
            ["default", "draft"].iter().any(|slot| {
                ["target", "compaction"].iter().any(|key| {
                    let target = &slots[*slot][key];
                    target["source"] == source && target["providerId"] == id
                })
            })
        })
}

impl ProviderConfigStore {
    /// Resolve menu availability against a single settings revision. Never
    /// forward provider rows, subscription metadata or unvalidated URLs.
    pub fn agent_model_menu(&self, agent: &str, binding: &Value) -> Result<Value> {
        protocol(agent)?;
        let state = self.read()?;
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
                for model in row["agentCatalogs"][agent]["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let Some(model_id) = model["id"].as_str() else {
                        continue;
                    };
                    let target = AgentTarget {
                        source: source.into(),
                        provider_id: id.into(),
                        model: model_id.into(),
                    };
                    let route = resolve(&state, agent, &target).ok();
                    if let Some(valid) = &route {
                        endpoint = Some(valid.endpoint.clone());
                    }
                    models.push(json!({"id":model_id,"contextWindow":route.map(|r|r.capacity)}));
                }
                if !models.is_empty() {
                    groups.push(json!({"source":source,"providerId":id,"name":name,"endpoint":endpoint,"models":models}));
                }
            }
        }
        menu["groups"] = Value::Array(groups);
        Ok(menu)
    }

    /// Validate both routes against the one revision shown at confirmation.
    pub fn switch_routes(
        &self,
        agent: &str,
        revision: u64,
        original: &AgentTarget,
        requested: &AgentTarget,
    ) -> Result<(AgentRoute, AgentRoute)> {
        let state = self.read()?;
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
        resolve(&self.read()?, agent, target)
    }

    pub fn preview_agent_choice(&self, agent: &str, choice: &AgentChoice) -> Result<AgentRoute> {
        resolve_choice(&self.read()?, agent, choice)
    }

    pub fn agent_default(&self, agent: &str) -> Result<Option<AgentRoute>> {
        self.agent_launch(agent, None)
    }

    /// Some(metadata) always means an existing card, including a legacy card.
    pub fn agent_launch(&self, agent: &str, binding: Option<&Value>) -> Result<Option<AgentRoute>> {
        agent_route(&self.read()?, agent, binding)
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
                if let Some(model) = catalog["models"]
                    .as_array()
                    .and_then(|models| models.first())
                {
                    resolve(
                        state,
                        agent,
                        &AgentTarget {
                            source: source.into(),
                            provider_id: id.into(),
                            model: model["id"].as_str().unwrap().into(),
                        },
                    )?;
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
                                "low" | "medium" | "high" | "xhigh" | "max" | "minimal" | "none"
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
        if let Some(models) = catalogs[agent]["models"].as_array() {
            let models: Vec<_> = models
                .iter()
                .map(|m| json!({"id":m["id"],"contextWindow":m["contextWindow"]}))
                .collect();
            result[agent] = json!({"protocol":catalogs[agent]["protocol"],"models":models});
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
    if !referenced(state, source, id) {
        return Ok(());
    }
    ensure!(
        same_endpoint,
        "Provider address is referenced by agent settings"
    );
    for agent in AGENTS {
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

pub const CODEX_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh"];

fn validate_launch(agent: &str, choice: &AgentChoice, capacity: u64) -> Result<()> {
    ensure!(
        choice.compact_at.is_none(),
        "A compression threshold cannot select a compression model"
    );
    if agent == "antigravity" && (choice.context_window.is_some() || choice.compaction.is_some()) {
        ensure!(
            cfg!(target_os = "macos"),
            "Card-local Antigravity settings require verified macOS support"
        );
    }
    if let Some(n) = choice.context_window {
        ensure!(
            (agent != "antigravity" || matches!(n, 128_000 | 256_000 | 512_000 | 1_000_000))
                && n > 0
                && n <= capacity
                && i64::try_from(n).is_ok(),
            "Unsupported context window"
        );
    }
    if let Some(level) = choice.effort.as_deref() {
        let supported = match agent {
            "claude-code" => EFFORTS.contains(&level) && level != "follow",
            "codex" => CODEX_EFFORTS.contains(&level),
            "antigravity" => antigravity_efforts(&choice.target.model).contains(&level),
            "dsh" => matches!(level, "low" | "medium" | "high"),
            _ => false,
        };
        ensure!(supported, "Unsupported agent reasoning effort");
    }
    Ok(())
}

impl AgentRoute {
    pub fn endpoint_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(self.endpoint.as_bytes()))
    }

    pub fn binding(&self) -> Value {
        let mut binding = json!({"providerSource":self.target.source,"providerConfigId":self.target.provider_id,
            "agentEndpointHash":self.endpoint_hash(),"model":self.target.model,
            "agentEffort":self.effort,"agentContextWindow":self.context_window});
        if let Some(summary) = &self.compaction {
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
                    && saved.get("agentCompactionHash").is_none(),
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
                == json!(route.compaction.as_ref().map(|r| r.endpoint_hash())),
            "Saved compaction address changed"
        );
        ensure!(
            saved["agentEndpointHash"] == route.endpoint_hash(),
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

fn resolve_choice(state: &Value, agent: &str, choice: &AgentChoice) -> Result<AgentRoute> {
    let mut route = resolve(state, agent, &choice.target)?;
    validate_launch(agent, choice, route.capacity)?;
    if let Some(target) = &choice.compaction {
        ensure!(
            matches!(agent, "dsh" | "antigravity" | "codex"),
            "Separate compaction model unsupported"
        );
        let mut summary = resolve(state, agent, target)?;
        if agent == "codex" {
            ensure!(
                codex_compaction_endpoint(&route.endpoint)
                    && codex_compaction_endpoint(&summary.endpoint),
                "Separate Codex compaction requires two managed third-party Responses destinations"
            );
        }
        if let Some(level) = &choice.compaction_effort {
            ensure!(
                match agent {
                    "antigravity" => antigravity_efforts(&target.model).contains(&level.as_str()),
                    "codex" => CODEX_EFFORTS.contains(&level.as_str()),
                    _ => false,
                },
                "Unsupported compaction effort"
            );
            summary.effort = Some(level.clone());
        }
        route.compaction = Some(Box::new(summary));
    } else {
        ensure!(
            choice.compaction_effort.is_none(),
            "Choose a compaction model first"
        );
    }
    route.effort = choice.effort.clone();
    route.context_window = choice.context_window;
    Ok(route)
}

// Claude's existing role/search/compaction selectors accept a single provider
// identifier. Project a stable, group-qualified reference in memory only.
pub fn claude_reference(source: &str, id: &str) -> String {
    if source == "claude-code" {
        return id.to_owned();
    }
    use sha2::{Digest, Sha256};
    format!(
        "matou-shared-{:x}",
        Sha256::digest(format!("{source}\0{id}"))
    )
}

pub(crate) fn project_claude(state: &mut Value) -> Result<()> {
    let mut additions = Vec::new();
    for row in state["providers"]["codex"].as_array().into_iter().flatten() {
        let Some(models) = row["agentCatalogs"]["claude-code"]["models"]
            .as_array()
            .filter(|m| !m.is_empty())
        else {
            continue;
        };
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let target = AgentTarget {
            source: "codex".into(),
            provider_id: id.into(),
            model: models[0]["id"].as_str().unwrap_or_default().into(),
        };
        let Ok(route) = resolve(state, "claude-code", &target) else {
            continue;
        };
        let reference = claude_reference("codex", id);
        let models = public_catalogs(&row["agentCatalogs"])["claude-code"]["models"].clone();
        additions.push(json!({"cli":"claude-code","id":reference,"sharedProviderId":id,"name":row["name"],
            "endpoint":route.endpoint,"apiKey":route.api_key,"model":route.target.model,"modelMetadata":models}));
    }
    let Some(rows) = state["providers"]["claude-code"].as_array_mut() else {
        return Ok(());
    };
    for row in rows.iter_mut() {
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
            if !list.iter().any(|m| m["id"] == model["id"]) {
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
        resolve(state, "antigravity", target)?;
        ensure!(
            cfg!(target_os = "macos")
                && c.compaction_effort
                    .as_deref()
                    .is_none_or(|e| antigravity_efforts(&target.model).contains(&e)),
            "Unsupported summary effort"
        );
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
        let state = self.read()?;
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
                meta["agentCompactionHash"] == route.endpoint_hash(),
                "Summary destination changed"
            );
        }
        if !level.is_null() {
            let e = level.as_str().context("Invalid summary effort")?;
            ensure!(
                antigravity_efforts(&route.target.model).contains(&e),
                "Unsupported summary effort"
            );
            route.effort = Some(e.into());
        }
        Ok(Some(route))
    }
}
