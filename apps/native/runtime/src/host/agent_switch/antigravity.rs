//! Antigravity model inspection, official OAuth + gateway switching, and launch routing.
//!
//! Supports all four transitions cleanly under one contract:
//! - Official OAuth ↔ Official OAuth (switching model families or official effort tiers)
//! - Official OAuth ↔ Managed Third-Party Gateway
//! - Managed Gateway ↔ Managed Gateway
//! - Manual / Automatic Compaction

use super::*;
use crate::host::agent_switch::official_agy::{self, CatalogLookup, OfficialCatalog};

pub(super) fn inspect(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    id: &str,
    session_cwd: &str,
    run: &str,
    status: &str,
    binding: Option<&ProviderBinding>,
    metadata: &Value,
    current: Option<AgentTarget>,
    result: &mut Value,
) -> Result<()> {
    if !ProviderConfigStore::AGY_MANAGED {
        result["reason"] = json!("unsupported");
        return Ok(());
    }

    // Self-heal a bound official card whose initial cold-boot OAuth check timed out:
    // if the live process is running on OFFICIAL transport with a confirmed conversation,
    // recover the OAuth identity on demand instead of leaving the card permanently locked.
    let live_official = owner.agy_live_official(id, run);
    let mut effective_metadata = metadata.clone();
    let mut original = current;
    if original.is_none()
        && binding.is_some()
        && effective_metadata["providerSource"].is_null()
        && let Some((live_model, live_window)) = &live_official
        && let Some((digest, _)) =
            official_agy::ensure_live_oauth_identity(owner, options, Path::new(session_cwd), id)
    {
        effective_metadata["agentOAuthIdentity"] = json!(digest);
        effective_metadata["agentOfficial"] =
            json!({"model": live_model, "contextWindow": live_window});
        effective_metadata["model"] = json!(live_model);
        original = Some(antigravity_launch::official_target(live_model));
        result["current"] = json!(original);
        result["model"] = json!(live_model);
    }

    let Some(original) = original else {
        result["reason"] = json!("unverified");
        return Ok(());
    };
    let official = original.source == antigravity_launch::OAUTH;

    let check = |owner: &mut ShellOwner| -> Result<(u64, Option<Option<u64>>, Option<(String, antigravity_launch::LaunchPlan)>)> {
        ensure!(result["revision"].is_u64(), "Unknown provider revision");
        let binding = owner.permission_binding(id)?.context("No identity")?;
        ensure!(
            owner.pending_antigravity_fork(id)?.is_none(),
            "Fork in progress"
        );
        check_history(
            owner,
            options,
            Path::new(session_cwd),
            &binding.provider_session_id,
        )?;
        let used = owner.antigravity_switch_usage(id, run)?;
        let mut gateway_capacity = None;
        if !official {
            let from = store.resolve_agent("antigravity", &original)?;
            if let Some(n) = effective_metadata["agentSharedWindow"].as_u64() {
                ensure!(
                    owner.agy_transport(
                        id,
                        run,
                        &binding.provider_session_id,
                        &original.model,
                        &from.endpoint_hash()
                    ) == Some(n),
                    "Original gateway unconfirmed"
                );
                gateway_capacity = Some(n.min(from.capacity));
            } else {
                gateway_capacity = Some(from.capacity);
            }
            ensure!(
                effective_metadata["agentEndpointHash"] == from.endpoint_hash()
                    && used < from.capacity,
                "Destination or capacity changed"
            );
        }
        let oauth_info = oauth_check_with_plan(
            owner,
            options,
            Path::new(session_cwd),
            id,
            run,
            &binding,
            &effective_metadata,
            &original,
            false,
        )
        .ok();
        let (limit, plan_and_digest) = match oauth_info {
            Some((cap, digest, plan)) => (
                Some(cap.map(|window| gateway_capacity.map_or(window, |n| n.min(window)))),
                Some((digest, plan)),
            ),
            None => (None, None),
        };
        ensure!(
            !official || limit.flatten().is_some(),
            "Unconfirmed subscription"
        );
        Ok((used, limit, plan_and_digest))
    };

    match check(owner) {
        Ok((used, limit, plan_and_digest)) => {
            let windows = match store.agy_catalog(&options.shell_home, false) {
                Ok(w)
                    if (!official || !w.contains_key(&original.model))
                        && effective_metadata["agentSharedWindow"]
                            .as_u64()
                            .is_none_or(|n| w.get(&original.model) == Some(&n)) =>
                {
                    w
                }
                _ => {
                    result["reason"] = json!("catalog-conflict");
                    return Ok(());
                }
            };
            for group in available_groups(result) {
                for model in group["models"].as_array_mut().into_iter().flatten() {
                    if let Some(n) = model["id"].as_str().and_then(|id| windows.get(id))
                        && let Some(capacity) = model["contextWindow"].as_u64()
                    {
                        model["contextWindow"] = json!(capacity.min(*n));
                    }
                }
            }
            if effective_metadata["agentCompaction"].is_object() {
                result["compactBlocked"] = json!(true);
                if status == "idle"
                    && let Some(binding) = binding
                    && let Ok(target) = serde_json::from_value::<AgentTarget>(
                        effective_metadata["agentCompaction"].clone(),
                    )
                    && let Ok((_, summary)) = compact_routes(
                        owner,
                        store,
                        id,
                        binding,
                        run,
                        result["revision"].as_u64().unwrap_or_default(),
                        &target,
                    )
                    && windows
                        .get(&summary.target.model)
                        .is_some_and(|n| *n > used)
                    && let Some(group) = result["groups"].as_array().and_then(|groups| {
                        groups.iter().find(|g| {
                            g["unavailable"] != true
                                && g["source"] == target.source
                                && g["providerId"] == target.provider_id
                                && (summary.is_managed_subscription() || g["endpoint"] == summary.endpoint)
                        })
                    })
                {
                    result["compact"] = json!({"manual":true,"target":target,"name":group["name"],"endpoint":group["endpoint"],"effort":summary.effort});
                    result["compactBlocked"] = json!(false);
                }
            }
            result["used"] = json!(used);
            if let Some(cap) = limit {
                result["officialWindowUnknown"] = json!(cap.is_none());
                let (catalog, catalog_loading) = match &plan_and_digest {
                    Some((digest, plan)) => {
                        if owner.agy_oauth_identity(id).as_deref() != Some(digest.as_str()) {
                            owner.confirm_agy_oauth(id, digest);
                        }
                        match official_agy::lookup_or_refresh_catalog(
                            plan,
                            &options.shell_home,
                            &options.data_root,
                            digest,
                        )
                        {
                            CatalogLookup::Ready(cat) => (Some(cat), false),
                            CatalogLookup::Loading => (None, true),
                            CatalogLookup::Unavailable => (None, false),
                        }
                    }
                    None => (None, false),
                };

                // Pick the active live official model (handles native `/model` switches inside agy!).
                let active_official_raw = if official {
                    live_official
                        .as_ref()
                        .map(|(m, _)| m.as_str())
                        .unwrap_or(original.model.as_str())
                } else {
                    ""
                };

                if official {
                    let cap = cap.context("Unknown official window")?;
                    result["currentName"] = json!(antigravity_launch::OFFICIAL);
                    if let Some(cat) = catalog.as_deref() {
                        let canonical = cat.canonical_slug(active_official_raw);
                        result["current"] = json!(antigravity_launch::official_target(canonical));
                        result["model"] = json!(cat.display_for(active_official_raw));
                    } else {
                        result["current"] =
                            json!(antigravity_launch::official_target(active_official_raw));
                        result["model"] = json!(active_official_raw);
                    }
                    for group in available_groups(result) {
                        for model in group["models"].as_array_mut().into_iter().flatten() {
                            if let Some(declared) =
                                model["contextWindow"].as_u64().filter(|n| *n > 0)
                            {
                                model["contextWindow"] = json!(cap.min(declared));
                            } else {
                                model["contextWindow"] = Value::Null;
                            }
                        }
                    }
                }

                let fallback_pair = if official {
                    Some((active_official_raw, cap))
                } else {
                    antigravity_launch::official_binding(&effective_metadata)
                        .map(|(m, _)| (m, cap))
                };
                official_agy::populate_official_group(
                    owner,
                    id,
                    result,
                    catalog.as_deref(),
                    catalog_loading,
                    official.then_some(active_official_raw),
                    fallback_pair,
                    false,
                    true,
                    used,
                    &windows,
                );
            }
        }
        Err(_) => {
            if official {
                result["current"] = Value::Null;
            }
            result["reason"] = json!("unavailable");
        }
    }
    Ok(())
}

pub(super) fn begin(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    session_id: &str,
    session_cwd: &str,
    request_id: u64,
    expected_run: &str,
    expected_binding: &str,
    revision: u64,
    target: AgentTarget,
    compact: bool,
) -> Result<PermissionChange> {
    ensure!(ProviderConfigStore::AGY_MANAGED, "Unsupported model switch");
    let binding = owner
        .permission_binding(session_id)?
        .context("No resumable identity")?;
    ensure!(
        binding.id == expected_binding && owner.pending_antigravity_fork(session_id)?.is_none(),
        "Session changed"
    );

    let live_official = owner.agy_live_official(session_id, expected_run);
    let mut effective_metadata = binding.metadata.clone();
    let mut original = agy_original(&effective_metadata)?;
    if original.is_none()
        && effective_metadata["providerSource"].is_null()
        && let Some((live_model, live_window)) = &live_official
        && let Some((digest, _)) = official_agy::ensure_live_oauth_identity(
            owner,
            options,
            Path::new(session_cwd),
            session_id,
        )
    {
        effective_metadata["agentOAuthIdentity"] = json!(digest);
        effective_metadata["agentOfficial"] =
            json!({"model": live_model, "contextWindow": live_window});
        effective_metadata["model"] = json!(live_model);
        original = Some(antigravity_launch::official_target(live_model));
    }
    let mut original = original.context("Unverified source or subscription")?;

    let windows = store.agy_catalog_for(&options.shell_home, &target, false)?;
    if let Some(n) = effective_metadata["agentSharedWindow"].as_u64() {
        let hash = effective_metadata["agentEndpointHash"]
            .as_str()
            .context("Missing managed endpoint")?;
        ensure!(
            owner.agy_transport(
                session_id,
                expected_run,
                &binding.provider_session_id,
                &original.model,
                hash
            ) == Some(n)
                && windows.get(&original.model) == Some(&n),
            "Original shared model or capacity changed"
        );
    }

    if compact {
        return begin_compact(
            owner,
            options,
            store,
            session_id,
            session_cwd,
            request_id,
            expected_run,
            revision,
            binding,
            &effective_metadata,
            original,
            target,
            windows,
        );
    }

    let official = original.source == antigravity_launch::OAUTH;
    let target_official = target.source == antigravity_launch::OAUTH;
    let used = owner.antigravity_switch_usage(session_id, expected_run)?;
    let allocated = assigned(store, "antigravity", &target)?;

    let mut target_official_display: Option<String> = None;
    let mut official_digest: Option<String> = None;
    let mut active_catalog: Option<std::sync::Arc<OfficialCatalog>> = None;

    let (from, to) = if official || target_official {
        let (limit, digest, plan) = oauth_check_with_plan(
            owner,
            options,
            Path::new(session_cwd),
            session_id,
            expected_run,
            &binding,
            &effective_metadata,
            &original,
            true,
        )?;
        official_digest = Some(digest.clone());
        if let CatalogLookup::Ready(cat) = official_agy::lookup_or_refresh_catalog(
            &plan,
            &options.shell_home,
            &options.data_root,
            &digest,
        ) {
            active_catalog = Some(cat);
        }

        if official {
            // Canonicalize `original` to the live official model slug if catalog knows it.
            let raw_model = live_official
                .as_ref()
                .map(|(m, _)| m.as_str())
                .unwrap_or(original.model.as_str());
            if let Some(cat) = active_catalog.as_deref() {
                original.model = cat.canonical_slug(raw_model).to_owned();
            }
        }
        ensure!(original != target, "Model already selected");

        if official && target_official {
            let cat = active_catalog
                .as_deref()
                .context("Official model list unavailable")?;
            let current_window = limit.context("Unknown official window")?;
            let (from_route, _) = official_agy::resolve_official_target(
                Some(cat),
                &effective_metadata,
                &original,
                Some(current_window),
            )?;
            let (to_route, display) = official_agy::resolve_official_target(
                Some(cat),
                &effective_metadata,
                &target,
                None,
            )?;
            target_official_display = display;
            ensure!(
                used < current_window && used < to_route.capacity,
                "Unsupported target or insufficient capacity"
            );
            (from_route, to_route)
        } else if official {
            let limit = limit.context("Unknown official window")?;
            ensure!(used < limit, "Unsupported target or insufficient capacity");
            let (route, _) = store.switch_routes("antigravity", revision, &target, &target)?;
            let (native, _) = official_agy::resolve_official_target(
                active_catalog.as_deref(),
                &effective_metadata,
                &original,
                Some(limit),
            )?;
            (native, route)
        } else {
            let (route, _) = store.switch_routes("antigravity", revision, &original, &original)?;
            let (native, display) = official_agy::resolve_official_target(
                active_catalog.as_deref(),
                &effective_metadata,
                &target,
                limit,
            )?;
            target_official_display = display;
            ensure!(
                used < native.capacity,
                "Unsupported target or insufficient capacity"
            );
            (route, native)
        }
    } else {
        ensure!(original != target, "Model already selected");
        store.switch_routes("antigravity", revision, &original, &target)?
    };

    ensure!(
        used < effective_capacity(&windows, &from)?.min(effective_capacity(&windows, &to)?),
        "Insufficient shared window capacity"
    );
    let original_endpoint = from.endpoint_hash();
    ensure!(
        (official && effective_metadata["agentEndpointHash"].is_null())
            || effective_metadata["agentEndpointHash"] == original_endpoint,
        "Original destination changed"
    );
    ensure!(
        used < from.capacity && used < to.capacity,
        "Not enough context capacity"
    );
    check_history(
        owner,
        options,
        Path::new(session_cwd),
        &binding.provider_session_id,
    )?;

    // Remember the active official family's effort when leaving an official model so
    // switching Neon (low) → Carbon → Neon restores `low`.
    if official
        && let Some(cat) = active_catalog.as_deref()
        && let Some(entry) = cat.find(&original.model)
        && let Some(level) = &entry.effort
    {
        let family_target = AgentTarget {
            source: antigravity_launch::OAUTH.into(),
            provider_id: String::new(),
            model: entry.family_id.clone(),
        };
        owner.remember_effort(session_id, "antigravity", &family_target, Some(level))?;
    }
    if target_official
        && let Some(cat) = active_catalog.as_deref()
        && let Some(entry) = cat.find(&target.model)
        && let Some(level) = &entry.effort
    {
        let family_target = AgentTarget {
            source: antigravity_launch::OAUTH.into(),
            provider_id: String::new(),
            model: entry.family_id.clone(),
        };
        owner.remember_effort(session_id, "antigravity", &family_target, Some(level))?;
    }

    let mode = AntigravityPermission::from_saved(
        effective_metadata["permissionMode"]
            .as_str()
            .unwrap_or_default(),
    );
    if let Some(row) = &allocated {
        ensure!(
            row.endpoint == to.endpoint
                && row
                    .context_window
                    .is_none_or(|n| windows.get(&target.model) == Some(&n) && used < n),
            "Antigravity assignment changed"
        );
    }
    let active = if official {
        from
    } else {
        store
            .agent_launch("antigravity", Some(&effective_metadata))?
            .context("Missing current route")?
    };
    let to = card_route(
        owner,
        store,
        session_id,
        "antigravity",
        &active,
        allocated.unwrap_or(to),
    )?;
    let mut requested_settings = to.binding();
    if target_official {
        let mut official_meta = json!({
            "model": to.target.model,
            "contextWindow": to.capacity,
        });
        if let Some(label) = &target_official_display {
            official_meta["displayName"] = json!(label);
            requested_settings["expectedModelDisplay"] = json!(label);
        }
        requested_settings["agentOfficial"] = official_meta;
        if let Some(digest) = &official_digest {
            requested_settings["agentOAuthIdentity"] = json!(digest);
        }
    }
    let switch = ModelSwitch {
        requested_settings,
        request_id,
        original,
        requested: target,
        original_endpoint,
        requested_endpoint: to.endpoint_hash(),
        fresh_original: None,
        reverting: false,
        compact: None,
        checkpoint: None,
    };
    ensure!(
        store.agy_catalog_for(&options.shell_home, &switch.requested, true)? == windows,
        "Model catalog changed"
    );
    let stop = owner.stop_for_provider_relaunch(session_id)?;
    let mut binding = binding;
    if let Some(digest) = official_digest {
        binding.metadata["agentOAuthIdentity"] = json!(digest);
    }
    if binding.metadata["agentOfficial"].is_null() && effective_metadata["agentOfficial"].is_object()
    {
        binding.metadata["agentOfficial"] = effective_metadata["agentOfficial"].clone();
    }
    Ok(PermissionChange {
        claude_carry: None,
        fresh_route: None,
        profile: LaunchProfile::Antigravity,
        binding: Some(binding),
        mode: mode.as_str().into(),
        switch: Some(switch),
        phase: PermissionPhase::Stopping(Some(stop)),
    })
}

fn effective_capacity(windows: &BTreeMap<String, u64>, route: &AgentRoute) -> Result<u64> {
    if route.target.source == antigravity_launch::OAUTH {
        ensure!(
            !windows.contains_key(&route.target.model),
            "Official model ID conflicts with gateway"
        );
        return Ok(route.capacity);
    }
    Ok(route
        .capacity
        .min(*windows.get(&route.target.model).context("Missing model")?))
}

#[allow(clippy::too_many_arguments)]
fn begin_compact(
    owner: &mut ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    session_id: &str,
    session_cwd: &str,
    request_id: u64,
    expected_run: &str,
    revision: u64,
    binding: ProviderBinding,
    effective_metadata: &Value,
    original: AgentTarget,
    target: AgentTarget,
    windows: BTreeMap<String, u64>,
) -> Result<PermissionChange> {
    if original.source == antigravity_launch::OAUTH {
        oauth_check_with_plan(
            owner,
            options,
            Path::new(session_cwd),
            session_id,
            expected_run,
            &binding,
            effective_metadata,
            &original,
            true,
        )?
        .0
        .context("Unknown subscription")?;
    }
    let (run, status) = owner.model_card_status(session_id)?;
    ensure!(
        run == expected_run && status == "idle" && binding.resumable,
        "Compaction requires an idle original card"
    );
    let cwd = Path::new(session_cwd);
    check_history(owner, options, cwd, &binding.provider_session_id)?;
    let (from, summary) =
        compact_routes(owner, store, session_id, &binding, &run, revision, &target)?;
    let mut environment = owner.launch_environment();
    environment.insert("HOME".into(), options.shell_home.as_os_str().to_owned());
    let used = owner.antigravity_switch_usage(session_id, &run)?;
    ensure!(
        used < effective_capacity(&windows, &from)?.min(effective_capacity(&windows, &summary)?),
        "Summary window too small"
    );
    ensure!(
        store.agy_catalog_for(&options.shell_home, &target, true)? == windows,
        "Model catalog changed"
    );
    let home = options.shell_home.clone();
    let requested_endpoint = summary.endpoint_hash();
    let plan = antigravity_launch::prepare_with_access(
        antigravity_launch::LaunchInput {
            cwd,
            settings_path: None,
            model: None,
            permission: AntigravityPermission::Default,
            mode: AntigravityMode::Resume(binding.provider_session_id.clone()),
            inherited_environment: environment,
            run_environment: Default::default(),
        },
        Some(summary),
        owner.subscription_access(),
    )?;
    let switch = ModelSwitch {
        original_endpoint: from.endpoint_hash(),
        requested_settings: Value::Null,
        original,
        requested: target,
        requested_endpoint,
        request_id,
        fresh_original: None,
        reverting: true,
        compact: Some(agy_compact::Job {
            plan,
            home,
            windows,
        }),
        checkpoint: Some(false),
    };
    let mode = AntigravityPermission::from_saved(
        effective_metadata["permissionMode"]
            .as_str()
            .unwrap_or_default(),
    );
    let stop = owner.stop_for_provider_relaunch(session_id)?;
    Ok(PermissionChange {
        claude_carry: None,
        fresh_route: None,
        profile: LaunchProfile::Antigravity,
        binding: Some(binding),
        mode: mode.as_str().into(),
        switch: Some(switch),
        phase: PermissionPhase::Stopping(Some(stop)),
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn oauth_check_with_plan(
    owner: &ShellOwner,
    options: &LaunchOptions,
    cwd: &Path,
    session: &str,
    run: &str,
    binding: &ProviderBinding,
    effective_metadata: &Value,
    from: &AgentTarget,
    require_live: bool,
) -> Result<(Option<u64>, String, antigravity_launch::LaunchPlan)> {
    use antigravity_launch as agy;
    ensure!(ProviderConfigStore::AGY_MANAGED, "Unverified platform");
    let official = from.source == agy::OAUTH;
    let hash = if official {
        agy::endpoint_hash(agy::OFFICIAL)
    } else {
        effective_metadata["agentEndpointHash"]
            .as_str()
            .context("Missing gateway")?
            .into()
    };
    let live = if official {
        owner
            .agy_transport(session, run, &binding.provider_session_id, &from.model, &hash)
            .or_else(|| owner.agy_live_official(session, run).map(|(_, w)| w))
            .context("Source or version unconfirmed")?
    } else {
        owner
            .agy_transport(session, run, &binding.provider_session_id, &from.model, &hash)
            .context("Source or version unconfirmed")?
    };
    let mut environment = owner.launch_environment();
    ensure!(
        antigravity_catalog::catalog_root(&options.shell_home, &environment)
            == options.shell_home.join(".gemini/antigravity-cli"),
        "Unknown profile"
    );
    environment.insert("HOME".into(), options.shell_home.clone().into_os_string());
    let plan = agy::prepare(agy::LaunchInput {
        cwd,
        settings_path: None,
        model: None,
        permission: AntigravityPermission::Default,
        mode: AntigravityMode::Resume(binding.provider_session_id.clone()),
        inherited_environment: environment,
        run_environment: Default::default(),
    })?;
    let owner_digest = owner.agy_oauth_identity(session);
    let known = effective_metadata["agentOAuthIdentity"]
        .as_str()
        .or(owner_digest.as_deref());
    let digest = if require_live {
        official_agy::live_oauth_identity(&plan, &options.shell_home)
    } else {
        official_agy::lookup_oauth_identity(&plan, &options.shell_home, &options.data_root, known)
    }
    .context("Google OAuth unavailable")?;
    let Some((model, window)) = agy::official_binding(effective_metadata) else {
        return Ok((None, digest, plan));
    };
    ensure!(
        effective_metadata["agentOAuthIdentity"] == digest
            || agy::recoverable_google_binding(effective_metadata, &options.shell_home),
        "Google OAuth identity unconfirmed"
    );
    // Allow live native `/model` changes on an official card while keeping strict
    // window verification when unchanged.
    if official && agy::matches_official_model(effective_metadata, model, &from.model) {
        ensure!(live == window, "Official binding changed");
    }
    Ok((Some(window.min(live)), digest, plan))
}
