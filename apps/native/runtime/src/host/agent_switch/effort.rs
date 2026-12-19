//! Effort changes never edit the shared allocation. Revalidate against the live
//! card before stopping anything; the original binding remains the rollback plan.
use super::*;

pub(super) fn describe(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    menu: &mut Value,
) -> Result<()> {
    if menu["officialEffortOnly"] == true || menu["officialCodex"] == true {
        return Ok(());
    }
    if !menu["revision"].is_u64() {
        return Ok(());
    }
    let agent = menu["agent"].as_str().context("Missing agent")?;
    let Some(run) = menu["runId"].as_str() else {
        return Ok(());
    };
    let hot_proxy = owner.has_hot_proxy(id, run, agent);
    let status_ok = menu["workStatus"] == "idle" || (hot_proxy && menu["workStatus"] == "error");
    if !status_ok {
        return Ok(());
    }
    let Ok(target) = serde_json::from_value::<AgentTarget>(menu["current"].clone()) else {
        return Ok(());
    };
    let Some(binding) = owner.environment_provider_binding(id, agent)? else {
        return Ok(());
    };
    if menu["bindingId"] != binding.id || !binding.resumable || binding.restore_state != "none" {
        return Ok(());
    }
    let (levels, current) = if agent == "claude-code" {
        let Some(role) = menu["currentRole"].as_str() else {
            return Ok(());
        };
        let Some(gateway) = owner.effort_gateway(id, run, &binding.provider_session_id, role)
        else {
            return Ok(());
        };
        let Some(status) = gateway.effort_status(role) else {
            return Ok(());
        };
        status
    } else {
        if target.source == antigravity_launch::OAUTH
            || (!hot_proxy && (!menu["reason"].is_null() || !menu["used"].is_u64()))
        {
            return Ok(());
        }
        let Ok(Some(route)) = store.agent_launch(agent, Some(&binding.metadata)) else {
            return Ok(());
        };
        if route.target != target || route.endpoint_hash() != binding.metadata["agentEndpointHash"]
        {
            return Ok(());
        }
        (
            store.session_efforts(agent, &binding.metadata)?,
            route.effort,
        )
    };
    if !levels.is_empty() {
        menu["effortOptions"] = json!(levels);
        menu["currentEffort"] = json!(current);
    }
    Ok(())
}

pub(in crate::host) fn change(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    session: &str,
    request_id: u64,
    run: &str,
    binding_id: &str,
    revision: u64,
    target: AgentTarget,
    role: Option<String>,
    level: Option<String>,
) -> Result<Option<PermissionChange>> {
    let menu = inspect(owner, options, store, session)?;
    let levels = menu["effortOptions"]
        .as_array()
        .context("当前会话暂不能调整推理强度")?;
    ensure!(
        menu["runId"] == run
            && menu["bindingId"] == binding_id
            && menu["revision"] == revision
            && menu["current"] == json!(target)
            && menu["currentRole"] == json!(role)
            && menu["currentEffort"] != json!(level)
            && level.as_ref().is_none_or(|s| levels.contains(&json!(s))),
        "会话或可用档位已变化，请重新选择"
    );
    let agent = menu["agent"].as_str().context("Unknown agent")?;
    if let Some(lvl) = level.as_deref()
        && hot::try_set_effort(
            owner,
            options,
            store,
            session,
            run,
            binding_id,
            revision,
            &target,
            role.as_deref(),
            lvl,
        )?
        .is_some()
    {
        return Ok(None);
    }
    if agent == "codex" && menu["officialCodex"] == true {
        let level_str = level
            .as_deref()
            .context("Official Codex effort requires an explicit tier")?;
        return official_codex::begin_effort_change(
            owner,
            options,
            store,
            session,
            request_id,
            run,
            binding_id,
            revision,
            target,
            level_str,
        )
        .map(Some);
    }
    if menu["freshCard"]==true && agent!="claude-code" {
        return fresh::begin(owner,options,store,session,request_id,run,revision,target,Some(level)).map(Some);
    }
    if agent == "antigravity"
        && target.source == antigravity_launch::OAUTH
        && menu["officialEffortOnly"] == true
    {
        let level_str = level.as_deref().context("Official effort requires an explicit tier")?;
        let next_slug = menu["officialEffortTargets"][level_str]
            .as_str()
            .context("Official effort tier unavailable")?;
        let next_target = antigravity_launch::official_target(next_slug);
        let session_cwd = owner.session(session)?.context("Missing card")?.cwd;
        return antigravity::begin(
            owner,
            options,
            store,
            session,
            &session_cwd,
            request_id,
            run,
            binding_id,
            revision,
            next_target,
            false,
        )
        .map(Some);
    }
    let binding = owner
        .environment_provider_binding(session, agent)?
        .context("Missing binding")?;
    if agent == "claude-code" {
        if menu["liveModel"]==true {
            return direct::change(owner,options,store,session,run,binding_id,revision,&target,request_id,level).map(Some);
        }
        let role = role.context("Missing role")?;
        owner
            .effort_gateway(session, run, &binding.provider_session_id, &role)
            .context("Claude route changed")?
            .set_session_effort(&role, level.clone())?;
        let key = AgentTarget {
            source: format!("claude-role/{role}/claude-code"),
            provider_id: claude_reference(&target.source, &target.provider_id),
            model: target.model,
        };
        owner.remember_effort(session, "claude-code", &key, level.as_deref())?;
        return Ok(None);
    }
    let profile = match agent {
        "codex" => LaunchProfile::Codex,
        "dsh" => LaunchProfile::Dsh,
        "antigravity" => LaunchProfile::Antigravity,
        _ => bail!("Unsupported agent"),
    };
    let mut settings = binding.metadata.clone();
    settings["agentEffort"] = json!(level);
    let route = store
        .agent_launch(agent, Some(&settings))?
        .context("Missing route")?;
    ensure!(
        route.target == target
            && settings["agentEndpointHash"] == route.endpoint_hash()
            && store.snapshot()?["revision"] == revision,
        "Provider changed"
    );
    let mode = if agent == "dsh" {
        String::new()
    } else {
        binding.metadata["permissionMode"]
            .as_str()
            .context("Missing permission mode")?
            .to_owned()
    };
    let switch = ModelSwitch {
        request_id,
        original: target.clone(),
        requested: target,
        original_endpoint: route.endpoint_hash(),
        requested_endpoint: route.endpoint_hash(),
        requested_settings: route.binding(),
        fresh_original: None,
        reverting: false,
        compact: None,
        checkpoint: None,
    };
    let stop = owner.stop_for_provider_relaunch(session)?;
    Ok(Some(PermissionChange {
        claude_carry: None,
        fresh_route: None,
        profile,
        binding: Some(binding),
        mode,
        switch: Some(switch),
        phase: PermissionPhase::Stopping(Some(stop)),
    }))
}
