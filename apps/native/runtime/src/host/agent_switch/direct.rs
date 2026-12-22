//! Restart the same conversation with a literal --model. Never change CLI defaults.
use super::*;

pub(super) fn describe(
    owner: &ShellOwner,
    store: &ProviderConfigStore,
    id: &str,
    binding: &ProviderBinding,
    snapshot: &Value,
    menu: &mut Value,
) -> Option<()> {
    let run = menu["runId"].as_str()?.to_owned();
    let (gateway, selector, native, used) =
        owner.direct_claude_gateway(id, &run, &binding.provider_session_id)?;
    let projection = gateway.switch_projection()?;
    let source = projection.source.as_ref()?;
    let provider = binding.metadata["providerConfigId"].as_str()?;
    let row = snapshot["providers"]["claude-code"]
        .as_array()?
        .iter()
        .find(|p| p["id"] == provider)?;
    let mut group = menu["groups"]
        .as_array()?
        .iter()
        .find(|g| g["source"] == "claude-code" && g["providerId"] == provider)?
        .clone();
    let original = AgentTarget {
        source: "claude-code".into(),
        provider_id: provider.into(),
        model: native.into(),
    };
    let route = store.resolve_agent("claude-code", &original).ok()?;
    if source.endpoint.as_str().trim_end_matches('/') != route.endpoint.trim_end_matches('/')
        || source.api_key != route.api_key
        || source.via_chat != route.via_chat
        || source.upstream_protocol != route.upstream_protocol
        || snapshot["revision"] != menu["revision"]
    {
        return None;
    }
    let override_state = gateway.direct_override(selector);
    let current = override_state
        .as_ref()
        .and_then(|(m, _, _)| m.as_deref())
        .unwrap_or(native);
    let effort = override_state
        .as_ref()
        .and_then(|(_, _, e)| e.clone())
        .or_else(|| gateway.direct_effort(selector).flatten())
        .or_else(|| {
            projection
                .literal_effort(current)
                .or_else(|| binding.metadata["effort"].as_str())
                .filter(|v| *v != "follow")
                .map(str::to_owned)
        });
    let models = group["models"].as_array_mut()?;
    let metadata = row["modelMetadata"].as_array()?;
    metadata.iter().find(|m| m["id"] == current)?;
    let levels = matou_native_core::provider_config::effort_options(row, "claude-code", current)
        .unwrap_or_default();
    let idle = menu["workStatus"] == "idle";
    let hot_ready = matches!(menu["workStatus"].as_str(), Some("idle" | "error"));
    for m in models.iter_mut() {
        let model = m["id"].as_str()?;
        let destination = AgentTarget { model: model.into(), ..original.clone() };
        let remembered = owner.card_effort(id, "claude-code", &destination).ok()?;
        let level = match remembered {
            Some(level) => level,
            None => projection.literal_effort(model).filter(|v| *v != "follow")
                .or_else(|| owner.initial_claude_effort(id)).map(str::to_owned),
        };
        let level = level.filter(|v| matou_native_core::provider_config::effort_options(
            row, "claude-code", model).is_some_and(|levels| levels.contains(&v.as_str())));
        let capacity = m["contextWindow"].as_u64().unwrap_or_default();
        let fits = capacity > 0 && used.is_none_or(|n| n < capacity);
        let display = metadata
            .iter()
            .find(|item| item["id"] == model)
            .and_then(|item| item["displayName"].as_str())
            .unwrap_or(model)
            .to_owned();
        let compatible = projection.literal_context_window(model).is_some()
            && !matou_native_core::provider_launch::is_claude_gateway_selector(model);
        m["fits"] = if compatible {
            json!(hot_ready && fits)
        } else {
            Value::Null
        };
        m["displayName"] = json!(display);
        m["effort"] = json!(level);
    }
    if !models.iter().any(|m| m["id"] == current) {
        return None;
    }
    let effort = effort
        .or_else(|| {
            owner
                .native_claude_effort(id)
                .filter(|v| levels.contains(v))
                .map(str::to_owned)
        })
        .map(|level| {
            matou_native_core::provider_config::canonical_effort(&route.endpoint, current, &level)
                .to_owned()
        })
        .or_else(|| {
            matou_native_core::provider_config::default_concrete_effort(&levels).map(str::to_owned)
        });
    menu["current"] = json!({"source":"claude-code","providerId":provider,"model":current});
    menu["model"] = json!(current);
    menu["used"] = json!(used.unwrap_or(0));
    menu["liveModel"] = json!(true);
    menu["nativeEffort"] = json!(owner.native_claude_effort(id));
    if idle
        && owner.claude_picker_ready(id, &run)
        && let Some(picker) = projection.direct_picker()
        && picker["options"].as_array().is_some_and(|options| {
            options.iter().any(|item| item["model"] == current)
                && options.iter().all(|item| {
                    group["models"].as_array().is_some_and(|rows| {
                        rows.iter()
                            .any(|row| row["id"] == item["model"] && row["fits"] == true)
                    })
                })
        })
    {
        menu["nativePicker"] = json!(true);
        menu["nativeModels"] = Value::Array(picker["options"].as_array()?.iter()
            .filter(|v| group["models"].as_array().is_some_and(|rows| rows.iter().any(|m|
                m["id"] == v["model"] && matches!(m["effort"].as_str(), None | Some("low" | "medium" | "high" | "max")))))
            .map(|v|v["model"].clone()).collect());
    }
    menu["currentEndpoint"] = group["endpoint"].clone();
    menu["groups"] = json!([group]);
    menu["currentEffort"] = json!(effort);
    if hot_ready && !levels.is_empty() {
        menu["effortOptions"] = json!(levels);
    }
    Some(())
}

#[allow(clippy::too_many_arguments)]
pub(in crate::host) fn change(
    owner: &mut ShellOwner,
    store: &ProviderConfigStore,
    menu: &Value,
    session: &str,
    run: &str,
    binding_id: &str,
    revision: u64,
    target: &AgentTarget,
    request_id: u64,
    effort: Option<String>,
) -> Result<PermissionChange> {
    ensure!(
        menu["liveModel"] == true
            && menu["workStatus"] == "idle"
            && menu["runId"] == run
            && menu["bindingId"] == binding_id
            && menu["revision"] == revision
            && target.source == "claude-code"
            && menu["current"]["providerId"] == target.provider_id
            && menu["groups"][0]["models"]
                .as_array()
                .is_some_and(|rows| rows
                    .iter()
                    .any(|m| m["id"] == target.model && m["fits"] == true)),
        "模型或会话已变化，请重新选择"
    );
    let mut binding = owner.claude_binding(session)?.context("Missing binding")?;
    let (gateway, _, native, _) = owner
        .direct_claude_gateway(session, run, &binding.provider_session_id)
        .context("Gateway unavailable")?;
    let original = AgentTarget {
        model: native.to_owned(),
        ..target.clone()
    };
    let (before, after) = store.switch_routes("claude-code", revision, &original, target)?;
    let projection = gateway.switch_projection().context("Gateway changed")?;
    let source = projection
        .source
        .as_ref()
        .context("Missing gateway source")?;
    ensure!(
        source.api_key == after.api_key
            && source.endpoint.as_str().trim_end_matches('/')
                == after.endpoint.trim_end_matches('/')
            && source.via_chat == after.via_chat && source.upstream_protocol == after.upstream_protocol,
        "供应商连接已变更"
    );
    let state = owner.claude_permission_state(session, &binding)?;
    ensure!(
        binding.resumable && owner.pending_claude_fork(session)?.is_none(),
        "会话暂时无法恢复"
    );
    if !state.unwritten {
        owner.verify_claude_resume_file(session, &binding.provider_session_id)?;
    }
    let mode = binding.metadata["permissionMode"]
        .as_str()
        .context("Permission unknown")?
        .to_owned();
    binding.metadata["directModel"] = json!(true);
    binding.metadata["effort"] = menu["currentEffort"].clone();
    let effort = if original != *target {
        owner.remember_effort(session, "claude-code", &original, menu["currentEffort"].as_str().or_else(|| menu["nativeEffort"].as_str()))?;
        menu["groups"][0]["models"].as_array().and_then(|rows| rows.iter()
            .find(|row| row["id"] == target.model)).and_then(|m| m["effort"].as_str()).map(str::to_owned)
    } else { effort };
    let switch = ModelSwitch {
        request_id,
        original_endpoint: before.endpoint_hash(),
        requested_endpoint: after.endpoint_hash(),
        original,
        requested: target.clone(),
        requested_settings: json!({"directModel":true, "effort":effort}),
        fresh_original: None,
        reverting: false,
        compact: None,
        checkpoint: None,
    };
    let stop = owner.stop_for_provider_relaunch(session)?;
    Ok(PermissionChange {
        claude_carry: Some(crate::owner::ClaudePermissionState {
            unwritten: state.unwritten,
            overrides: None,
        }),
        fresh_route: None,
        profile: LaunchProfile::ClaudeCode,
        binding: Some(binding),
        mode,
        switch: Some(switch),
        phase: PermissionPhase::Stopping(Some(stop)),
    })
}
