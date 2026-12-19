//! An unbound card can only restart from its live, untouched launch.
//! No resume command, synthetic provider identity or input is involved.
use super::*;
use crate::host::agent_switch::official_agy::{self, CatalogLookup};

pub(super) fn describe(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    id: &str,
    session_cwd: &str,
    agent: &str,
    run: &str,
    result: &mut Value,
) -> Result<()> {
    // Heal an official Antigravity empty card whose cold-boot OAuth check timed out.
    if agent == "antigravity"
        && owner.empty_launch(id, run).is_none()
        && owner.agy_has_unconfirmed_official(id)
    {
        let _ = official_agy::ensure_live_oauth_identity(owner, options, Path::new(session_cwd), id);
    }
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
    if agent == "codex"
        && let Some(catalog) =
            official_codex::load_catalog(&owner.launch_environment(), &options.shell_home)
    {
        let idle = result["workStatus"] == "idle";
        let official_group = official_codex::official_group_json(owner, id, &catalog, 0, idle, false);
        if let Some(groups) = result["groups"].as_array_mut() {
            groups.retain(|g| g["source"] != crate::codex_launch::NATIVE);
            groups.push(official_group);
        }
    }
    if agent == "antigravity" {
        let windows = store
            .agy_catalog(&options.shell_home, false)
            .unwrap_or_default();
        let official_pair = antigravity_launch::official_binding(&meta);
        let is_official = current.source == antigravity_launch::OAUTH;
        let (catalog, catalog_loading) = if let Some(digest) = meta["agentOAuthIdentity"].as_str()
            && let Ok(plan) = official_agy::status_plan(owner, options, Path::new(session_cwd))
        {
            match official_agy::lookup_or_refresh_catalog(
                &plan,
                &options.shell_home,
                &options.data_root,
                digest,
            ) {
                CatalogLookup::Ready(cat) => (Some(cat), false),
                CatalogLookup::Loading => (None, true),
                CatalogLookup::Unavailable => (None, false),
            }
        } else {
            (None, false)
        };
        if is_official && let Some(cat) = catalog.as_deref() {
            let canonical = cat.canonical_slug(&current.model);
            result["current"] = json!(antigravity_launch::official_target(canonical));
            result["model"] = json!(cat.display_for(&current.model));
        }
        official_agy::populate_official_group(
            owner,
            id,
            result,
            catalog.as_deref(),
            catalog_loading,
            is_official.then_some(current.model.as_str()),
            official_pair.map(|(m, w)| (m, Some(w))),
            true,
            false,
            0,
            &windows,
        );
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
    let session = owner.session(id)?.context("Missing card")?;
    let agent = session.kind;
    let session_cwd = session.cwd;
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
    if agent == "antigravity"
        && owner.empty_launch(id, run).is_none()
        && owner.agy_has_unconfirmed_official(id)
    {
        let _ = official_agy::ensure_live_oauth_identity(owner, options, Path::new(&session_cwd), id);
    }
    let mut original = owner
        .empty_launch(id, run)
        .context("Card no longer empty")?;
    let mut current = bound_target(&original)?.context("No active route")?;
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

    let active_catalog = if agent == "antigravity"
        && let Some(digest) = original["agentOAuthIdentity"].as_str()
        && let Ok(plan) = official_agy::status_plan(owner, options, Path::new(&session_cwd))
        && let CatalogLookup::Ready(cat) = official_agy::lookup_or_refresh_catalog(
            &plan,
            &options.shell_home,
            &options.data_root,
            digest,
        )
    {
        Some(cat)
    } else {
        None
    };

    // Canonicalize official `original` so rollback uses the exact slug + display label.
    if agent == "antigravity"
        && current.source == antigravity_launch::OAUTH
        && let Some(cat) = active_catalog.as_deref()
        && let Some(entry) = cat.find(&current.model)
    {
        current.model = entry.slug.clone();
        original["model"] = json!(entry.slug);
        original["expectedModelDisplay"] = json!(entry.display_name);
        let win = antigravity_launch::official_binding(&original)
            .map(|(_, w)| w)
            .unwrap_or(entry.context_window);
        original["agentOfficial"] = json!({
            "model": entry.slug,
            "displayName": entry.display_name,
            "contextWindow": win,
        });
    }

    let mut settings = original.clone();
    let mut target = target;

    if let Some(level) = effort {
        if agent == "antigravity" && current.source == antigravity_launch::OAUTH {
            let level = level.context("Official model requires an explicit effort tier")?;
            let cat = active_catalog
                .as_deref()
                .context("Official model catalog unavailable")?;
            let next_entry = cat
                .effort_slug(&current.model, &level)
                .context("Effort tier unavailable for this official model")?;
            ensure!(current.model != next_entry.slug, "Already selected");
            let family_target = AgentTarget {
                source: antigravity_launch::OAUTH.into(),
                provider_id: String::new(),
                model: next_entry.family_id.clone(),
            };
            owner.remember_effort(id, "antigravity", &family_target, Some(&level))?;
            target = antigravity_launch::official_target(&next_entry.slug);
            settings["providerSource"] = json!(antigravity_launch::OAUTH);
            settings["providerConfigId"] = json!("");
            settings["model"] = json!(next_entry.slug);
            settings["agentEndpointHash"] =
                json!(antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL));
            settings["agentEffort"] = Value::Null;
            settings["expectedModelDisplay"] = json!(next_entry.display_name);
            settings["agentOfficial"] = json!({
                "model": next_entry.slug,
                "displayName": next_entry.display_name,
                "contextWindow": next_entry.context_window,
            });
        } else {
            ensure!(
                current == target && current.source != antigravity_launch::OAUTH,
                "Model changed"
            );
            settings["agentEffort"] = json!(level);
        }
    } else {
        ensure!(current != target, "Already selected");
        if agent == "codex" && target.source == crate::codex_launch::NATIVE {
            let catalog =
                official_codex::load_catalog(&owner.launch_environment(), &options.shell_home)
                    .context("未找到 Codex 官方模型目录")?;
            let entry = catalog
                .find(&target.model)
                .context("目标官方 Codex 模型不可用")?;
            owner.remember_effort(id, "codex", &current, from.effort.as_deref())?;
            let remembered = owner
                .card_effort(id, "codex", &target)?
                .flatten()
                .filter(|v| entry.supported_efforts.iter().any(|s| s == v));
            let next_effort = remembered.or_else(|| catalog.default_effort_for(entry));
            let window = catalog.effective_window(entry);
            let requested_settings = official_codex::official_settings(
                &entry.slug,
                next_effort.as_deref(),
                Some(window),
                Some(&mode),
            );
            let switch = ModelSwitch {
                original: current,
                original_endpoint: from.endpoint_hash(),
                requested: target,
                requested_endpoint: official_codex::OFFICIAL_HASH.to_owned(),
                requested_settings,
                fresh_original: Some(original),
                request_id,
                reverting: false,
                compact: None,
                checkpoint: None,
            };
            let stop = owner.stop_for_provider_relaunch(id)?;
            return Ok(PermissionChange {
                claude_carry: None,
                fresh_route: None,
                profile,
                binding: None,
                mode,
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        let allocated = assigned(store, &agent, &target)?;
        if agent == "antigravity"
            && current.source == antigravity_launch::OAUTH
            && let Some(cat) = active_catalog.as_deref()
            && let Some(entry) = cat.find(&current.model)
            && let Some(level) = &entry.effort
        {
            let family_target = AgentTarget {
                source: antigravity_launch::OAUTH.into(),
                provider_id: String::new(),
                model: entry.family_id.clone(),
            };
            owner.remember_effort(id, "antigravity", &family_target, Some(level))?;
        }
        let (to, official_display) =
            if agent == "antigravity" && target.source == antigravity_launch::OAUTH {
                let (route, display) = official_agy::resolve_official_target(
                    active_catalog.as_deref(),
                    &original,
                    &target,
                    None,
                )?;
                if let Some(cat) = active_catalog.as_deref()
                    && let Some(entry) = cat.find(&route.target.model)
                    && let Some(level) = &entry.effort
                {
                    let family_target = AgentTarget {
                        source: antigravity_launch::OAUTH.into(),
                        provider_id: String::new(),
                        model: entry.family_id.clone(),
                    };
                    owner.remember_effort(id, "antigravity", &family_target, Some(level))?;
                }
                (route, display)
            } else {
                let (_, to) = store.switch_routes(&agent, revision, &target, &target)?;
                if agent == "codex" {
                    let stable = original["agentCodexStable"] == true && allocated.is_some();
                    ensure!(
                        codex_pair(&from, &target, stable)
                            && (stable || from.endpoint == to.endpoint),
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
                (allocated.unwrap_or(to), None)
            };
        let to = card_route(owner, store, id, &agent, &from, to)?;
        apply_main(&mut settings, &to.binding());
        if agent == "antigravity" && target.source == antigravity_launch::OAUTH {
            let mut official_meta = json!({
                "model": to.target.model,
                "contextWindow": to.capacity,
            });
            if let Some(label) = &official_display {
                official_meta["displayName"] = json!(label);
                settings["expectedModelDisplay"] = json!(label);
            } else {
                settings.as_object_mut().map(|m| m.remove("expectedModelDisplay"));
            }
            settings["agentOfficial"] = official_meta;
            settings["agentEffort"] = Value::Null;
        }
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
