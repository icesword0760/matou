//! An unbound card can only restart from its live, untouched launch.
//! No resume command, synthetic provider identity or input is involved.
use super::*;

pub(super) fn describe(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    agent: &str,
    run: &str,
    result: &mut Value,
) -> Result<()> {
    let Some(meta) = owner.empty_launch(id, run) else {
        return Ok(());
    };
    let Some(current) = bound_target(&meta)? else {
        return Ok(());
    };
    let route = resolve(store, agent, &meta, &current)?;
    result["freshCard"] = json!(true);
    result["bindingId"] = json!(format!("fresh:{run}"));
    result["current"] = json!(current);
    result["used"] = json!(0);
    result["model"] = json!(current.model);
    result["currentEndpoint"] = if route.is_codex_subscription() {
        json!("")
    } else {
        json!(route.endpoint)
    };
    let groups = result["groups"].as_array().context("Missing catalog")?;
    if let Some(name) = groups
        .iter()
        .find(|g| g["providerId"] == current.provider_id && g["source"] == current.source)
        .map(|g| g["name"].clone())
    {
        result["currentName"] = name;
    } else if current.source == antigravity_launch::OAUTH {
        result["currentName"] = json!(antigravity_launch::OFFICIAL);
    }
    result["workStatus"] = json!("idle");
    result["stableProvider"] = json!(meta["agentCodexStable"] == true);
    result["dshManagedSwitch"] = json!(agent == "dsh" && store.agent_allocation(agent)?.is_some());
    if current.source != antigravity_launch::OAUTH {
        result["effortOptions"] = json!(store.session_efforts(agent, &meta)?);
        result["currentEffort"] = json!(route.effort);
    }
    let allocated = result["dshManagedSwitch"] == true;
    for group in result["groups"].as_array_mut().into_iter().flatten() {
        let same = group["source"] == current.source && group["providerId"] == current.provider_id;
        let enabled = match agent {
            "codex" => {
                (same || meta["agentCodexStable"] == true)
                    && (group["source"] != "codex-subscription"
                        || owner
                            .codex_subscription_access()
                            .is_some_and(|a| a.allowed()))
            }
            "dsh" => !same || allocated,
            _ => true,
        };
        for m in group["models"].as_array_mut().into_iter().flatten() {
            if enabled && let Some(capacity) = m["contextWindow"].as_u64() {
                m["fits"] = json!(capacity > 0);
            }
        }
    }
    if agent == "antigravity"
        && let Some((model, window)) = antigravity_launch::official_binding(&meta)
    {
        result["groups"].as_array_mut().context("No catalog")?.push(json!({"source":antigravity_launch::OAUTH,"providerId":"","name":antigravity_launch::OFFICIAL,"endpoint":antigravity_launch::OFFICIAL,"models":[{"id":model,"contextWindow":window,"fits":true}]}));
    }
    Ok(())
}

fn resolve(
    store: &ProviderConfigStore,
    agent: &str,
    meta: &Value,
    target: &AgentTarget,
) -> Result<AgentRoute> {
    if agent == "antigravity" && target.source == antigravity_launch::OAUTH {
        return official_route(target.clone(), meta);
    }
    let route = store
        .agent_launch(agent, Some(meta))?
        .context("Missing managed launch")?;
    ensure!(
        route.target == *target && meta["agentEndpointHash"] == route.endpoint_hash(),
        "Provider changed"
    );
    Ok(route)
}

pub(super) fn begin(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    id: &str,
    request_id: u64,
    run: &str,
    revision: u64,
    target: AgentTarget,
    effort: Option<Option<String>>,
) -> Result<PermissionChange> {
    let agent = owner.session(id)?.context("Missing card")?.kind;
    let profile = match agent.as_str() {
        "codex" => LaunchProfile::Codex,
        "dsh" => LaunchProfile::Dsh,
        "antigravity" if ProviderConfigStore::AGY_MANAGED => LaunchProfile::Antigravity,
        _ => bail!("Unsupported card"),
    };
    ensure!(
        owner.environment_provider_binding(id, &agent)?.is_none()
            && store.snapshot()?["revision"] == revision,
        "Card changed"
    );
    let mut original = owner
        .empty_launch(id, run)
        .context("Card no longer empty")?;
    let current = bound_target(&original)?.context("No active route")?;
    let from = resolve(store, &agent, &original, &current)?;
    let mode = if agent == "dsh" {
        String::new()
    } else {
        original["permissionMode"]
            .as_str()
            .context("Missing permission")?
            .to_owned()
    };
    original["freshPermission"] = json!(mode);
    let mut settings = original.clone();
    if let Some(level) = effort {
        ensure!(
            current == target && current.source != antigravity_launch::OAUTH,
            "Model changed"
        );
        settings["agentEffort"] = json!(level);
    } else {
        ensure!(current != target, "Already selected");
        let allocated = assigned(store, &agent, &target)?;
        let to = if agent == "antigravity" && target.source == antigravity_launch::OAUTH {
            official_route(target.clone(), &original)?
        } else {
            let (_, to) = store.switch_routes(&agent, revision, &target, &target)?;
            if agent == "codex" {
                let stable = original["agentCodexStable"] == true && allocated.is_some();
                ensure!(
                    codex_pair(&from, &target, stable) && (stable || from.endpoint == to.endpoint),
                    "Unsupported Codex pair"
                );
                if to.is_codex_subscription() {
                    ensure!(
                        stable
                            && owner
                                .codex_subscription_access()
                                .is_some_and(|a| a.allowed())
                            && store.codex_subscription_route(&target)?.endpoint_hash()
                                == to.endpoint_hash(),
                        "Subscription unavailable"
                    );
                }
            }
            if agent == "dsh" {
                ensure!(
                    dsh_pair(&from, &to, allocated.is_some()),
                    "Unsupported DSH pair"
                );
            }
            allocated.unwrap_or(to)
        };
        let to = card_route(owner, store, id, &agent, &from, to)?;
        apply_main(&mut settings, &to.binding());
    }
    let next = resolve(store, &agent, &settings, &target)?;
    if agent == "antigravity" {
        let windows = store.agy_catalog_for(&options.shell_home, &target, false)?;
        ensure!(
            (target.source == antigravity_launch::OAUTH) != windows.contains_key(&target.model)
                && store.agy_catalog_for(&options.shell_home, &target, true)? == windows,
            "Model catalog changed"
        );
    }
    let switch = ModelSwitch {
        original: current,
        original_endpoint: from.endpoint_hash(),
        requested: target,
        requested_endpoint: next.endpoint_hash(),
        requested_settings: settings,
        fresh_original: Some(original),
        request_id,
        reverting: false,
        compact: None,
        checkpoint: None,
    };
    let stop = owner.stop_for_provider_relaunch(id)?;
    Ok(PermissionChange {
        claude_carry: None,
        fresh_route: None,
        profile,
        binding: None,
        mode,
        switch: Some(switch),
        phase: PermissionPhase::Stopping(Some(stop)),
    })
}
