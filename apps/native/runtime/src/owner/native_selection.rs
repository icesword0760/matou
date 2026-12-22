//! A native selector can edit the active card, never change its connection
//! or its context budget. Recheck the current allocation before saving.
use super::*;
use matou_native_core::provider_config::{
    AgentRoute, AgentTarget, ProviderConfigLocale, ProviderConfigStore,
};

fn compatible(a: &AgentRoute, b: &AgentRoute) -> bool {
    a.target.source == b.target.source
        && a.target.provider_id == b.target.provider_id
        && a.endpoint == b.endpoint
        && a.via_chat == b.via_chat
        && a.upstream_protocol == b.upstream_protocol
        && a.context_window.unwrap_or(a.capacity) == b.context_window.unwrap_or(b.capacity)
}

pub(crate) fn dsh_choices(root: &Path, active: &AgentRoute) -> Result<Vec<Value>> {
    let store = ProviderConfigStore::new(root, ProviderConfigLocale::En);
    let Some(plan) = store.agent_allocation("dsh")? else {
        return Ok(vec![]);
    };
    let mut choices = Vec::new();
    for row in plan["rows"].as_array().into_iter().flatten() {
        let Ok(target) = serde_json::from_value::<AgentTarget>(row["target"].clone()) else {
            continue;
        };
        if target.provider_id != active.target.provider_id || target.source != active.target.source
        {
            continue;
        }
        let Ok(route) = store.assigned_route("dsh", &target) else {
            continue;
        };
        if !compatible(active, &route) || dsh_launch::needs_adapter(&route) {
            continue;
        }
        let mut model = json!({"id":target.model,"name":target.model,"contextWindow":route.context_window.unwrap_or(route.capacity)});
        for level in store.session_efforts("dsh", &route.binding())? {
            if matches!(level.as_str(), "low" | "medium" | "high") {
                model["reasoningEfforts"][&level] = json!(level);
            }
        }
        choices.push(model);
    }
    if !choices.iter().any(|m| m["id"] == active.target.model) {
        choices.clear();
    }
    Ok(choices)
}

pub(super) fn save(
    db: &mut Connection,
    scope: &Scope,
    root: &Path,
    meta: &mut Value,
    agent: &str,
    identity: &str,
    model: &str,
    level: Option<&str>,
    key: String,
) -> Result<Option<DomainCommit>> {
    if meta["model"] == model && meta["agentEffort"].as_str() == level {
        return Ok(None);
    }
    let store = ProviderConfigStore::new(root, ProviderConfigLocale::En);
    let binding = match agent {
        "dsh" => sessions::dsh_binding(db, &scope.session_id)?,
        "codex" => sessions::codex_binding(db, &scope.session_id)?,
        "antigravity" => sessions::antigravity_binding(db, &scope.session_id)?,
        _ => None,
    }
    .context("No live card binding")?;
    let before = store
        .agent_launch(agent, Some(&binding.metadata))?
        .context("Not a managed model")?;
    ensure!(
        binding.provider_session_id == identity
            && meta[if agent == "antigravity" {
                "expectedModel"
            } else {
                "model"
            }] == before.target.model
            && meta["agentEndpointHash"] == before.endpoint_hash()
            && meta["providerConfigId"] == before.target.provider_id
            && meta["providerSource"] == before.target.source,
        "Card changed during model selection"
    );
    let target = AgentTarget {
        model: model.to_owned(),
        ..before.target.clone()
    };
    let after = store.assigned_route(agent, &target)?;
    ensure!(
        compatible(&before, &after) && (agent != "dsh" || !dsh_launch::needs_adapter(&after)),
        "Native model has a different connection or context budget"
    );
    let remembered;
    let level = if agent == "antigravity" {
        remembered = ShellOwner::read_card_effort(db, &scope.session_id, agent, &target)?
            .unwrap_or_else(|| after.effort.clone());
        remembered.as_deref()
    } else {
        level
    };
    let levels = store.session_efforts(agent, &after.binding())?;
    ensure!(
        level.is_some_and(|v| levels.iter().any(|s| s == v))
            || (level.is_none() && levels.is_empty()),
        "Unsupported native effort"
    );
    let commit = sessions::record_card_selection(
        db,
        &command(key.clone(), "provider-hook.native-selection", key),
        &scope.session_id,
        &scope.run_id,
        &scope.generation,
        &binding,
        model,
        level,
        now(),
    )?;
    meta["model"] = json!(model);
    meta["agentEffort"] = json!(level);
    if agent == "codex" {
        meta["reasoningEffort"] = json!(level);
    }
    ShellOwner::save_card_effort(
        db,
        &scope.session_id,
        agent,
        &before.target,
        before.effort.as_deref(),
    )?;
    ShellOwner::save_card_effort(db, &scope.session_id, agent, &target, level)?;
    Ok(Some(commit))
}
