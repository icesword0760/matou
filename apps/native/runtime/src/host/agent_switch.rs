//! A confirmed switch borrows the host's exclusive restart slot. It never
//! changes permission settings, sends terminal input or creates a conversation.
use super::*;
use matou_native_core::provider_config::AgentRoute;

pub(super) struct ModelSwitch {
    pub request_id: u64,
    original: AgentTarget,
    requested: AgentTarget,
    original_endpoint: String,
    pub original_effort: Option<String>,
    requested_endpoint: String,
    pub reverting: bool,
    pub compact: Option<agy_compact::Job>,
    pub checkpoint: Option<bool>,
}

pub(super) fn bound_target(metadata: &Value) -> Result<Option<AgentTarget>> {
    if metadata.get("providerSource").is_none() && metadata.get("agentEndpointHash").is_none() {
        return Ok(None);
    }
    Ok(Some(AgentTarget {
        source: metadata["providerSource"]
            .as_str()
            .context("Missing source")?
            .into(),
        provider_id: metadata["providerConfigId"]
            .as_str()
            .context("Missing provider")?
            .into(),
        model: metadata["model"]
            .as_str()
            .context("Missing bound model")?
            .into(),
    }))
}

impl ModelSwitch {
    pub fn begin(
        owner: &mut ShellOwner,
        options: &LaunchOptions,
        store: &ProviderConfigStore,
        session_id: &str,
        request_id: u64,
        expected_run: &str,
        expected_binding: &str,
        revision: u64,
        target: AgentTarget,
        compact: bool,
    ) -> Result<PermissionChange> {
        let session = owner.session(session_id)?.context("Missing session")?;
        ensure!(
            !compact || session.kind == "antigravity",
            "Unsupported compaction"
        );
        if session.kind == "codex" {
            let binding = owner
                .codex_binding(session_id)?
                .context("Missing Codex binding")?;
            ensure!(binding.id == expected_binding, "Codex binding changed");
            let (route, used) = codex_preflight(owner, store, session_id, expected_run, &binding)
                .context("Unsupported model switch")?;
            let (_, next) = store.switch_routes("codex", revision, &route.target, &target)?;
            ensure!(
                codex_pair(&route, &target)
                    && route.endpoint == next.endpoint
                    && codex_fits(&route, next.capacity, used),
                "Codex destination not verified"
            );
            let mode = binding.metadata["permissionMode"]
                .as_str()
                .context("Permission unknown")?
                .to_string();
            let switch = Self {
                request_id,
                original_endpoint: route.endpoint_hash(),
                requested_endpoint: next.endpoint_hash(),
                original: route.target,
                requested: target,
                original_effort: route.effort,
                reverting: false,
                compact: None,
                checkpoint: None,
            };
            let stop = owner.stop_for_provider_relaunch(session_id)?;
            return Ok(PermissionChange {
                profile: LaunchProfile::Codex,
                binding: Some(binding),
                mode,
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        if session.kind == "claude-code" {
            let binding = owner
                .claude_binding(session_id)?
                .context("Missing Claude binding")?;
            ensure!(binding.id == expected_binding, "Claude binding changed");
            let (from, used, projection) = claude_preflight(
                owner,
                session_id,
                expected_run,
                &binding,
                Path::new(&session.cwd),
            )
            .context("Unsupported model switch")?;
            let (a, b) = store.switch_routes("claude-code", revision, &from, &target)?;
            ensure!(
                from.provider_id != target.provider_id
                    && a.endpoint.trim_end_matches('/') != b.endpoint.trim_end_matches('/'),
                "Use native picker within a provider"
            );
            let stamp = |route: &AgentRoute| {
                claude_stamp(&projection, route, used).context("Unconfirmed Claude role")
            };
            let switch = Self {
                request_id,
                original_endpoint: stamp(&a)?,
                requested_endpoint: stamp(&b)?,
                original: from,
                requested: target,
                original_effort: None,
                reverting: false,
                compact: None,
                checkpoint: None,
            };
            let mode = binding.metadata["permissionMode"]
                .as_str()
                .context("Permission unknown")?
                .to_owned();
            let stop = owner.stop_for_provider_relaunch(session_id)?;
            return Ok(PermissionChange {
                profile: LaunchProfile::ClaudeCode,
                binding: Some(binding),
                mode,
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        if session.kind == "dsh" {
            let binding = owner.dsh_binding(session_id)?.context("No DSH binding")?;
            ensure!(binding.id == expected_binding, "DSH binding changed");
            let (from, used) = dsh_preflight(
                owner,
                store,
                session_id,
                expected_run,
                &binding,
                Path::new(&session.cwd),
            )
            .map_err(|_| anyhow::anyhow!("Unsupported model switch"))?;
            let (_, to) = store.switch_routes("dsh", revision, &from.target, &target)?;
            ensure!(
                (from.target.source != target.source
                    || from.target.provider_id != target.provider_id)
                    && from.endpoint.trim_end_matches('/') != to.endpoint.trim_end_matches('/'),
                "DSH same-source switching unavailable"
            );
            let requested = dsh_route(store, &binding.metadata, target.clone())?;
            ensure!(
                requested.endpoint == to.endpoint
                    && dsh_fits(used, requested.context_window.unwrap_or(to.capacity)),
                "DSH destination or capacity changed"
            );
            let switch = Self {
                request_id,
                original_endpoint: from.endpoint_hash(),
                requested_endpoint: to.endpoint_hash(),
                original: from.target,
                requested: target,
                original_effort: from.effort,
                reverting: false,
                compact: None,
                checkpoint: None,
            };
            let stop = owner.stop_for_provider_relaunch(session_id)?;
            return Ok(PermissionChange {
                profile: LaunchProfile::Dsh,
                binding: Some(binding),
                mode: String::new(),
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        ensure!(session.kind == "antigravity", "Unsupported model switch");
        let binding = owner
            .permission_binding(session_id)?
            .context("No resumable identity")?;
        ensure!(
            binding.id == expected_binding && owner.pending_antigravity_fork(session_id)?.is_none(),
            "Session changed"
        );
        let original =
            agy_original(&binding.metadata)?.context("Unverified source or subscription")?;
        let windows = store.agy_catalog(&options.shell_home, false)?;
        if let Some(n) = binding.metadata["agentSharedWindow"].as_u64() {
            let hash = binding.metadata["agentEndpointHash"]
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
        let effective = |route: &AgentRoute| -> Result<u64> {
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
        };
        if compact {
            if original.source == antigravity_launch::OAUTH {
                oauth_check(
                    owner,
                    options,
                    Path::new(&session.cwd),
                    session_id,
                    expected_run,
                    &binding,
                    &original,
                )?
                .context("Unknown subscription")?;
            }
            let (run, status) = owner.model_card_status(session_id)?;
            ensure!(
                run == expected_run && status == "idle" && binding.resumable,
                "Compaction requires an idle original card"
            );
            let cwd = Path::new(&session.cwd);
            check_history(owner, options, cwd, &binding.provider_session_id)?;
            let (from, summary) =
                compact_routes(owner, store, session_id, &binding, &run, revision, &target)?;
            let mut environment = owner.launch_environment();
            environment.insert("HOME".into(), options.shell_home.as_os_str().to_owned());
            let used = owner.antigravity_switch_usage(session_id, &run)?;
            ensure!(
                used < effective(&from)?.min(effective(&summary)?),
                "Summary window too small"
            );
            ensure!(
                store.agy_catalog(&options.shell_home, true)? == windows,
                "Model catalog changed"
            );
            let home = options.shell_home.clone();
            let requested_endpoint = summary.endpoint_hash();
            let plan = antigravity_launch::prepare_routed(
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
            )?;
            let switch = Self {
                original_endpoint: from.endpoint_hash(),
                original_effort: from.effort,
                original,
                requested: target,
                requested_endpoint,
                request_id,
                reverting: true,
                compact: Some(agy_compact::Job {
                    plan,
                    home,
                    windows,
                }),
                checkpoint: Some(false),
            };
            let mode = AntigravityPermission::from_saved(
                binding.metadata["permissionMode"]
                    .as_str()
                    .unwrap_or_default(),
            );
            let stop = owner.stop_for_provider_relaunch(session_id)?;
            return Ok(PermissionChange {
                profile: LaunchProfile::Antigravity,
                binding: Some(binding),
                mode: mode.as_str().into(),
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        ensure!(original != target, "Model already selected");
        let used = owner.antigravity_switch_usage(session_id, expected_run)?;
        let official = original.source == antigravity_launch::OAUTH;
        let (from, to) = if official || target.source == antigravity_launch::OAUTH {
            ensure!(
                official != (target.source == antigravity_launch::OAUTH),
                "Use native /model"
            );
            let limit = oauth_check(
                owner,
                options,
                Path::new(&session.cwd),
                session_id,
                expected_run,
                &binding,
                &original,
            )?
            .context("Unknown official window")?;
            let gateway = if official { &target } else { &original };
            ensure!(used < limit, "Unsupported target or insufficient capacity");
            let (route, _) = store.switch_routes("antigravity", revision, gateway, gateway)?;
            let subscription = if official { &original } else { &target };
            let native = official_route(subscription.clone(), &binding.metadata)?;
            if official {
                (native, route)
            } else {
                (route, native)
            }
        } else {
            store.switch_routes("antigravity", revision, &original, &target)?
        };
        ensure!(
            used < effective(&from)?.min(effective(&to)?),
            "Insufficient shared window capacity"
        );
        let original_endpoint = antigravity_launch::endpoint_hash(&from.endpoint);
        ensure!(
            (official && binding.metadata["agentEndpointHash"].is_null())
                || binding.metadata["agentEndpointHash"] == original_endpoint,
            "Original destination changed"
        );
        ensure!(
            used < from.capacity && used < to.capacity,
            "Not enough context capacity"
        );
        check_history(
            owner,
            options,
            Path::new(&session.cwd),
            &binding.provider_session_id,
        )?;
        let mode = AntigravityPermission::from_saved(
            binding.metadata["permissionMode"]
                .as_str()
                .unwrap_or_default(),
        );
        let original_effort = if official {
            None
        } else {
            store
                .agent_launch("antigravity", Some(&binding.metadata))?
                .context("Missing original route")?
                .effort
        };
        let switch = Self {
            original_effort,
            request_id,
            original,
            requested: target,
            original_endpoint,
            requested_endpoint: antigravity_launch::endpoint_hash(&to.endpoint),
            reverting: false,
            compact: None,
            checkpoint: None,
        };
        ensure!(
            store.agy_catalog(&options.shell_home, true)? == windows,
            "Model catalog changed"
        );
        let stop = owner.stop_for_provider_relaunch(session_id)?;
        Ok(PermissionChange {
            profile: LaunchProfile::Antigravity,
            binding: Some(binding),
            mode: mode.as_str().into(),
            switch: Some(switch),
            phase: PermissionPhase::Stopping(Some(stop)),
        })
    }

    pub fn selected(&self) -> (&AgentTarget, &str) {
        if self.reverting {
            (&self.original, &self.original_endpoint)
        } else {
            (&self.requested, &self.requested_endpoint)
        }
    }

    pub fn result(&self, session: &str, state: &str) -> Value {
        let state = match (self.checkpoint, state) {
            (Some(_), "switching") => "compacting",
            (Some(true), "restored") => "compacted",
            (Some(false), "restored") => "compact-unconfirmed",
            (Some(_), "unconfirmed") => "compact-restore-failed",
            _ => state,
        };
        let mut result = json!({"sessionId":session,"requestId":self.request_id,"state":state,
            "deliveryConfirmed":false});
        if matches!(state, "restored" | "switched") {
            result["target"] = json!(self.selected().0);
        }
        result
    }
}

pub(super) fn route_for_launch(
    store: &ProviderConfigStore,
    metadata: &Value,
    mode: &AntigravityMode,
    switch: Option<(AgentTarget, String, Option<String>)>,
    fresh_default: bool,
) -> Result<Option<AgentRoute>> {
    if let Some((target, hash, effort)) = switch {
        ensure!(
            matches!(mode, AntigravityMode::Resume(_)),
            "Switch requires original conversation"
        );
        if target.source == antigravity_launch::OAUTH {
            ensure!(
                hash == antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL),
                "Official destination changed"
            );
            return Ok(Some(official_route(target, metadata)?));
        }
        if bound_target(metadata)?.as_ref() == Some(&target) {
            ensure!(
                metadata["agentEndpointHash"] == hash,
                "Original provider changed"
            );
            return store.agent_launch("antigravity", Some(metadata));
        }
        let route = store.preview_agent_choice(
            "antigravity",
            &matou_native_core::provider_config::AgentChoice {
                target,
                effort,
                context_window: None,
                compaction_effort: None,
                compact_at: None,
                compaction: None,
            },
        )?;
        ensure!(
            antigravity_launch::endpoint_hash(&route.endpoint) == hash,
            "Destination changed"
        );
        return Ok(Some(route));
    }
    if metadata["providerSource"] == antigravity_launch::OAUTH {
        ensure!(
            metadata["agentEndpointHash"]
                == antigravity_launch::endpoint_hash(antigravity_launch::OFFICIAL),
            "Unverified official binding"
        );
        return Ok(Some(official_route(
            bound_target(metadata)?.context("No official binding")?,
            metadata,
        )?));
    }
    if bound_target(metadata)?.is_some() {
        return store.agent_launch("antigravity", Some(metadata));
    }
    if metadata["agentCompaction"].is_object() && matches!(mode, AntigravityMode::Resume(_)) {
        let target = agy_original(metadata)?.context("Official primary not confirmed")?;
        return Ok(Some(official_route(target, metadata)?));
    }
    if fresh_default {
        return store.agent_default("antigravity");
    }
    Ok(None)
}

// Defaults can change while older cards still need their own destination.
pub(super) fn ensure_unbound(root: &Path, source: &str, provider_id: &str) -> Result<()> {
    let path = root.join("matou.sqlite");
    if !path.try_exists()? {
        return Ok(());
    }
    let db = startup::open_read_only(&path)?;
    let claude_id = matou_native_core::provider_config::claude_reference(source, provider_id);
    let preferences = read_claude_role_launch_preferences(&db);
    ensure!(
        !preferences
            .assignments
            .values()
            .any(|a| a.provider_id == claude_id)
            && preferences
                .web_search
                .as_ref()
                .is_none_or(|a| a.provider_id != claude_id)
            && preferences.compaction["providerId"] != claude_id,
        "Provider is referenced by Claude preferences"
    );
    let used: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM provider_bindings
         WHERE resume_state <> 'expired' AND CASE WHEN json_valid(metadata_json) THEN
            (coalesce(json_extract(metadata_json,'$.providerSource'),provider)=?1
             AND json_extract(metadata_json,'$.providerConfigId')=?2)
            OR (json_extract(metadata_json,'$.agentCompaction.source')=?1
                AND json_extract(metadata_json,'$.agentCompaction.providerId')=?2)
            OR (provider='claude-code' AND json_extract(metadata_json,'$.providerConfigId')=?3)
            ELSE 0 END)",
        [source, provider_id, &claude_id],
        |row| row.get(0),
    )?;
    ensure!(!used, "Provider is referenced by a saved session");
    Ok(())
}

impl ModelSwitch {
    pub fn references(&self, source: &str, id: &str) -> bool {
        [&self.requested, &self.original]
            .into_iter()
            .any(|t| t.source == source && t.provider_id == id)
    }
}

pub(super) fn check_edit(root: &Path, store: &ProviderConfigStore, input: &Value) -> Result<()> {
    let (Some(source), Some(id)) = (input["cli"].as_str(), input["id"].as_str()) else {
        return Ok(());
    };
    let snapshot = store.snapshot()?;
    let Some(row) = snapshot["providers"][source]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == id))
    else {
        return Ok(());
    };
    let removes_model = input["agentCatalogs"].as_object().is_some_and(|changes| {
        changes.iter().any(|(agent, catalog)| {
            let old = &row["agentCatalogs"][agent];
            old.is_object()
                && (old["protocol"] != catalog["protocol"]
                    || old["models"].as_array().is_some_and(|models| {
                        models.iter().any(|model| {
                            !catalog["models"]
                                .as_array()
                                .is_some_and(|new| new.contains(model))
                        })
                    }))
        })
    });
    if removes_model
        || input
            .get("endpoint")
            .is_some_and(|url| *url != row["endpoint"])
    {
        ensure_unbound(root, source, id)?;
    }
    Ok(())
}

/// Build a credential-free view from the same catalog revision that the
/// restart will check. OAuth eligibility uses local CLI status, never a prompt.
pub(super) fn inspect(
    owner: &ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    id: &str,
) -> Result<Value> {
    let session = owner.session(id)?.context("Session unavailable")?;
    let agent = session.kind.as_str();
    let binding = match agent {
        "antigravity" => owner.antigravity_binding(id)?,
        "claude-code" => owner.claude_binding(id)?,
        "codex" => owner.codex_binding(id)?,
        "dsh" => owner.dsh_binding(id)?,
        _ => bail!("Not an agent session"),
    };
    let (run, status) = owner.model_card_status(id)?;
    let metadata = binding
        .as_ref()
        .map(|b| &b.metadata)
        .unwrap_or(&Value::Null);
    let current = if agent == "antigravity" {
        agy_original(metadata)?
    } else {
        bound_target(metadata)?
    };
    let mut result = store.agent_model_menu(agent, metadata)?;
    result["agent"] = json!(agent);
    result["runId"] = json!(run);
    result["workStatus"] = json!(status);
    result["bindingId"] = json!(binding.as_ref().map(|b| &b.id));
    result["current"] = json!(current);
    result["model"] = json!(metadata["model"].as_str());
    if agent == "claude-code"
        && let Some(binding) = binding.as_ref()
        && let Some((provider, model)) =
            owner.claude_live_role(id, &run, &binding.provider_session_id)
    {
        let live = store.agent_model_menu(agent, &json!({"providerConfigId":provider}))?;
        if live["revision"] == result["revision"] && live["currentName"].is_string() {
            result["currentName"] = live["currentName"].clone();
            result["resolvedRoleModel"] = json!(model);
            if let Some(group) = result["groups"].as_array().and_then(|groups| {
                groups.iter().find(|g| {
                    g["source"]
                        .as_str()
                        .zip(g["providerId"].as_str())
                        .is_some_and(|(source, id)| {
                            matou_native_core::provider_config::claude_reference(source, id)
                                == provider
                        })
                })
            }) {
                result["current"] = json!({"source":group["source"],"providerId":group["providerId"],"model":model});
            }
        }
    }
    // A PTY cannot attest to a CLI's unsent editor buffer.
    result["draftSafe"] = json!(false);
    if agent == "claude-code"
        && let Some(binding) = &binding
        && let Some(revision) = result["revision"].as_u64()
        && let Some((from, used, projection)) =
            claude_preflight(owner, id, &run, binding, Path::new(&session.cwd))
        && result["current"] == json!(from)
        && let Ok(original) = store.resolve_agent(agent, &from)
        && claude_stamp(&projection, &original, used).is_some()
    {
        result["used"] = json!(used);
        result["currentEndpoint"] = json!(original.endpoint);
        for group in result["groups"].as_array_mut().into_iter().flatten() {
            let provider = group["providerId"].as_str().unwrap_or("").to_owned();
            if group["source"] != "claude-code" || provider == from.provider_id {
                continue;
            }
            for model in group["models"].as_array_mut().into_iter().flatten() {
                let target = AgentTarget {
                    source: agent.into(),
                    provider_id: provider.clone(),
                    model: model["id"].as_str().unwrap_or("").into(),
                };
                if let Some(role) = claude_role(projection.role_assignments(), &target)
                    && let Ok((_, route)) = store.switch_routes(agent, revision, &from, &target)
                    && route.endpoint.trim_end_matches('/')
                        != original.endpoint.trim_end_matches('/')
                    && claude_stamp(&projection, &route, 0).is_some()
                {
                    model["role"] = json!(role);
                    model["fits"] = json!(claude_stamp(&projection, &route, used).is_some());
                }
            }
        }
        return Ok(result);
    }
    if agent == "codex"
        && let Some(binding) = binding.as_ref()
        && let Some((route, used)) = codex_preflight(owner, store, id, &run, binding)
    {
        result["currentEndpoint"] = json!(route.endpoint);
        result["used"] = json!(used);
        for group in result["groups"].as_array_mut().into_iter().flatten() {
            if group["source"] != route.target.source
                || group["providerId"] != route.target.provider_id
                || group["endpoint"] != route.endpoint
            {
                continue;
            }
            for model in group["models"].as_array_mut().into_iter().flatten() {
                let mut target = route.target.clone();
                target.model = model["id"].as_str().unwrap_or_default().into();
                if codex_pair(&route, &target)
                    && let Some(cap) = model["contextWindow"].as_u64()
                {
                    model["fits"] = json!(codex_fits(&route, cap, used));
                }
            }
        }
        return Ok(result);
    }
    if agent == "dsh" {
        if !crate::dsh_launch::silent_resume(&owner.launch_environment()) {
            result["reason"] = json!("unsupported");
            result["autoRecapUnverified"] = json!(true);
            return Ok(result);
        }
        if let Some(binding) = binding.as_ref()
            && let Ok((route, used)) =
                dsh_preflight(owner, store, id, &run, binding, Path::new(&session.cwd))
        {
            result["used"] = json!(used);
            result["currentEndpoint"] = json!(route.endpoint);
            for group in result["groups"].as_array_mut().into_iter().flatten() {
                for model in group["models"].as_array_mut().into_iter().flatten() {
                    model["fits"] = json!(model["contextWindow"].as_u64().is_some_and(|cap| {
                        let window = route.context_window.unwrap_or(cap);
                        window <= cap && dsh_fits(used, window)
                    }));
                }
            }
            return Ok(result);
        }
    }
    if agent != "antigravity" {
        result["reason"] = json!("unsupported");
        return Ok(result);
    }
    let Some(original) = current else {
        result["reason"] = json!("unverified");
        return Ok(result);
    };
    let official = original.source == antigravity_launch::OAUTH;
    let check = || -> Result<(u64, Option<Option<u64>>)> {
        ensure!(result["revision"].is_u64(), "Unknown provider revision");
        let binding = owner.permission_binding(id)?.context("No identity")?;
        ensure!(
            owner.pending_antigravity_fork(id)?.is_none(),
            "Fork in progress"
        );
        check_history(
            owner,
            options,
            Path::new(&session.cwd),
            &binding.provider_session_id,
        )?;
        let used = owner.antigravity_switch_usage(id, &run)?;
        let mut gateway_capacity = None;
        if !official {
            let from = store.resolve_agent(agent, &original)?;
            if let Some(n) = metadata["agentSharedWindow"].as_u64() {
                ensure!(
                    owner.agy_transport(
                        id,
                        &run,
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
                metadata["agentEndpointHash"] == from.endpoint_hash() && used < from.capacity,
                "Destination or capacity changed"
            );
        }
        let limit = oauth_check(
            owner,
            options,
            Path::new(&session.cwd),
            id,
            &run,
            &binding,
            &original,
        )
        .ok()
        .map(|cap| cap.map(|window| gateway_capacity.map_or(window, |n| n.min(window))));
        ensure!(
            !official || limit.flatten().is_some(),
            "Unconfirmed subscription"
        );
        Ok((used, limit))
    };
    match check() {
        Ok((used, limit)) => {
            let windows = match store.agy_catalog(&options.shell_home, false) {
                Ok(w)
                    if (!official || !w.contains_key(&original.model))
                        && metadata["agentSharedWindow"]
                            .as_u64()
                            .is_none_or(|n| w.get(&original.model) == Some(&n)) =>
                {
                    w
                }
                _ => {
                    result["reason"] = json!("catalog-conflict");
                    return Ok(result);
                }
            };
            for group in result["groups"].as_array_mut().into_iter().flatten() {
                for model in group["models"].as_array_mut().into_iter().flatten() {
                    model["contextWindow"] =
                        json!(model["id"].as_str().and_then(|id| windows.get(id)));
                }
            }
            if metadata["agentCompaction"].is_object() {
                result["compactBlocked"] = json!(true);
                if status == "idle"
                    && let Some(binding) = binding.as_ref()
                    && let Ok(target) =
                        serde_json::from_value::<AgentTarget>(metadata["agentCompaction"].clone())
                    && let Ok((_, summary)) = compact_routes(
                        owner,
                        store,
                        id,
                        binding,
                        &run,
                        result["revision"].as_u64().unwrap_or_default(),
                        &target,
                    )
                    && windows
                        .get(&summary.target.model)
                        .is_some_and(|n| *n > used)
                    && let Some(group) = result["groups"].as_array().and_then(|groups| {
                        groups.iter().find(|g| {
                            g["source"] == target.source
                                && g["providerId"] == target.provider_id
                                && g["endpoint"] == summary.endpoint
                        })
                    })
                {
                    result["compact"] = json!({"manual":true,"target":target,"name":group["name"],"endpoint":summary.endpoint,"effort":summary.effort});
                    result["compactBlocked"] = json!(false);
                }
            }
            result["used"] = json!(used);
            if let Some(cap) = limit {
                result["officialWindowUnknown"] = json!(cap.is_none());
                if official {
                    let cap = cap.context("Unknown official window")?;
                    result["currentName"] = json!(antigravity_launch::OFFICIAL);
                    for group in result["groups"].as_array_mut().into_iter().flatten() {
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
                let models = antigravity_launch::official_binding(metadata)
                    .map(|(model, _)| json!({"id":model,"contextWindow":cap}))
                    .into_iter()
                    .collect::<Vec<_>>();
                result["groups"].as_array_mut().context("No catalog")?.push(json!({
                    "source":antigravity_launch::OAUTH,"providerId":"","name":antigravity_launch::OFFICIAL,
                    "endpoint":antigravity_launch::OFFICIAL,"models":models
                }));
            }
        }
        Err(_) => {
            if official {
                result["current"] = Value::Null;
            }
            result["reason"] = json!("unavailable");
        }
    }
    Ok(result)
}

pub(super) fn auto_offer(
    owner: &ShellOwner,
    options: &LaunchOptions,
    store: &ProviderConfigStore,
    id: &str,
    turn: u64,
) -> Result<Value> {
    let binding = owner.antigravity_binding(id)?.context("No identity")?;
    ensure!(
        binding.resumable && binding.metadata["agentAutoCompaction"] == true,
        "Not authorized"
    );
    let target: AgentTarget = serde_json::from_value(binding.metadata["agentCompaction"].clone())?;
    ensure!(
        store.agy_auto_compaction(&target)?,
        "Summary setting changed"
    );
    let (run, status) = owner.model_card_status(id)?;
    ensure!(status == "idle", "Busy");
    let menu = store.agent_model_menu("antigravity", &binding.metadata)?;
    let revision = menu["revision"].as_u64().context("Missing revision")?;
    let (_, summary) = compact_routes(owner, store, id, &binding, &run, revision, &target)?;
    let windows = store.agy_catalog(&options.shell_home, false)?;
    let used = owner.antigravity_switch_usage(id, &run)?;
    ensure!(
        windows
            .get(&summary.target.model)
            .is_some_and(|n| used < *n),
        "Insufficient summary window"
    );
    Ok(
        json!({"sessionId":id,"runId":run,"bindingId":binding.id,"revision":revision,
        "target":target,"turnId":turn,"requestId":0,"state":"auto-compact-ready"}),
    )
}

fn compact_routes(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    binding: &ProviderBinding,
    run: &str,
    revision: u64,
    target: &AgentTarget,
) -> Result<(AgentRoute, AgentRoute)> {
    ensure!(cfg!(target_os = "macos"), "Unverified platform");
    let target_from = agy_original(&binding.metadata)?.context("No confirmed primary")?;
    let from = if target_from.source == antigravity_launch::OAUTH {
        official_route(target_from, &binding.metadata)?
    } else {
        store
            .agent_launch("antigravity", Some(&binding.metadata))?
            .context("Missing primary")?
    };
    let summary = store
        .agy_summary(Some(&binding.metadata))?
        .context("Follow current model")?;
    ensure!(summary.target == *target, "Summary provider changed");
    let (_, b) = store.switch_routes("antigravity", revision, target, target)?;
    ensure!(b.endpoint == summary.endpoint, "Provider changed");
    let live = owner
        .agy_transport(
            id,
            run,
            &binding.provider_session_id,
            &from.target.model,
            &from.endpoint_hash(),
        )
        .context("Unverified source or version")?;
    let used = owner.antigravity_switch_usage(id, run)?;
    ensure!(
        from.context_window.is_none_or(|window| window == live)
            && used < live.min(summary.capacity).min(from.capacity),
        "Insufficient summary capacity"
    );
    Ok((from, summary))
}

fn check_history(
    owner: &ShellOwner,
    options: &LaunchOptions,
    cwd: &Path,
    conversation: &str,
) -> Result<()> {
    let root = antigravity_catalog::catalog_root(&options.shell_home, &owner.launch_environment());
    ensure!(
        matches!(
            AntigravityCatalog::new(root).recovery_candidate(cwd, conversation)?,
            RecoveryCandidate::AwaitingIdentity(_)
        ),
        "History unavailable"
    );
    Ok(())
}

// Standard compaction-basic 0.2.2-rc.1 reserves 65536 tokens and
// triggers at 80%. Below 128k we have no verified interactive round trip.
fn dsh_fits(used: u64, window: u64) -> bool {
    window >= 128_000 && used < (window - 65_536).min(window.saturating_mul(4) / 5)
}

fn codex_pair(from: &AgentRoute, to: &AgentTarget) -> bool {
    from.target.source == to.source
        && from.target.provider_id == to.provider_id
        && matches!(
            (from.target.model.as_str(), to.model.as_str()),
            ("gpt-5.4", "gpt-5.3-codex") | ("gpt-5.3-codex", "gpt-5.4")
        )
}

fn codex_fits(route: &AgentRoute, capacity: u64, used: u64) -> bool {
    // Respect a smaller per-card budget. Both stock models expose 258400 usable tokens.
    let limit = route.context_window.unwrap_or(capacity);
    limit <= capacity && used < limit.min(258_400).saturating_mul(4) / 5
}

fn codex_preflight(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    run: &str,
    b: &ProviderBinding,
) -> Option<(AgentRoute, u64)> {
    // Only a completed, priced turn was verified. Never rely on a stale
    // token sample while the user has a live turn or an approval pending.
    let (live_run, status) = owner.model_card_status(id).ok()?;
    if live_run != run || status != "idle" || !b.resumable || b.restore_state != "none" {
        return None;
    }
    let route = store.agent_launch("codex", Some(&b.metadata)).ok()??;
    let used = owner.codex_switch_usage(id, run, b)?;
    codex_fits(&route, route.capacity, used).then_some((route, used))
}

fn dsh_preflight(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    session: &str,
    run: &str,
    binding: &ProviderBinding,
    cwd: &Path,
) -> Result<(AgentRoute, u64)> {
    ensure!(
        binding.resumable && binding.restore_state == "none",
        "DSH cannot resume"
    );
    ensure!(
        crate::dsh_launch::silent_resume(&owner.launch_environment()),
        "DSH may auto-recap"
    );
    let used = owner.dsh_switch_usage(session, run, &binding.provider_session_id)?;
    let route = store
        .agent_launch("dsh", Some(&binding.metadata))?
        .context("Unmanaged DSH card")?;
    ensure!(
        route.compaction.is_none()
            && dsh_fits(used, route.context_window.unwrap_or(route.capacity)),
        "DSH independent summary or insufficient capacity"
    );
    DshSessionCatalog::new(
        owner
            .dsh_session_root
            .clone()
            .context("Missing DSH history root")?,
    )
    .validate_history(cwd, &binding.provider_session_id)?;
    Ok((route, used))
}

pub(super) fn dsh_route(
    store: &ProviderConfigStore,
    metadata: &Value,
    target: AgentTarget,
) -> Result<AgentRoute> {
    let original = store
        .agent_launch("dsh", Some(metadata))?
        .context("Missing original DSH route")?;
    ensure!(
        original.compaction.is_none(),
        "Independent summary requires separate confirmation"
    );
    store.preview_agent_choice(
        "dsh",
        &AgentChoice {
            target,
            effort: original.effort,
            context_window: original.context_window,
            compaction_effort: None,
            compact_at: None,
            compaction: None,
        },
    )
}

use matou_native_core::provider_launch::ClaudeGatewayProjection;

// A model name alone cannot choose between two providers or two roles.
// Only explicit, unique third-party assignments with a matching wire ID qualify.
pub(super) fn claude_role<'a>(
    roles: &'a matou_native_core::provider_launch::ClaudeRoleAssignments,
    target: &AgentTarget,
) -> Option<&'a str> {
    if target.source != "claude-code" {
        return None;
    }
    let mut matches = roles
        .iter()
        .filter(|(_, r)| r.provider_id == target.provider_id && r.model == target.model);
    let (role, _) = matches.next()?;
    matches.next().is_none().then_some(role)
}

pub(super) fn claude_stamp(
    p: &ClaudeGatewayProjection,
    route: &AgentRoute,
    used: u64,
) -> Option<String> {
    let role = claude_role(p.role_assignments(), &route.target)?;
    let alias = format!("matou-role/{role}");
    let active = p.role_target(p.request_role(&alias)?)?;
    let window = [p.context_window, active.context_window]
        .into_iter()
        .flatten()
        .fold(route.capacity, u64::min);
    if active.model != route.target.model
        || active.provider_id() != route.target.provider_id
        || active.connection.endpoint.as_str().trim_end_matches('/')
            != route.endpoint.trim_end_matches('/')
        || active.connection.api_key != route.api_key
        || active.connection.official_oauth.is_some()
        || active.connection.subscription.is_some()
        || p.subscription_providers().next().is_some()
        || p.compaction.is_some()
        || used >= window
    {
        return None;
    }
    Some(antigravity_launch::endpoint_hash(&format!(
        "{role}|{}|{window}|{:?}",
        route.endpoint, active.effort
    )))
}

fn claude_preflight(
    owner: &ShellOwner,
    id: &str,
    run: &str,
    binding: &ProviderBinding,
    cwd: &Path,
) -> Option<(AgentTarget, u64, std::sync::Arc<ClaudeGatewayProjection>)> {
    if !cfg!(target_os = "macos")
        || !binding.resumable
        || binding.restore_state != "none"
        || binding.metadata["modelSelection"] == "exact"
        || owner.pending_claude_fork(id).ok()?.is_some()
    {
        return None;
    }
    let sid = &binding.provider_session_id;
    let (provider_id, model) = owner.claude_live_role(id, run, sid)?;
    let target = AgentTarget {
        source: "claude-code".into(),
        provider_id,
        model,
    };
    let (used, p) = owner.claude_switch_snapshot(id, run, sid)?;
    if binding.metadata["providerConfigId"] != target.provider_id
        || binding.metadata["model"] != target.model
        || binding.metadata["assignedRole"] != claude_role(p.role_assignments(), &target)?
    {
        return None;
    }
    let projects = crate::owner::claude_projects_for(cwd, &owner.launch_environment())?;
    provider_catalog::verify_fork_history(Some(&projects), cwd, sid).ok()?;
    Some((target, used, p))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dsh_switch_needs_room_below_compaction_boundary() {
        assert!(!dsh_fits(11, 64000));
        assert!(dsh_fits(62463, 128000));
        assert!(!dsh_fits(62464, 128000));
        assert!(!dsh_fits(800000, 1000000));
    }
    #[test]
    fn claude_switch_never_infers_an_ambiguous_role() -> Result<()> {
        let t = AgentTarget {
            source: "claude-code".into(),
            provider_id: "a".into(),
            model: "shared".into(),
        };
        let mut roles = matou_native_core::provider_launch::parse_claude_role_assignments(
            &json!({
                "opus":{"providerId":"a","model":"shared"},"sonnet":{"providerId":"a","model":"shared"}
            }),
        )?;
        assert!(claude_role(&roles, &t).is_none());
        roles.remove("opus");
        assert_eq!(claude_role(&roles, &t), Some("sonnet"));
        Ok(())
    }
}

// A missing provider row alone cannot establish an official identity.
fn agy_original(metadata: &Value) -> Result<Option<AgentTarget>> {
    if let Some(bound) = bound_target(metadata)? {
        return Ok(Some(bound));
    }
    Ok(antigravity_launch::official_binding(metadata)
        .filter(|(model, _)| metadata["model"] == *model && metadata["providerConfigId"].is_null())
        .map(|(model, _)| antigravity_launch::official_target(model)))
}

fn official_route(target: AgentTarget, metadata: &Value) -> Result<AgentRoute> {
    use antigravity_launch as agy;
    let (model, capacity) =
        agy::official_binding(metadata).context("Unknown official model or window")?;
    ensure!(
        target == agy::official_target(model),
        "Subscription model changed"
    );
    Ok(AgentRoute {
        target,
        endpoint: agy::OFFICIAL.into(),
        capacity,
        api_key: String::new(),
        effort: None,
        compaction: None,
        context_window: None,
    })
}

fn oauth_check(
    owner: &ShellOwner,
    options: &LaunchOptions,
    cwd: &Path,
    session: &str,
    run: &str,
    binding: &ProviderBinding,
    from: &AgentTarget,
) -> Result<Option<u64>> {
    use antigravity_launch as agy;
    ensure!(cfg!(target_os = "macos"), "Unverified platform");
    let official = from.source == agy::OAUTH;
    let hash = if official {
        agy::endpoint_hash(agy::OFFICIAL)
    } else {
        binding.metadata["agentEndpointHash"]
            .as_str()
            .context("Missing gateway")?
            .into()
    };
    let live = owner
        .agy_transport(
            session,
            run,
            &binding.provider_session_id,
            &from.model,
            &hash,
        )
        .context("Source or version unconfirmed")?;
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
    ensure!(plan.oauth_available(), "Google OAuth unavailable");
    let Some((model, window)) = agy::official_binding(&binding.metadata) else {
        return Ok(None);
    };
    ensure!(
        !official || (live == window && *from == agy::official_target(model)),
        "Official binding changed"
    );
    Ok(Some(window.min(live)))
}

// Reuse only a unique, observed subscription pair from this same native
// profile. The calling launch must still check OAuth and the resume statusline.
pub(super) fn verified_official(root: &Path, home: &Path) -> Result<Option<Value>> {
    let db = rusqlite::Connection::open_with_flags(
        root.join("matou.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let hash =
        antigravity_launch::endpoint_hash(&home.join(".gemini/antigravity-cli").to_string_lossy());
    let mut q=db.prepare("SELECT DISTINCT json_extract(metadata_json,'$.agentOfficial') FROM provider_bindings WHERE provider='antigravity' AND resume_state<>'expired' AND json_extract(metadata_json,'$.agentOfficialRoot')=?1 LIMIT 2")?;
    let mut rows = q.query([hash])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let pair: Value = serde_json::from_str(&row.get::<_, String>(0)?)?;
    if rows.next()?.is_some()
        || antigravity_launch::official_binding(&json!({"agentOfficial":pair})).is_none()
    {
        return Ok(None);
    }
    Ok(Some(pair))
}
