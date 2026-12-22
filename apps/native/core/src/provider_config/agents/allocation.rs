//! Allocations own the complete per-tab selection. The legacy choice is a
//! projection for launch only; it must never be used to reconstruct the rows.
use super::*;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Row {
    target: AgentTarget,
    #[serde(skip_serializing_if = "Option::is_none")]
    effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context_window: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Allocation {
    rows: Vec<Row>,
    default_index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    compaction: Option<AgentTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compaction_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_search: Option<AgentTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_search_effort: Option<String>,
}

pub(super) const SLOTS: [&str; 2] = ["allocation", "allocationDraft"];

fn native_source(agent: &str) -> Result<&'static str> {
    match agent {
        "antigravity" => Ok("agy-native"),
        "codex" => Ok("codex-native"),
        "dsh" => Ok("dsh-native"),
        _ => anyhow::bail!("Unsupported allocation tab"),
    }
}

fn parse(value: &Value) -> Result<Allocation> {
    serde_json::from_value(value.clone())
        .ok()
        .context("Invalid agent allocation")
}

pub(super) fn public(value: &Value) -> Option<Value> {
    serde_json::to_value(parse(value).ok()?).ok()
}

pub(super) fn references(value: &Value, source: &str, id: &str) -> bool {
    let matches = |t: &Value| t["source"] == source && t["providerId"] == id;
    matches(&value["compaction"])
        || matches(&value["webSearch"])
        || value["rows"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|r| matches(&r["target"]))
}

fn search_route(
    state: &Value,
    agent: &str,
    target: &AgentTarget,
    effort: Option<&str>,
) -> Result<AgentRoute> {
    native_source(agent)?;
    let mut route = if matches!(
        target.source.as_str(),
        CODEX_SUBSCRIPTION | ANTIGRAVITY_SUBSCRIPTION
    ) {
        subscription_route(state, target)?
    } else {
        resolve_catalog(state, agent, target, true)?
    };
    if let Some(level) = effort {
        ensure!(
            route.endpoint != DEEPSEEK_SEARCH && SearchService::at(&route.endpoint).is_none(),
            "Search service has no reasoning level"
        );
        if route.is_managed_subscription() {
            ensure!(agent != "dsh", "Unsupported web search effort");
            route.effort = Some(resolved_effort(state, agent, &route, level)?);
        } else {
            ensure!(
                match agent {
                    "antigravity" => antigravity_efforts(&target.model).contains(&level),
                    "codex" => CODEX_EFFORTS.contains(&level),
                    _ => false,
                },
                "Unsupported web search effort"
            );
            route.effort = Some(level.to_owned());
        }
    }
    Ok(route)
}

impl Row {
    fn choice(&self) -> AgentChoice {
        AgentChoice {
            target: self.target.clone(),
            effort: self.effort.clone(),
            context_window: self.context_window,
            compact_at: None,
            compaction: None,
            compaction_effort: None,
        }
    }
}

impl Allocation {
    fn validate(&self, state: &Value, agent: &str) -> Result<Option<AgentChoice>> {
        let native = native_source(agent)?;
        let default = self
            .rows
            .get(self.default_index)
            .context("Select a default model")?;
        let mut seen = std::collections::HashSet::new();
        for row in &self.rows {
            let t = &row.target;
            ensure!(
                seen.insert((&t.source, &t.provider_id, &t.model)),
                "Duplicate allocation row"
            );
            let mut choice = row.choice();
            if t.source == native {
                validate_native(state, &choice)?;
            } else {
                choice.compaction = self.compaction.clone();
                choice.compaction_effort = self.compaction_effort.clone();
                resolve_choice(state, agent, &choice)?;
            }
        }
        let mut choice = default.choice();
        choice.compaction = self.compaction.clone();
        choice.compaction_effort = self.compaction_effort.clone();
        if let Some(target) = &self.web_search {
            ensure!(
                default.target.source != native || agent == "codex",
                "Native defaults cannot route web search"
            );
            search_route(state, agent, target, self.web_search_effort.as_deref())?;
        } else {
            ensure!(
                self.web_search_effort.is_none(),
                if default.target.source == native && agent != "codex" {
                    "Native defaults cannot route web search"
                } else {
                    "Choose a web search model first"
                }
            );
        }
        if default.target.source == native {
            if agent != "antigravity" {
                ensure!(
                    self.compaction.is_none() && self.compaction_effort.is_none(),
                    "Native defaults cannot route compaction"
                );
                return Ok(None);
            }
            validate_native(state, &choice)?;
        }
        Ok(Some(choice))
    }
}

pub(super) fn validate(state: &Value, agent: &str, value: &Value) -> Result<()> {
    parse(value)?.validate(state, agent)?;
    Ok(())
}

impl ProviderConfigStore {
    pub fn edit_agent_allocation(
        &self,
        agent: &str,
        draft: bool,
        revision: u64,
        allocation: Option<&Value>,
    ) -> Result<Value> {
        native_source(agent)?;
        self.mutate(|state| {
            ensure!(
                state["revision"].as_u64() == Some(revision),
                "Provider settings changed"
            );
            let plan = allocation.map(parse).transpose()?;
            let choice = match &plan {
                Some(plan) if !self.subscription_status.lock().unwrap().is_empty() => {
                    let mut available = state.clone();
                    self.apply_account_status(&mut available);
                    plan.validate(&available, agent)?
                }
                Some(plan) => plan.validate(state, agent)?,
                None => {
                    ensure!(draft, "Select a default model");
                    None
                }
            };
            let slots = state
                .as_object_mut()
                .unwrap()
                .entry("agentSettings")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("Invalid agent settings")?
                .entry(agent)
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .context("Invalid agent preferences")?;
            slots.shift_remove("allocationDraft");
            slots.shift_remove("draft");
            if !draft {
                slots.shift_remove("default");
            }
            if let Some(plan) = plan {
                slots.insert(
                    if draft {
                        "allocationDraft"
                    } else {
                        "allocation"
                    }
                    .into(),
                    serde_json::to_value(plan)?,
                );
                if let Some(choice) = choice {
                    let mut projected = serde_json::to_value(&choice)?;
                    if agent == "antigravity" && !draft && choice.compaction.is_some() {
                        projected["autoCompaction"] = json!(true);
                    }
                    slots.insert(if draft { "draft" } else { "default" }.into(), projected);
                }
            }
            if agent == "antigravity" && !draft {
                agy_catalog::declarations(state)?;
            }
            bump_revision(state);
            snapshot(state)
        })
    }

    pub fn agent_allocation(&self, agent: &str) -> Result<Option<Value>> {
        if agent == "claude-code" {
            return Ok(None);
        }
        native_source(agent)?;
        let state = self.read()?;
        state["agentSettings"][agent]
            .get("allocation")
            .map(|v| public(v).context("Invalid saved allocation"))
            .transpose()
    }

    pub fn assigned_route(&self, agent: &str, target: &AgentTarget) -> Result<AgentRoute> {
        native_source(agent)?;
        let state = self.routing_state()?;
        let plan = parse(&state["agentSettings"][agent]["allocation"])?;
        let row = plan
            .rows
            .iter()
            .find(|r| r.target == *target)
            .context("Model is not assigned")?;
        // A switch changes only the main model; the card owns its side routes.
        resolve_choice(&state, agent, &row.choice())
    }

    pub fn agent_search(&self, agent: &str, binding: Option<&Value>) -> Result<Option<AgentRoute>> {
        if agent == "claude-code" {
            return Ok(None);
        }
        native_source(agent)?;
        let state = self.routing_state()?;
        if let Some(saved) = binding {
            if saved["agentWebSearch"].is_null() {
                ensure!(
                    saved["agentWebSearchHash"].is_null()
                        && saved["agentWebSearchEffort"].is_null(),
                    "Incomplete search binding"
                );
                return Ok(None);
            }
            let target = serde_json::from_value(saved["agentWebSearch"].clone())
                .ok()
                .context("Invalid search binding")?;
            let effort =
                serde_json::from_value::<Option<String>>(saved["agentWebSearchEffort"].clone())
                    .ok()
                    .context("Invalid search effort")?;
            let route = search_route(&state, agent, &target, effort.as_deref())?;
            ensure!(
                saved["agentWebSearchHash"] == route.endpoint_hash(),
                "Saved search address changed"
            );
            return Ok(Some(route));
        }
        let Some(value) = state["agentSettings"][agent].get("allocation") else {
            return Ok(None);
        };
        let plan = parse(value)?;
        plan.web_search
            .as_ref()
            .map(|target| search_route(&state, agent, target, plan.web_search_effort.as_deref()))
            .transpose()
    }
}
