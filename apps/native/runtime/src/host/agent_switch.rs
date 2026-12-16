//! A confirmed switch borrows the host's exclusive restart slot. It never
//! changes permission settings, sends terminal input or creates a conversation.
use super::*;
mod fresh;
pub(super) mod effort;
pub(super) mod direct;
use matou_native_core::{
    claude_role_budget::CLAUDE_ROLES,
    provider_config::{AgentRoute, claude_reference},
    provider_launch::ClaudeRoleAssignments,
};

// A saved allocation is an allow-list, not a new default for existing cards.
// Validate on confirmation as well as when rendering the menu.
fn assigned(
    store: &ProviderConfigStore,
    agent: &str,
    target: &AgentTarget,
) -> Result<Option<AgentRoute>> {
    let Some(a) = store.agent_allocation(agent)? else {
        return Ok(None);
    };
    if agent == "antigravity" && target.source == antigravity_launch::OAUTH {
        ensure!(
            a["rows"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|r| r["target"]["source"] == "agy-native")),
            "Native row not allocated"
        );
        return Ok(None);
    }
    Ok(Some(store.assigned_route(agent, target)?))
}

fn card_route(
    owner: &ShellOwner, store: &ProviderConfigStore, id: &str, agent: &str,
    from: &AgentRoute, mut to: AgentRoute,
) -> Result<AgentRoute> {
    if from.target.source != antigravity_launch::OAUTH {
        owner.remember_effort(id, agent, &from.target, from.effort.as_deref())?;
    }
    if to.target.source != antigravity_launch::OAUTH
        && let Some(level) = owner.card_effort(id, agent, &to.target)?
        && (level.is_none() || store.session_efforts(agent, &to.binding())?.iter()
            .any(|v| Some(v) == level.as_ref()))
    {
        to.effort = level;
    }
    Ok(to)
}

fn filter_allocated(menu: &mut Value, a: &Value) {
    let rows = a["rows"].as_array().map(Vec::as_slice).unwrap_or_default();
    let agent = menu["agent"].as_str().unwrap_or_default().to_owned();
    if agent == "codex"
        && let Some(index) = a["defaultIndex"].as_u64()
    {
        let target = &a["rows"][index as usize]["target"];
        if target["source"] == crate::codex_launch::NATIVE {
            menu["default"] = target.clone();
        }
    }
    let used = menu["used"].as_u64();
    let Some(groups) = menu["groups"].as_array_mut() else {
        return;
    };
    groups.retain_mut(|group| {
        let source = group["source"].clone();
        let provider = group["providerId"].clone();
        let Some(models) = group["models"].as_array_mut() else {
            return false;
        };
        models.retain_mut(|m| {
            let Some(row) = rows.iter().find(|row| {
                let t = &row["target"];
                if source == antigravity_launch::OAUTH {
                    return t["source"] == "agy-native";
                }
                t["source"] == source && t["providerId"] == provider && t["model"] == m["id"]
            }) else {
                return false;
            };
            m["effort"] = row["effort"].clone();
            if let Some(cap) = m["contextWindow"].as_u64() {
                // For subscription round trips the verified source may be
                // smaller than the allocated gateway. Keep that stricter cap.
                let window = if agent == "antigravity" {
                    cap
                } else {
                    row["contextWindow"].as_u64().unwrap_or(cap)
                };
                if window > cap {
                    m["contextWindow"] = Value::Null;
                    if agent == "codex" {
                        m["fits"] = Value::Null;
                    }
                    return true;
                }
                m["contextWindow"] = json!(window);
                if m["fits"].is_boolean()
                    && let Some(used) = used
                {
                    m["fits"] = json!(match agent.as_str() {
                        "codex" => codex_window_fits(window, used),
                        "dsh" => dsh_fits(used, window),
                        _ => used < window,
                    });
                }
            }
            true
        });
        !models.is_empty()
    });
    for row in rows {
        let t = &row["target"];
        if matches!(
            t["source"].as_str(),
            Some("agy-native" | "codex-native" | "dsh-native")
        ) {
            if t["source"] == "agy-native"
                && groups
                    .iter()
                    .any(|g| g["source"] == antigravity_launch::OAUTH)
            {
                continue;
            }
            groups.push(
                json!({"source":t["source"],"providerId":"","native":true,"models":[{"id":""}]}),
            );
        }
    }
}

// Keep the four saved slots in their own order. Inherited mappings are useful
// for display but cannot authorize a restart in place of an explicit binding.
fn claude_groups(menu: &mut Value, roles: &ClaudeRoleAssignments, snapshot: &Value) {
    let providers = snapshot["providers"]["claude-code"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let active = providers
        .iter()
        .find(|p| p["id"] == snapshot["activeProviderIds"]["claude-code"]);
    let mut groups = Vec::new();
    for role in CLAUDE_ROLES {
        let effective =
            matou_native_core::provider_config::claude_effective_role(role, roles, active);
        let assignment = roles.get(effective);
        let provider_id = assignment
            .map(|a| a.provider_id.as_str())
            .or_else(|| active?["id"].as_str());
        let provider = providers
            .iter()
            .find(|p| p["id"].as_str() == provider_id)
            .unwrap_or(&Value::Null);
        let model_id = assignment
            .map(|a| a.model.as_str())
            .or_else(|| {
                provider["modelMapping"][effective]
                    .as_str()
                    .filter(|id| !id.is_empty())
            })
            .or_else(|| {
                provider["model"]
                    .as_str()
                    .filter(|id| !matches!(*id, "" | "__cli_default__" | "CLI 默认"))
            });
        let effort = assignment
            .and_then(|a| a.effort.as_deref())
            .or_else(|| provider["effortMapping"][effective].as_str());
        let found = provider_id.and_then(|id| {
            menu["groups"].as_array()?.iter().find(|g| {
                g["source"]
                    .as_str()
                    .zip(g["providerId"].as_str())
                    .is_some_and(|(source, p)| claude_reference(source, p) == id)
            })
        });
        let mut group = found
            .cloned()
            .unwrap_or_else(|| json!({"unverified":true,"name":provider["name"]}));
        let window = group["models"]
            .as_array()
            .and_then(|models| models.iter().find(|m| m["id"].as_str() == model_id))
            .map(|m| &m["contextWindow"]);
        group["models"] = json!([{"id":model_id,"effort":effort,"role":role,"contextWindow":window,"inherited":!roles.contains_key(role)}]);
        groups.push(group);
    }
    menu["groups"] = Value::Array(groups);
}

// Only swap the primary. Permission, compaction and search belong to this card.
pub(super) fn apply_main(metadata: &mut Value, settings: &Value) {
    for field in [
        "providerSource",
        "providerConfigId",
        "model",
        "agentEndpointHash",
        "agentViaChat",
        "agentEffort",
        "agentContextWindow",
    ] {
        metadata[field] = settings[field].clone();
    }
}

pub(super) struct ModelSwitch {
    pub request_id: u64,
    original: AgentTarget,
    requested: AgentTarget,
    original_endpoint: String,
    // Public binding fields only, never a key. Freeze the confirmed row across stop/start.
    pub requested_settings: Value,
    pub fresh_original: Option<Value>,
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
        if !compact && expected_binding == format!("fresh:{expected_run}") {
            return fresh::begin(
                owner,
                options,
                store,
                session_id,
                request_id,
                expected_run,
                revision,
                target,
                None,
            );
        }
        if session.kind == "codex" {
            let binding = owner
                .codex_binding(session_id)?
                .context("Missing Codex binding")?;
            ensure!(binding.id == expected_binding, "Codex binding changed");
            let (route, used) = codex_preflight(owner, store, session_id, expected_run, &binding)
                .context("Unsupported model switch")?;
            let allocated = assigned(store, "codex", &target)?;
            let stable = binding.metadata["agentCodexStable"] == true && allocated.is_some();
            let (original, mut next) =
                store.switch_routes("codex", revision, &route.target, &target)?;
            ensure!(
                original.endpoint_hash() == route.endpoint_hash(),
                "Codex source changed"
            );
            if next.is_codex_subscription() {
                ensure!(
                    stable
                        && owner
                            .codex_subscription_access()
                            .is_some_and(|a| a.allowed())
                        && store.codex_subscription_route(&target)?.endpoint_hash()
                            == next.endpoint_hash(),
                    "Codex subscription unavailable"
                );
            }
            if let Some(row) = allocated {
                ensure!(row.endpoint == next.endpoint, "Codex destination changed");
                next = row;
            } else {
                next.context_window = route.context_window;
                next.effort = route.effort.clone();
            }
            ensure!(
                codex_pair(&route, &target, stable)
                    && (stable || route.endpoint == next.endpoint)
                    && codex_fits(&next, next.capacity, used),
                "Codex destination not verified"
            );
            let mode = binding.metadata["permissionMode"]
                .as_str()
                .context("Permission unknown")?
                .to_string();
            let next = card_route(owner, store, session_id, "codex", &route, next)?;
            let switch = Self {
                request_id,
                original_endpoint: route.endpoint_hash(),
                requested_endpoint: next.endpoint_hash(),
                original: route.target,
                requested: target,
                requested_settings: next.binding(),
                fresh_original: None,
                reverting: false,
                compact: None,
                checkpoint: None,
            };
            let stop = owner.stop_for_provider_relaunch(session_id)?;
            return Ok(PermissionChange {
                claude_carry: None,
                fresh_route: None,
                profile: LaunchProfile::Codex,
                binding: Some(binding),
                mode,
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        if session.kind == "claude-code" {
            let mut binding = owner
                .claude_binding(session_id)?
                .context("Missing Claude binding")?;
            ensure!(binding.id == expected_binding, "Claude binding changed");
            let (from, used, projection) = claude_preflight(
                store,
                owner,
                session_id,
                expected_run,
                &binding,
                Path::new(&session.cwd),
            )
            .context("Unsupported model switch")?;
            let (live, status) = owner.model_card_status(session_id)?;
            ensure!(live == expected_run && status == "idle", "Claude is busy");
            if used == 0 {
                binding.metadata["emptyRoleSession"] = json!(true);
            }
            let roles = projection.role_assignments();
            let from_role = binding.metadata["assignedRole"]
                .as_str()
                .context("Missing original role")?;
            let (role, target) = claude_selection(roles, target)?;
            ensure!(from_role != role, "Role already selected");
            ensure!(
                owner.subscriptions.is_some()
                    || projection
                        .request_role(&format!("matou-role/{role}"))
                        .and_then(|i| projection.role_target(i))
                        .is_some_and(|active| active.connection.subscription.is_none()),
                "Subscription service unavailable"
            );
            ensure!(
                claude_preferences_match(&projection, &load_role_preferences(&options.data_root)),
                "Role assignments changed"
            );

            let switch = Self {
                request_id,
                original_endpoint: claude_stamp(
                    store,
                    Some(revision),
                    &projection,
                    &from,
                    from_role,
                    used,
                )
                .map(|v| v.0)
                .context("Unconfirmed original role")?,
                requested_endpoint: claude_stamp(
                    store,
                    Some(revision),
                    &projection,
                    &target,
                    &role,
                    used,
                )
                .map(|v| v.0)
                .context("Unconfirmed Claude role")?,
                original: from,
                requested: target,
                requested_settings: json!({"assignedRole":role,"emptyRoleSession":used==0}),
                fresh_original: None,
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
                claude_carry: None,
                fresh_route: None,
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
            let allocated = assigned(store, "dsh", &target)?;
            let (_, to) = store.switch_routes("dsh", revision, &from.target, &target)?;
            ensure!(
                dsh_pair(&from, &to, allocated.is_some()),
                "Unverified DSH model pair"
            );
            let requested = if let Some(row) = allocated {
                let mut metadata = binding.metadata.clone();
                apply_main(&mut metadata, &row.binding());
                store
                    .agent_launch("dsh", Some(&metadata))?
                    .context("Missing DSH destination")?
            } else {
                store.preview_agent_choice(
                    "dsh",
                    &AgentChoice {
                        target: target.clone(),
                        effort: from.effort.clone(),
                        context_window: from.context_window,
                        compaction_effort: None,
                        compact_at: None,
                        compaction: None,
                    },
                )?
            };
            ensure!(
                requested.endpoint == to.endpoint
                    && dsh_fits(used, requested.context_window.unwrap_or(to.capacity)),
                "DSH destination or capacity changed"
            );
            let requested = card_route(owner, store, session_id, "dsh", &from, requested)?;
            let switch = Self {
                request_id,
                original_endpoint: from.endpoint_hash(),
                requested_endpoint: to.endpoint_hash(),
                original: from.target,
                requested: target,
                requested_settings: requested.binding(),
                fresh_original: None,
                reverting: false,
                compact: None,
                checkpoint: None,
            };
            let stop = owner.stop_for_provider_relaunch(session_id)?;
            return Ok(PermissionChange {
                claude_carry: None,
                fresh_route: None,
                profile: LaunchProfile::Dsh,
                binding: Some(binding),
                mode: String::new(),
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        ensure!(
            session.kind == "antigravity" && ProviderConfigStore::AGY_MANAGED,
            "Unsupported model switch"
        );
        let binding = owner
            .permission_binding(session_id)?
            .context("No resumable identity")?;
        ensure!(
            binding.id == expected_binding && owner.pending_antigravity_fork(session_id)?.is_none(),
            "Session changed"
        );
        let original =
            agy_original(&binding.metadata)?.context("Unverified source or subscription")?;
        let windows = store.agy_catalog_for(&options.shell_home, &target, false)?;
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
                store.agy_catalog_for(&options.shell_home, &target, true)? == windows,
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
                binding.metadata["permissionMode"]
                    .as_str()
                    .unwrap_or_default(),
            );
            let stop = owner.stop_for_provider_relaunch(session_id)?;
            return Ok(PermissionChange {
                claude_carry: None,
                fresh_route: None,
                profile: LaunchProfile::Antigravity,
                binding: Some(binding),
                mode: mode.as_str().into(),
                switch: Some(switch),
                phase: PermissionPhase::Stopping(Some(stop)),
            });
        }
        ensure!(original != target, "Model already selected");
        let used = owner.antigravity_switch_usage(session_id, expected_run)?;
        let allocated = assigned(store, "antigravity", &target)?;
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
            store.agent_launch("antigravity", Some(&binding.metadata))?.context("Missing current route")?
        };
        let to = card_route(owner, store, session_id, "antigravity", &active, allocated.unwrap_or(to))?;
        let switch = Self {
            requested_settings: to.binding(),
            request_id,
            original,
            requested: target,
            original_endpoint,
            requested_endpoint: antigravity_launch::endpoint_hash(&to.endpoint),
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
    switch: Option<(AgentTarget, String, Value)>,
    fresh_default: bool,
) -> Result<Option<AgentRoute>> {
    if let Some((target, hash, settings)) = switch {
        ensure!(
            matches!(mode, AntigravityMode::Resume(_)) || (matches!(mode,AntigravityMode::Fresh) && settings["freshPermission"].is_string()),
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
            let mut current = metadata.clone();
            if settings.get("agentEffort").is_some() {
                current["agentEffort"] = settings["agentEffort"].clone();
            }
            return store.agent_launch("antigravity", Some(&current));
        }
        let route = store.preview_agent_choice(
            "antigravity",
            &matou_native_core::provider_config::AgentChoice {
                target,
                effort: settings["agentEffort"].as_str().map(str::to_owned),
                context_window: settings["agentContextWindow"].as_u64(),
                compaction_effort: None,
                compact_at: None,
                compaction: None,
            },
        )?;
        ensure!(
            antigravity_launch::endpoint_hash(&route.endpoint) == hash
                && route.via_chat == (settings["agentViaChat"] == true),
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
            OR (json_extract(metadata_json,'$.agentWebSearch.source')=?1
                AND json_extract(metadata_json,'$.agentWebSearch.providerId')=?2)
            OR (?1='claude-code' AND json_extract(metadata_json,'$.providerSource')='codex-subscription'
                AND json_extract(metadata_json,'$.providerConfigId')=?2)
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
    // A catalog patch only replaces fields it carries. Adding a main model
    // must not be mistaken for deleting an existing search path or list.
    let removes_model = input["agentCatalogs"].as_object().is_some_and(|changes| {
        changes.iter().any(|(agent, catalog)| {
            let old = &row["agentCatalogs"][agent];
            old.is_object()
                && (old["protocol"] != catalog["protocol"]
                    || ["endpoint", "searchEndpoint"].iter().any(|field| {
                        catalog.get(*field).is_some_and(|value| {
                            old[*field].as_str().unwrap_or_default()
                                != value.as_str().unwrap_or_default()
                        })
                    })
                    || ["models", "searchModels"].iter().any(|field| {
                        catalog.get(*field).is_some_and(|replacement| {
                            old[*field].as_array().is_some_and(|models| {
                                models.iter().any(|model| {
                                    !replacement
                                        .as_array()
                                        .is_some_and(|new| new.contains(model))
                                })
                            })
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
    let mut result = inspect_catalog(owner, options, store, id)?;
    let agent = result["agent"].as_str().context("Unknown agent")?;
    if agent != "claude-code"
        && let Some(a) = store.agent_allocation(agent)?
    {
        result["allocated"] = json!(true);
        filter_allocated(&mut result, &a);
    }
    effort::describe(owner, store, id, &mut result)?;
    Ok(result)
}
fn inspect_catalog(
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
    result["boundSearch"] = json!(metadata["agentWebSearch"].is_object());
    result["runId"] = json!(run);
    result["workStatus"] = json!(status);
    result["bindingId"] = json!(binding.as_ref().map(|b| &b.id));
    result["current"] = json!(current);
    result["model"] = json!(metadata["model"].as_str());
    // A PTY cannot attest to a CLI's unsent editor buffer.
    result["draftSafe"] = json!(false);
    if agent == "claude-code" {
        let preferences = load_role_preferences(&options.data_root);
        let snapshot = store.snapshot()?;
        // Account-backed roles are not generic API catalog entries. Only add
        // them here, where a live managed projection must attest each choice.
        if let Some(groups) = result["groups"].as_array_mut() {
            for row in snapshot["providers"]["claude-code"]
                .as_array()
                .into_iter()
                .flatten()
            {
                if row["kind"] == "subscription" || row["id"] == "anthropic-official" {
                    groups.push(json!({"source":"claude-code","providerId":row["id"],"name":row["name"],
                        "endpoint":if row["kind"] == "subscription" { "" } else { "https://api.anthropic.com" },"models":[]}));
                }
            }
        }
        if let Some(binding) = &binding
            && let Some((role, provider, model)) =
                owner.claude_live_role(id, &run, &binding.provider_session_id)
        {
            result["currentRole"] = json!(role);
            result["resolvedRoleModel"] = json!(model);
            if let Some(target) = claude_target(&result, &provider, &model) {
                result["current"] = json!(target);
                if let Some(group) = result["groups"].as_array().and_then(|gs| {
                    gs.iter().find(|g| {
                        g["source"] == target.source && g["providerId"] == target.provider_id
                    })
                }) {
                    result["currentName"] = group["name"].clone();
                }
            }
        }
        if preferences.assignments.is_empty() && let Some(binding)=&binding
            && direct::describe(owner,store,id,binding,&snapshot,&mut result).is_some() {return Ok(result);}
        claude_groups(&mut result, &preferences.assignments, &snapshot);
        if let Some(binding) = &binding
            && let Some(revision) = result["revision"].as_u64()
            && let Some((from, used, projection)) =
                claude_preflight(store, owner, id, &run, binding, Path::new(&session.cwd))
            && result["current"] == json!(from)
            && claude_preferences_match(&projection, &preferences)
            && let Some(role) = binding.metadata["assignedRole"].as_str()
            && let Some(original) = projection
                .request_role(&format!("matou-role/{role}"))
                .and_then(|i| projection.role_target(i))
            && claude_stamp(store, Some(revision), &projection, &from, role, used).is_some()
        {
            // A role picker stays inside one already verified API connection.
            // Changing account, endpoint or context budget still needs a restart.
            let picker = owner.claude_picker_ready(id, &run)
                && original.connection.subscription.is_none()
                && original.connection.official_oauth.is_none();
            let mut native = Vec::new();
            result["used"] = json!(used);
            if used==0 {result["freshCard"]=json!(true);}
            result["currentEndpoint"] = json!(original.connection.endpoint.as_str());
            let active_gateway = owner.effort_gateway(id, &run, &binding.provider_session_id, role);
            for group in result["groups"].as_array_mut().into_iter().flatten() {
                let (Some(src), Some(provider)) =
                    (group["source"].as_str(), group["providerId"].as_str())
                else {
                    continue;
                };
                let model = &group["models"][0];
                let target = AgentTarget {
                    source: src.into(),
                    provider_id: provider.into(),
                    model: model["id"].as_str().unwrap_or_default().into(),
                };
                let Some(role) = model["role"].as_str() else {
                    continue;
                };
                if let Some((_, window)) =
                    claude_stamp(store, Some(revision), &projection, &target, role, 0)
                    && let Some(active) = projection
                        .request_role(&format!("matou-role/{role}"))
                        .and_then(|i| projection.role_target(i))
                    && (owner.subscriptions.is_some() || active.connection.subscription.is_none())
                {
                    let level = active_gateway.and_then(|gateway| gateway.effort_status(role))
                        .map(|(_, level)| level)
                        .unwrap_or_else(|| active.effort.clone());
                    group["models"][0]["fits"] = json!(used < window);
                    group["models"][0]["contextWindow"] = json!(window);
                    let same = picker && from.source == target.source && from.provider_id == target.provider_id
                        && original.context_window == active.context_window && used < window;
                    if same && !native.contains(&json!(target.model)) {
                        native.push(json!(target.model));
                        group["models"][0]["nativeRole"] = json!(true);
                    }
                    group["models"][0]["effort"] = json!(level);
                }
            }
            if picker && !native.is_empty() {
                result["nativePicker"] = json!(true);
                result["nativeModels"] = Value::Array(native);
                result["nativeEffort"] = json!(owner.native_claude_effort(id));
            }

        } else {
            result["reason"] = json!("unsupported");
        }
        return Ok(result);
    }
    if binding.is_none() && matches!(agent, "codex" | "dsh" | "antigravity") {
        fresh::describe(owner, store, id, agent, &run, &mut result)?;
        if result["freshCard"] == true {
            return Ok(result);
        }
    }
    if agent == "codex" && let Some((model,effort))=owner.outside_codex_model(id) {
        result["current"]=Value::Null;
        result["model"]=json!(model);
        result["currentEffort"]=json!(effort);
        result["reason"]=json!("native-override");
        return Ok(result);
    }
    if agent == "codex"
        && metadata["providerConfigId"] == crate::codex_launch::NATIVE
        && current.is_none()
    {
        result["current"] =
            json!({"source":crate::codex_launch::NATIVE,"providerId":"","model":""});
        result["reason"] = json!("codex-native");
        return Ok(result);
    }
    if agent == "codex"
        && let Some(binding) = binding.as_ref()
        && let Some((route, used)) = codex_preflight(owner, store, id, &run, binding)
    {
        let stable =
            metadata["agentCodexStable"] == true && store.agent_allocation("codex")?.is_some();
        result["stableProvider"] = json!(stable);
        result["currentEndpoint"] = if route.is_codex_subscription() {
            json!("")
        } else {
            json!(route.endpoint)
        };
        result["used"] = json!(used);
        for group in result["groups"].as_array_mut().into_iter().flatten() {
            if group["source"] == "codex-subscription"
                && (!stable
                    || !owner
                        .codex_subscription_access()
                        .is_some_and(|a| a.allowed()))
            {
                continue;
            }
            if !stable
                && (group["source"] != route.target.source
                    || group["providerId"] != route.target.provider_id
                    || group["endpoint"] != route.endpoint)
            {
                continue;
            }
            let mut target = AgentTarget {
                source: group["source"].as_str().unwrap_or_default().into(),
                provider_id: group["providerId"].as_str().unwrap_or_default().into(),
                model: String::new(),
            };
            for model in group["models"].as_array_mut().into_iter().flatten() {
                target.model = model["id"].as_str().unwrap_or_default().into();
                if codex_pair(&route, &target, stable)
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
            result["dshManagedSwitch"] = json!(store.agent_allocation(agent)?.is_some());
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
    if agent != "antigravity" || !ProviderConfigStore::AGY_MANAGED {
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
                    // An unselected Chat model still has a provider capacity.
                    // Apply shared limits only once a declaration exists.
                    if let Some(n) = model["id"].as_str().and_then(|id| windows.get(id))
                        && let Some(capacity) = model["contextWindow"].as_u64()
                    {
                        model["contextWindow"] = json!(capacity.min(*n));
                    }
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
    ensure!(ProviderConfigStore::AGY_MANAGED, "Unverified platform");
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

fn codex_pair(from: &AgentRoute, to: &AgentTarget, stable: bool) -> bool {
    from.target != *to
        && (stable
            || (from.target.source == to.source && from.target.provider_id == to.provider_id))
        && crate::codex_launch::title_model(&from.target.model)
        && crate::codex_launch::title_model(&to.model)
}

fn codex_fits(route: &AgentRoute, capacity: u64, used: u64) -> bool {
    // Respect a smaller per-card budget. Both stock models expose 258400 usable tokens.
    let limit = route.context_window.unwrap_or(capacity);
    limit <= capacity && codex_window_fits(limit, used)
}
fn codex_window_fits(limit: u64, used: u64) -> bool {
    used < limit.min(258_400).saturating_mul(4) / 5
}

fn codex_preflight(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    run: &str,
    b: &ProviderBinding,
) -> Option<(AgentRoute, u64)> {
    // An error status alone is not a terminal turn. Require independent
    // rollout evidence; running, interrupted and approval states stay closed.
    let (live_run, status) = owner.model_card_status(id).ok()?;
    if live_run != run
        || !matches!(status.as_str(), "idle" | "error")
        || !b.resumable
        || b.restore_state != "none"
    {
        return None;
    }
    let route = store.agent_launch("codex", Some(&b.metadata)).ok()??;
    if route.target.provider_id.trim().is_empty()
        || route.target.source.trim().is_empty()
        || bound_target(&b.metadata).ok()?? != route.target
        || b.metadata["agentEndpointHash"] != route.endpoint_hash()
    {
        return None;
    }
    let used = owner.codex_switch_usage(id, run, b, status == "error")?;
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
    let used = owner.dsh_switch_usage(session, run, binding)?;
    let route = store
        .agent_launch("dsh", Some(&binding.metadata))?
        .context("Unmanaged DSH card")?;
    ensure!(
        (route.compaction.is_none() || store.agent_allocation("dsh")?.is_some())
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

fn dsh_pair(from: &AgentRoute, to: &AgentRoute, allocated: bool) -> bool {
    let same =
        from.target.source == to.target.source && from.target.provider_id == to.target.provider_id;
    let same_endpoint = from.endpoint.trim_end_matches('/') == to.endpoint.trim_end_matches('/');
    // DSH's provider label is derived from the endpoint. Do not claim to
    // distinguish accounts that have the same endpoint and model.
    (!same && !same_endpoint) || (allocated && from.target.model != to.target.model)
}

use matou_native_core::provider_launch::ClaudeGatewayProjection;

fn claude_target(menu: &Value, provider: &str, model: &str) -> Option<AgentTarget> {
    menu["groups"].as_array()?.iter().find_map(|g| {
        let source = g["source"].as_str()?;
        let id = g["providerId"].as_str()?;
        (claude_reference(source, id) == provider).then(|| AgentTarget {
            source: source.into(),
            provider_id: id.into(),
            model: model.into(),
        })
    })
}

pub(super) fn matches_role(roles: &ClaudeRoleAssignments, role: &str, t: &AgentTarget) -> bool {
    CLAUDE_ROLES.contains(&role)
        && roles.get(role).is_some_and(|r| {
            r.provider_id == claude_reference(&t.source, &t.provider_id) && r.model == t.model
        })
}

// Legacy confirmations without a role are valid only when unambiguous.
fn claude_role<'a>(roles: &'a ClaudeRoleAssignments, target: &AgentTarget) -> Option<&'a str> {
    let mut matches = roles
        .keys()
        .filter(|role| matches_role(roles, role, target));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn claude_selection(
    roles: &ClaudeRoleAssignments,
    mut t: AgentTarget,
) -> Result<(String, AgentTarget)> {
    // The command has no role field. The role-qualified source is transport-only;
    // never persist it or pass it to route resolution.
    let role = if let Some(encoded) = t.source.strip_prefix("claude-role/") {
        let (role, source) = encoded.split_once('/').context("Missing Claude source")?;
        let role = role.to_owned();
        t.source = source.into();
        role
    } else {
        claude_role(roles, &t)
            .context("Ambiguous Claude role")?
            .into()
    };
    ensure!(matches_role(roles, &role, &t), "Claude role changed");
    Ok((role, t))
}
// Check the saved auxiliary choices before stopping the card. The launch
// digest also pins their resolved endpoints, identities and wire models.
fn claude_preferences_match(
    p: &ClaudeGatewayProjection,
    prefs: &ClaudeRoleLaunchPreferences,
) -> bool {
    use matou_native_core::provider_launch::ClaudeGatewayCompaction;
    // Default level edits do not replace a live card's receivers.
    if p.role_assignments().len() != prefs.assignments.len()
        || p.role_assignments().iter().any(|(role,old)| !prefs.assignments.get(role)
            .is_some_and(|new| old.provider_id==new.provider_id && old.model==new.model))
        || p.web_search
            .as_ref()
            .map(|t| (t.provider_id(), t.catalog_model()))
            != prefs
                .web_search
                .as_ref()
                .map(|a| (a.provider_id.as_str(), a.model.as_str()))
    {
        return false;
    }
    let saved = &prefs.compaction;
    match &p.compaction {
        None => saved["mode"] == "follow",
        Some(ClaudeGatewayCompaction::Snapshot {
            target,
            inherit_role_effort,
        }) => {
            saved["mode"] == "custom"
                && saved["providerId"] == target.provider_id()
                && saved["model"] == target.catalog_model()
                && if *inherit_role_effort {
                    saved["effort"] == "follow"
                } else {
                    saved["effort"].as_str() == target.effort.as_deref()
                }
        }
        Some(ClaudeGatewayCompaction::OnFirstRequest(_)) => false,
    }
}

pub(super) fn claude_stamp(
    store: &ProviderConfigStore,
    revision: Option<u64>,
    p: &ClaudeGatewayProjection,
    target: &AgentTarget,
    role: &str,
    used: u64,
) -> Option<(String, u64)> {
    use matou_native_core::provider_launch::ClaudeGatewayCompaction;
    if p.unknown_compaction_context || !matches_role(p.role_assignments(), role, target) {
        return None;
    }
    let active = p.role_target(p.request_role(&format!("matou-role/{role}"))?)?;
    let capacity = store
        .claude_switch_capacity(revision, target, active)
        .ok()?;
    let window = [p.context_window, active.context_window]
        .into_iter()
        .flatten()
        .fold(capacity, u64::min);
    if used >= window {
        return None;
    }
    let compact = match &p.compaction {
        None => None,
        Some(ClaudeGatewayCompaction::Snapshot {
            target,
            inherit_role_effort,
        }) => Some((target.receiver_digest(), *inherit_role_effort)),
        Some(ClaudeGatewayCompaction::OnFirstRequest(_)) => return None,
    };
    let search = p.web_search.as_ref().map(|t| t.receiver_digest());
    let digest = antigravity_launch::endpoint_hash(
        &json!([role, window, active.receiver_digest(), compact, search]).to_string(),
    );
    Some((digest, window))
}

fn claude_preflight(
    store: &ProviderConfigStore,
    owner: &ShellOwner,
    id: &str,
    run: &str,
    binding: &ProviderBinding,
    cwd: &Path,
) -> Option<(AgentTarget, u64, std::sync::Arc<ClaudeGatewayProjection>)> {
    if !binding.resumable
        || binding.restore_state != "none"
        || binding.metadata["modelSelection"] == "exact"
        || owner.pending_claude_fork(id).ok()?.is_some()
    {
        return None;
    }
    let sid = &binding.provider_session_id;
    let (role, provider_id, model) = owner.claude_live_role(id, run, sid)?;
    let (used, p) =
        owner.claude_switch_snapshot(id, run, sid, binding.metadata["permissionMode"].as_str()?)?;
    let active = p.role_target(p.request_role(&format!("matou-role/{role}"))?)?;
    let target =
        if active.connection.subscription.is_some() || active.connection.official_oauth.is_some() {
            AgentTarget {
                source: "claude-code".into(),
                provider_id: provider_id.clone(),
                model: model.clone(),
            }
        } else {
            claude_target(
                &store
                    .agent_model_menu("claude-code", &binding.metadata)
                    .ok()?,
                &provider_id,
                &model,
            )?
        };
    if binding.metadata["providerConfigId"] != provider_id
        || binding.metadata["model"] != model
        || binding.metadata["assignedRole"] != role
        || !matches_role(p.role_assignments(), &role, &target)
    {
        return None;
    }
    let projects = crate::owner::claude_projects_for(cwd, &owner.launch_environment())?;
    if used > 0 {
        provider_catalog::verify_fork_history(Some(&projects), cwd, sid).ok()?;
    }
    Some((target, used, p))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn verified_official_requires_same_account_and_profile() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let hash = antigravity_launch::endpoint_hash(
            &root.join(".gemini/antigravity-cli").to_string_lossy(),
        );
        let db = rusqlite::Connection::open(root.join("matou.sqlite"))?;
        db.execute_batch(
            "CREATE TABLE provider_bindings(provider TEXT,resume_state TEXT,metadata_json TEXT)",
        )?;
        let add = |account: Option<&str>, model: &str| {
            let row = json!({"agentOfficialRoot":hash, "agentOAuthIdentity":account,
                "agentOfficial":{"model":model,"contextWindow":128000}});
            db.execute(
                "INSERT INTO provider_bindings VALUES ('antigravity','active',?1)",
                [row.to_string()],
            )
        };
        let a = antigravity_launch::endpoint_hash("first");
        let b = antigravity_launch::endpoint_hash("second");
        add(None, "legacy")?;
        assert!(verified_official(root, root, &a)?.is_none());
        add(Some(&a), "model-a")?;
        add(Some(&b), "model-b")?;
        assert_eq!(
            verified_official(root, root, &a)?.unwrap()["model"],
            "model-a"
        );
        assert!(verified_official(root, &root.join("other"), &a)?.is_none());
        add(Some(&a), "another")?;
        assert!(verified_official(root, root, &a)?.is_none());
        Ok(())
    }

    #[test]
    fn claude_switch_keeps_independent_receivers_and_capacity() -> Result<()> {
        let root = tempfile::tempdir()?;
        let config = json!({"version":1,"revision":9,"activeProviderIds":{"claude-code":"work"},
            "providers":{"claude-code":[{"id":"work","model":"main","apiKey":"synthetic",
                "endpoint":"http://127.0.0.1:4567","modelMapping":{"opus":"main","sonnet":"main","haiku":"main"},
                "modelMetadata":[{"id":"main","contextWindow":100000},{"id":"compact","contextWindow":190000},{"id":"search","contextWindow":80000}]}]}});
        std::fs::write(root.path().join("provider-config.json"), config.to_string())?;
        let db = rusqlite::Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE preferences (key TEXT PRIMARY KEY, value_json TEXT)")?;
        let prefs = json!({"contextWindows":{},"claudeRoleAssignments":{"opus":{"providerId":"work","model":"main"},"sonnet":{"providerId":"work","model":"main"}},
            "claudeWebSearch":{"providerId":"work","model":"search"},"compaction":{"mode":"custom","providerId":"work","model":"compact","effort":"follow"}});
        db.execute(
            "INSERT INTO preferences VALUES ('agent.modelPreferences',?)",
            [prefs.to_string()],
        )?;
        let prefs = read_claude_role_launch_preferences(&db);
        let launch = matou_native_core::provider_launch::prepare_new_claude_launch_with_budget(
            root.path(),
            root.path(),
            &Value::Null,
            (&prefs, &Vec::new),
            std::collections::BTreeMap::from([(
                "MATOU_CLAUDE_COMMAND".into(),
                std::env::current_exe()?.into_os_string(),
            )]),
            80,
            24,
        )?;
        let mut p = launch.gateway.unwrap();
        assert!(claude_preferences_match(&p, &prefs));
        let target = AgentTarget {
            source: "claude-code".into(),
            provider_id: "work".into(),
            model: "main".into(),
        };
        let store = ProviderConfigStore::new(root.path(), ProviderConfigLocale::En);
        let stamp = claude_stamp(&store, Some(9), &p, &target, "sonnet", 45000)
            .context("independent receivers blocked")?;
        assert_ne!(
            claude_stamp(&store, Some(9), &p, &target, "opus", 45000).unwrap(),
            stamp
        );
        assert!(claude_stamp(&store, Some(9), &p, &target, "sonnet", 100000).is_none());
        assert!(claude_stamp(&store, Some(8), &p, &target, "sonnet", 0).is_none());
        p.unknown_compaction_context = true;
        assert!(claude_stamp(&store, Some(9), &p, &target, "sonnet", 0).is_none());
        p.unknown_compaction_context = false;
        p.web_search.as_mut().unwrap().model = "changed".into();
        assert_ne!(
            claude_stamp(&store, Some(9), &p, &target, "sonnet", 0).as_ref(),
            Some(&stamp)
        );
        p.web_search.as_mut().unwrap().model = "search".into();
        p.compaction = None;
        assert!(!claude_preferences_match(&p, &prefs));
        assert_ne!(
            claude_stamp(&store, Some(9), &p, &target, "sonnet", 0).as_ref(),
            Some(&stamp)
        );
        Ok(())
    }

    #[test]
    fn claude_inherited_rows_show_effective_mapping_without_claiming_restart() -> Result<()> {
        let roles = matou_native_core::provider_launch::parse_claude_role_assignments(
            &json!({"opus":{"providerId":"a","model":"shared"}}),
        )?;
        let mut menu = json!({"groups":[]});
        claude_groups(
            &mut menu,
            &roles,
            &json!({"activeProviderIds":{"claude-code":"a"},"providers":{"claude-code":[{"name":"A","id":"a","modelMapping":{"sonnet":"mapped"}}]}}),
        );
        assert_eq!(menu["groups"][1]["models"][0]["id"], "shared");
        assert_eq!(menu["groups"][2]["models"][0]["id"], "mapped");
        assert_eq!(menu["groups"][2]["name"], "A");
        assert!(menu["groups"][2]["models"][0]["fits"].is_null());
        Ok(())
    }

    #[test]
    fn only_primary_fields_change_on_restart() {
        let mut metadata = json!({"agentContextWindow":64000,"agentEffort":"high","agentWebSearch":{"model":"keep"},"agentCompaction":{"model":"keep"},"permissionMode":"manual"});
        apply_main(
            &mut metadata,
            &json!({"model":"new","agentContextWindow":128000,"agentEffort":"low","agentWebSearch":null,"agentCompaction":null}),
        );
        assert_eq!(metadata["agentContextWindow"], 128000);
        assert_eq!(metadata["agentEffort"], "low");
        assert_eq!(metadata["agentWebSearch"]["model"], "keep");
        assert_eq!(metadata["agentCompaction"]["model"], "keep");
        assert_eq!(metadata["permissionMode"], "manual");
    }

    #[test]
    fn codex_budget_keeps_headroom_on_both_smaller_and_stock_windows() {
        assert!(!codex_window_fits(64_000, 66_080));
        assert!(codex_window_fits(128_000, 66_080));
        assert!(!codex_window_fits(128_000, 102_400));
        assert!(!codex_window_fits(1_000_000, 206_720));
    }

    #[test]
    fn codex_same_name_requires_stable_provider_and_native_stays_separate() {
        let route = AgentRoute {
            thinking_switch: false,
            via_chat: false,
            target: AgentTarget {
                source: "codex".into(),
                provider_id: "a".into(),
                model: "glm-5.1".into(),
            },
            endpoint: "http://127.0.0.1:19000/v1".into(),
            api_key: String::new(),
            capacity: 128000,
            compaction: None,
            effort: None,
            context_window: None,
        };
        let mut to = route.target.clone();
        assert!(!codex_pair(&route, &to, true));
        to.provider_id = "b".into();
        assert!(codex_pair(&route, &to, true));
        assert!(!codex_pair(&route, &to, false));
        to.provider_id = "a".into();
        to.model = "long/model-0123456789012345678901234567890123456789".into();
        assert!(codex_pair(&route, &to, false));
        let native = json!({"source":"codex-native","providerId":"","model":""});
        assert!(!codex_pair(
            &route,
            &serde_json::from_value(native.clone()).unwrap(),
            true
        ));
        let mut menu = json!({"agent":"codex","groups":[]});
        filter_allocated(
            &mut menu,
            &json!({"defaultIndex":0,"rows":[{"target":native}]}),
        );
        assert_eq!(menu["default"], native);
        assert_eq!(menu["groups"][0]["native"], true);
    }

    #[test]
    fn allocated_menu_limits_rows_and_uses_destination_budget() {
        let mut menu = json!({"groups":[{"source":"codex","providerId":"p","models":[{"id":"omit"},{"id":"keep","contextWindow":300000}]},{"source":"claude-code","providerId":"p","models":[{"id":"keep"}]}]});
        let allocation = json!({"rows":[{"target":{"source":"codex","providerId":"p","model":"keep"},"effort":"high","contextWindow":150000}]});
        filter_allocated(&mut menu, &allocation);
        assert_eq!(menu["groups"].as_array().unwrap().len(), 1);
        assert_eq!(
            menu["groups"][0]["models"],
            json!([{"id":"keep","contextWindow":150000,"effort":"high"}])
        );
    }

    #[test]
    fn four_roles_never_collapse_duplicate_models() -> Result<()> {
        let roles = matou_native_core::provider_launch::parse_claude_role_assignments(
            &json!({"opus":{"providerId":"a","model":"shared","effort":"high"},"sonnet":{"providerId":"a","model":"shared"}}),
        )?;
        let mut menu = json!({"groups":[{"source":"claude-code","providerId":"a","models":[{"id":"shared"},{"id":"not-assigned"}]}]});
        claude_groups(&mut menu, &roles, &Value::Null);
        let models: Vec<_> = menu["groups"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["models"].as_array().unwrap())
            .collect();
        assert_eq!(models.len(), 4);
        assert_eq!(
            models
                .iter()
                .filter(|m| m["id"] == "shared" && m["inherited"] == false)
                .count(),
            2
        );
        assert_eq!(models[1]["inherited"], true);
        assert_ne!(models[0]["role"], models[2]["role"]);
        assert_eq!(models[0]["effort"], "high");
        Ok(())
    }

    #[test]
    fn dsh_switch_with_standard_summary_keeps_both_readbacks() -> Result<()> {
        let mut meta = json!({"providerSource":"codex","providerConfigId":"one","model":"old",
            "agentCompaction":{"source":"codex","providerId":"one","model":"summary"},
            "agentCompactionHash":"1111111111111111"});
        apply_main(
            &mut meta,
            &json!({"providerSource":"codex","providerConfigId":"two",
            "model":"new","agentEndpointHash":"2222222222222222","agentEffort":"low"}),
        );
        let observer = "- insert:\n    - id: matou-dsh-observer\n      config:\n        runId: original\n- id: dsh-tui\n  config:\n    backend: dsh\n";
        let selected = crate::dsh_launch::switch_patch(observer, "same-session", &meta)?;
        let checked = crate::dsh_launch::require_standard(&selected, &meta)?;
        let field = |key: &str| -> Result<Value> {
            Ok(serde_json::from_str(
                checked
                    .lines()
                    .find_map(|l| l.trim().strip_prefix(key))
                    .context("Missing readback")?,
            )?)
        };
        assert_eq!(field("switchId: ")?, "same-session");
        assert_eq!(
            field("switchChoice: ")?,
            json!({"provider":"matou-2222222222222222","model":"new","reasoningEffort":"low"})
        );
        assert_eq!(
            field("standardSummary: ")?,
            json!({"provider":"matou-summary-1111111111111111","model":"summary","mainProvider":"matou-2222222222222222","mainModel":"new"})
        );
        Ok(())
    }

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
        thinking_switch: false,
        via_chat: false,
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
    ensure!(ProviderConfigStore::AGY_MANAGED, "Unverified platform");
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
    let Some((model, window)) = agy::official_binding(&binding.metadata) else {
        // A verified login without a previously observed pair can show the
        // empty group, but can never authorize a model or a switch.
        plan.oauth_identity().context("Google OAuth unavailable")?;
        return Ok(None);
    };
    plan.check_oauth_identity(&binding.metadata)?;
    ensure!(
        !official || (live == window && *from == agy::official_target(model)),
        "Official binding changed"
    );
    Ok(Some(window.min(live)))
}

// Reuse only a unique, observed subscription pair from this same native
// profile. The calling launch must still check OAuth and the resume statusline.
pub(super) fn verified_official(root: &Path, home: &Path, digest: &str) -> Result<Option<Value>> {
    let db = rusqlite::Connection::open_with_flags(
        root.join("matou.sqlite"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let hash =
        antigravity_launch::endpoint_hash(&home.join(".gemini/antigravity-cli").to_string_lossy());
    let mut q=db.prepare("SELECT DISTINCT json_extract(metadata_json,'$.agentOfficial') FROM provider_bindings WHERE provider='antigravity' AND resume_state<>'expired' AND json_extract(metadata_json,'$.agentOfficialRoot')=?1 AND json_extract(metadata_json,'$.agentOAuthIdentity')=?2 LIMIT 2")?;
    let mut rows = q.query([hash.as_str(), digest])?;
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
