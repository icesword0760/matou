//! Unified zero-restart hot-switching for third-party API-key proxies across all
//! four agents (Claude Code, Antigravity, Codex, DSH).
//!
//! Security red line:
//! - Official subscriptions (Antigravity Google OAuth, Codex OpenAI Official,
//!   Codex ChatGPT subscription, Claude Anthropic OAuth/subscription) NEVER pass
//!   through hot proxy rewriting; they always use native CLI flags/restart.
//! - Only same-provider third-party API-key routes backed by a verified local
//!   loopback proxy (`Gateway`, `ChatAdapter`, `compaction::Router` API mode)
//!   may hot-swap `(model, effort)` without restarting the CLI process.

use super::*;
use matou_native_core::provider_config::{AgentRoute, default_concrete_effort, effort_options};

fn is_third_party_source(source: &str) -> bool {
    matches!(source, "claude-code" | "codex" | "dsh" | "antigravity")
}

/// Normalize concrete effort display: remove "模型默认" (`null`) whenever the
/// model supports explicit effort tiers, defaulting unset third-party cards to
/// `high` (or the nearest supported concrete tier).
pub(super) fn normalize_concrete_effort(menu: &mut Value) {
    let levels: Vec<String> = menu["effortOptions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    if levels.is_empty() {
        return;
    }
    let valid_current = menu["currentEffort"]
        .as_str()
        .is_some_and(|level| levels.iter().any(|v| v == level));
    if !valid_current
        && let Some(default_level) = default_concrete_effort(&levels)
    {
        menu["currentEffort"] = json!(default_level);
    }
}

/// Annotate an inspected model menu with `hotEffort` and per-row `hotSwap`
/// flags whenever the card runs behind a verified third-party local proxy.
pub(super) fn annotate_menu(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    run: &str,
    agent: &str,
    menu: &mut Value,
) {
    normalize_concrete_effort(menu);
    if !matches!(menu["workStatus"].as_str(), Some("idle" | "error"))
        || !owner.has_hot_proxy(id, run, agent)
    {
        return;
    }
    let Some(current_source) = menu["current"]["source"].as_str().map(str::to_owned) else {
        return;
    };
    let Some(current_provider) = menu["current"]["providerId"].as_str().map(str::to_owned) else {
        return;
    };
    if !is_third_party_source(&current_source) || current_provider.is_empty() {
        return;
    }
    if menu["effortOptions"]
        .as_array()
        .is_some_and(|levels| !levels.is_empty())
    {
        menu["hotEffort"] = json!(true);
    }
    if !menu["reason"].is_null() {
        return;
    }
    let used = menu["used"].as_u64().unwrap_or(0);
    let claude_direct = agent == "claude-code" && menu["liveModel"] == true;
    // Same-provider models on a third-party API-key proxy can hot-swap whenever
    // the target model's context window can hold the current session usage.
    for group in menu["groups"].as_array_mut().into_iter().flatten() {
        if group["source"] != current_source || group["providerId"] != current_provider {
            continue;
        }
        for model in group["models"].as_array_mut().into_iter().flatten() {
            let Some(model_id) = model["id"].as_str() else {
                continue;
            };
            if model_id.is_empty() {
                continue;
            }
            if claude_direct && matou_native_core::provider_launch::is_claude_gateway_selector(model_id) {
                continue;
            }
            // In Claude role mode, role switches can cross models/providers; keep
            // direct/same-provider model rows eligible only when same provider & no conflicting role.
            if agent == "claude-code" && !claude_direct {
                continue;
            }
            let Some(cap) = model["contextWindow"].as_u64().filter(|c| *c > 0) else {
                continue;
            };
            // Verify the provider still resolves this target on the same connection
            // before advertising hot-swap.
            let target = AgentTarget {
                source: current_source.clone(),
                provider_id: current_provider.clone(),
                model: model_id.to_owned(),
            };
            if !claude_direct && store.resolve_agent(agent, &target).is_err() {
                continue;
            }
            let fits = used < cap;
            model["fits"] = json!(fits);
            if fits {
                model["hotSwap"] = json!(true);
            }
        }
    }
}

fn same_third_party_connection(a: &AgentRoute, b: &AgentRoute) -> bool {
    !a.is_managed_subscription()
        && !b.is_managed_subscription()
        && is_third_party_source(&a.target.source)
        && a.target.source == b.target.source
        && a.target.provider_id == b.target.provider_id
        && !a.target.provider_id.is_empty()
        && a.endpoint.trim_end_matches('/') == b.endpoint.trim_end_matches('/')
        && a.api_key == b.api_key
        && !a.api_key.is_empty()
        && a.via_chat == b.via_chat
        && a.upstream_protocol == b.upstream_protocol
}

fn resolve_target_effort(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    agent: &str,
    target: &AgentTarget,
    fallback_effort: Option<&str>,
) -> Result<Option<String>> {
    let snapshot = store.snapshot()?;
    let row = snapshot["providers"][&target.source]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == target.provider_id));
    let levels: Vec<&str> = row
        .and_then(|r| effort_options(r, agent, &target.model))
        .unwrap_or_default();
    if levels.is_empty() {
        return Ok(None);
    }
    let remembered = owner.card_effort(id, agent, target)?.flatten();
    let chosen = remembered
        .as_deref()
        .or(fallback_effort)
        .filter(|v| levels.contains(v))
        .or_else(|| default_concrete_effort(&levels));
    Ok(chosen.map(str::to_owned))
}

/// Attempt a zero-restart same-provider model hot-swap on a third-party API-key
/// proxy. Returns `Ok(Some(()))` if applied in-place, `Ok(None)` if the request
/// should proceed through the normal restart path, or `Err` on validation failure.
#[allow(clippy::too_many_arguments)]
pub(in crate::host) fn try_switch_model(
    owner: &mut ShellOwner,
    store: &ProviderConfigStore,
    menu: &Value,
    session: &str,
    run: &str,
    binding_id: &str,
    revision: u64,
    target: &AgentTarget,
) -> Result<Option<()>> {
    let Some(agent) = menu["agent"].as_str() else {
        return Ok(None);
    };
    let Some(current_val) = menu.get("current").filter(|v| v.is_object()) else {
        return Ok(None);
    };
    let Ok(original) = serde_json::from_value::<AgentTarget>(current_val.clone()) else {
        return Ok(None);
    };
    if original.source != target.source
        || original.provider_id != target.provider_id
        || !is_third_party_source(&target.source)
        || target.provider_id.is_empty()
    {
        return Ok(None);
    }
    if !owner.has_hot_proxy(session, run, agent) {
        return Ok(None);
    }
    let row_hot = menu["groups"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|g| g["source"] == target.source && g["providerId"] == target.provider_id)
        .and_then(|g| g["models"].as_array())
        .and_then(|rows| rows.iter().find(|m| m["id"] == target.model))
        .is_some_and(|m| m["hotSwap"] == true && m["fits"] == true);
    if !row_hot {
        return Ok(None);
    }
    ensure!(
        matches!(menu["workStatus"].as_str(), Some("idle" | "error"))
            && menu["reason"].is_null()
            && menu["runId"] == run
            && menu["bindingId"] == binding_id
            && menu["revision"] == revision,
        "会话或模型状态已变化，请重新选择"
    );
    ensure!(original != *target, "已是当前模型");

    // Claude direct-API hot-swap via Gateway (zero PTY picker, zero terminal print)
    if agent == "claude-code" && menu["liveModel"] == true {
        let binding = owner.claude_binding(session)?.context("Missing binding")?;
        ensure!(binding.id == binding_id, "会话已变化，请重新选择");
        let (gateway, _, _, used) = owner
            .direct_claude_gateway(session, run, &binding.provider_session_id)
            .context("Gateway unavailable")?;
        let projection = gateway.switch_projection().context("Gateway changed")?;
        let source = projection.source.as_ref().context("Missing gateway source")?;
        ensure!(
            source.subscription.is_none() && source.official_oauth.is_none(),
            "官方订阅不支持代理热切"
        );
        let (before, after) = store.switch_routes("claude-code", revision, &original, target)?;
        ensure!(
            same_third_party_connection(&before, &after)
                && source.endpoint.as_str().trim_end_matches('/')
                    == after.endpoint.trim_end_matches('/')
                && source.api_key == after.api_key
                && source.via_chat == after.via_chat && source.upstream_protocol == after.upstream_protocol,
            "供应商连接已变更，请重新选择"
        );
        let target_window = projection
            .literal_context_window(&target.model)
            .unwrap_or(after.capacity);
        ensure!(used.is_none_or(|n| n < target_window), "目标模型上下文窗口不足");

        owner.remember_effort(
            session,
            "claude-code",
            &original,
            menu["currentEffort"].as_str(),
        )?;
        let next_effort = resolve_target_effort(
            owner,
            store,
            session,
            "claude-code",
            target,
            after.effort.as_deref(),
        )?;
        owner.apply_hot_claude_direct(
            session,
            run,
            &binding,
            &target.provider_id,
            &target.model,
            target_window,
            next_effort,
        )?;
        return Ok(Some(()));
    }

    if !matches!(agent, "antigravity" | "codex" | "dsh") {
        return Ok(None);
    }
    let (before, after) = store.switch_routes(agent, revision, &original, target)?;
    ensure!(
        same_third_party_connection(&before, &after),
        "跨供应商或连接变更需要重启切换"
    );
    let used = menu["used"].as_u64().unwrap_or(0);
    ensure!(used < after.capacity, "目标模型上下文窗口不足");

    let binding = if menu["freshCard"] == true {
        ensure!(
            owner.environment_provider_binding(session, agent)?.is_none(),
            "会话已开始对话，请重新选择"
        );
        None
    } else {
        let b = owner
            .environment_provider_binding(session, agent)?
            .context("Missing binding")?;
        ensure!(b.id == binding_id, "会话已变化，请重新选择");
        Some(b)
    };

    owner.remember_effort(session, agent, &original, menu["currentEffort"].as_str())?;
    let next_effort = resolve_target_effort(
        owner,
        store,
        session,
        agent,
        target,
        after.effort.as_deref(),
    )?;
    owner.apply_hot_third_party_switch(
        session,
        run,
        agent,
        binding.as_ref(),
        &after,
        next_effort,
    )?;
    Ok(Some(()))
}

/// Attempt a zero-restart effort hot-change on a third-party API-key proxy.
/// Returns `Ok(Some(()))` if applied in-place, or `Ok(None)` if this card
/// requires a CLI restart (e.g. official OAuth or non-proxied direct CLI).
#[allow(clippy::too_many_arguments)]
pub(in crate::host) fn try_set_effort(
    owner: &mut ShellOwner,
    store: &ProviderConfigStore,
    menu: &Value,
    session: &str,
    run: &str,
    binding_id: &str,
    revision: u64,
    target: &AgentTarget,
    role: Option<&str>,
    level: &str,
) -> Result<Option<()>> {
    let Some(agent) = menu["agent"].as_str() else {
        return Ok(None);
    };
    if menu["hotEffort"] != true || !owner.has_hot_proxy(session, run, agent) {
        return Ok(None);
    }
    let levels = menu["effortOptions"]
        .as_array()
        .context("当前会话暂不能调整推理强度")?;
    ensure!(
        matches!(menu["workStatus"].as_str(), Some("idle" | "error"))
            && menu["runId"] == run
            && menu["bindingId"] == binding_id
            && menu["revision"] == revision
            && menu["current"] == json!(target)
            && menu["currentRole"] == json!(role)
            && menu["currentEffort"] != json!(level)
            && levels.contains(&json!(level)),
        "会话或可用档位已变化，请重新选择"
    );

    if agent == "claude-code" {
        let binding = owner.claude_binding(session)?.context("Missing binding")?;
        ensure!(binding.id == binding_id, "会话已变化，请重新选择");
        if menu["liveModel"] == true {
            let (gateway, _, _, _) = owner
                .direct_claude_gateway(session, run, &binding.provider_session_id)
                .context("Gateway unavailable")?;
            let projection = gateway.switch_projection().context("Gateway changed")?;
            let source = projection.source.as_ref().context("Missing gateway source")?;
            ensure!(
                source.subscription.is_none() && source.official_oauth.is_none(),
                "官方订阅不支持代理热切"
            );
            let route = store.resolve_agent("claude-code", target)?;
            let target_window = projection
                .literal_context_window(&target.model)
                .unwrap_or(route.capacity);
            owner.remember_effort(session, "claude-code", target, Some(level))?;
            owner.apply_hot_claude_direct(
                session,
                run,
                &binding,
                &target.provider_id,
                &target.model,
                target_window,
                Some(level.to_owned()),
            )?;
            return Ok(Some(()));
        }
        // Role-based Claude third-party card: update Gateway session effort in place
        let role = role.context("Missing role")?;
        owner
            .effort_gateway(session, run, &binding.provider_session_id, role)
            .context("Claude route changed")?
            .set_session_effort(role, Some(level.to_owned()))?;
        let key = AgentTarget {
            source: format!("claude-role/{role}/claude-code"),
            provider_id: claude_reference(&target.source, &target.provider_id),
            model: target.model.clone(),
        };
        owner.remember_effort(session, "claude-code", &key, Some(level))?;
        return Ok(Some(()));
    }

    if !matches!(agent, "antigravity" | "codex" | "dsh") {
        return Ok(None);
    }
    let route = store.resolve_agent(agent, target)?;
    ensure!(
        !route.is_managed_subscription()
            && is_third_party_source(&target.source)
            && !target.provider_id.is_empty(),
        "官方连接不支持代理热切"
    );
    let binding = if menu["freshCard"] == true {
        ensure!(
            owner.environment_provider_binding(session, agent)?.is_none(),
            "会话已开始对话，请重新选择"
        );
        None
    } else {
        let b = owner
            .environment_provider_binding(session, agent)?
            .context("Missing binding")?;
        ensure!(b.id == binding_id, "会话已变化，请重新选择");
        Some(b)
    };
    owner.remember_effort(session, agent, target, Some(level))?;
    owner.apply_hot_third_party_switch(
        session,
        run,
        agent,
        binding.as_ref(),
        &route,
        Some(level.to_owned()),
    )?;
    Ok(Some(()))
}
