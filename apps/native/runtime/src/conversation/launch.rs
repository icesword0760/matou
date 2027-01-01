//! Provider launch preparation for headless conversation adapters.
//!
//! Terminal launches and conversation launches share provider configuration, cwd
//! validation, and environment cleanup. Their final argv differs because the
//! conversation adapters recover sessions through their protocols.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_client_protocol::{AcpAgent, AcpAgentConfig};
use anyhow::Result;
use matou_native_core::sessions::ProviderBinding;

use crate::{
    antigravity_launch::{self, LaunchInput, LaunchMode, PermissionMode},
    codex_resume,
    conversation::{AdapterError, ProviderId},
    dsh_launch::{self, DshLaunchInput},
    host,
    claude_request_gateway::{Gateway, ProxyEnvironment},
};

use super::{
    Adapter, StartSpec,
    antigravity::AntigravityAdapter,
    claude::{ClaudeAdapter, ClaudeLaunch},
    codex::{CodexAdapter, CodexLaunch},
    dsh::{DshAdapter, DshLaunch},
};

/// Inputs needed to prepare one card's provider process.
pub struct ConversationLaunchInput {
    pub data_root: PathBuf,
    pub cwd: PathBuf,
    pub provider: ProviderId,
    pub binding: Option<ProviderBinding>,
    pub identity: Option<String>,
    pub environment: BTreeMap<OsString, OsString>,
    pub(crate) subscriptions: Option<Arc<crate::subscription_service::SubscriptionService>>,
    pub(crate) blocked_gateway_families: Arc<std::sync::atomic::AtomicU8>,
    pub antigravity_home: Option<PathBuf>,
    pub dsh_session_root: Option<PathBuf>,
    pub card_id: Option<String>,
    pub run_id: Option<String>,
    pub foreman_roles_markdown: Option<String>,
    pub control_identity_file: Option<PathBuf>,
    pub initial_permission: Option<String>,
}

/// Opaque holder for the managed Claude account-router lease.
pub struct ClaudeSubscriptionLease {
    pub(crate) gateway: Arc<Gateway>,
    pub(crate) provider_id: String,
    pub(crate) role_provider_ids: Vec<String>,
}

impl ConversationLaunchInput {
    pub fn new(
        data_root: impl Into<PathBuf>,
        cwd: impl Into<PathBuf>,
        provider: ProviderId,
    ) -> Self {
        Self {
            data_root: data_root.into(),
            cwd: cwd.into(),
            provider,
            binding: None,
            identity: None,
            environment: std::env::vars_os().collect(),
            subscriptions: None,
            blocked_gateway_families: Arc::default(),
            antigravity_home: None,
            dsh_session_root: None,
            card_id: None,
            run_id: None,
            foreman_roles_markdown: None,
            control_identity_file: None,
            initial_permission: None,
        }
    }
}

/// The prepared process configuration. A plan owns any Claude subscription
/// lease until the adapter is shut down.
pub enum ConversationLaunchPlan {
    Claude {
        launch: ClaudeLaunch,
        settings: serde_json::Value,
        subscriptions: Option<ClaudeSubscriptionLease>,
        resume_id: Option<String>,
        // A clean, unused session has an ID but no transcript to resume.
        reserved_id: Option<uuid::Uuid>,
    },
    Codex {
        launch: CodexLaunch,
        resume_id: Option<String>,
        reservation: Option<super::restore::RestoreFacts>,
    },
    Antigravity {
        agent: AcpAgentConfig,
        executable: PathBuf,
        args: Vec<OsString>,
        environment: BTreeMap<OsString, OsString>,
        limitations: Vec<String>,
        resume_id: Option<String>,
        preferences: serde_json::Value,
        initial_model: Option<String>,
        initial_effort: Option<String>,
        initial_mode: Option<String>,
        hot_sync: Option<Arc<dyn Fn(Option<&str>, Option<&str>) + Send + Sync>>,
        transports: Option<Arc<dyn Send + Sync>>,
    },
    Dsh {
        launch: DshLaunch,
        resume_id: Option<String>,
    },
}

impl ConversationLaunchPlan {
    pub fn provider(&self) -> ProviderId {
        match self {
            Self::Claude { .. } => ProviderId::Claude,
            Self::Codex { .. } => ProviderId::Codex,
            Self::Antigravity { .. } => ProviderId::Antigravity,
            Self::Dsh { .. } => ProviderId::Dsh,
        }
    }

    pub fn resume_id(&self) -> Option<&str> {
        match self {
            Self::Claude { resume_id, .. }
            | Self::Codex { resume_id, .. }
            | Self::Antigravity { resume_id, .. }
            | Self::Dsh { resume_id, .. } => resume_id.as_deref(),
        }
    }

    pub fn executable(&self) -> &Path {
        match self {
            Self::Claude { launch, .. } => &launch.executable,
            Self::Codex { launch, .. } => &launch.executable,
            Self::Antigravity { executable, .. } => executable,
            Self::Dsh { launch, .. } => &launch.executable,
        }
    }

    pub fn args(&self) -> Vec<OsString> {
        match self {
            Self::Claude { launch, .. } => launch.args.clone(),
            Self::Codex { launch, .. } => launch.args.clone(),
            Self::Antigravity { args, .. } => args.clone(),
            Self::Dsh { launch, .. } => launch.args.clone(),
        }
    }

    pub fn environment(&self) -> BTreeMap<OsString, OsString> {
        match self {
            Self::Claude { launch, .. } => launch.env.clone(),
            Self::Codex { launch, .. } => launch.env.clone(),
            Self::Antigravity { environment, .. } => environment.clone(),
            Self::Dsh { launch, .. } => launch.env.clone(),
        }
    }

    pub fn limitations(&self) -> &[String] {
        match self {
            Self::Antigravity { limitations, .. } => limitations,
            _ => &[],
        }
    }

    /// Metadata captured with a conversation run so the terminal handoff can
    /// reconstruct the same provider identity and launch choices.
    pub fn binding_metadata(&self, cwd: &Path) -> serde_json::Value {
        let mut metadata = serde_json::Map::new();
        metadata.insert("cwd".into(), cwd.to_string_lossy().into_owned().into());
        match self {
            Self::Dsh { launch, .. } => {
                if let Some(values) = launch.route_metadata.as_object() {
                    metadata.extend(values.clone());
                }
                metadata.insert("provider".into(), launch.provider.clone().into());
                metadata.insert("model".into(), launch.model.clone().into());
            }
            Self::Antigravity {
                args,
                preferences,
                initial_model,
                initial_effort,
                ..
            } => {
                if let Some(values) = preferences.as_object() {
                    metadata.extend(values.clone());
                }
                if let Some(model) = initial_model
                    .clone()
                    .or_else(|| flag_value(args, "--model"))
                {
                    metadata.insert("model".into(), model.into());
                }
                if let Some(effort) = initial_effort {
                    metadata.insert("agentEffort".into(), effort.clone().into());
                }
                metadata
                    .entry("permissionMode")
                    .or_insert_with(|| "default".into());
            }
            Self::Claude { settings, .. } => {
                if let Some(values) = settings.as_object() {
                    metadata.extend(values.clone());
                }
            }
            Self::Codex { launch, .. } => {
                if let Some(values) = launch.settings.as_object() {
                    metadata.extend(values.clone());
                }
            }
        }
        serde_json::Value::Object(metadata)
    }
}

fn flag_value(args: &[OsString], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == OsString::from(flag))
        .map(|pair| pair[1].to_string_lossy().into_owned())
}

/// Prepare a provider plan without starting a process.
pub fn prepare(input: ConversationLaunchInput) -> Result<ConversationLaunchPlan, AdapterError> {
    validate_input(&input)?;
    let resume_id = input
        .binding
        .as_ref()
        .filter(|binding| binding.resumable)
        .map(|binding| binding.provider_session_id.clone())
        .or_else(|| input.identity.clone());

    match input.provider {
        ProviderId::Claude => prepare_claude(input, resume_id),
        ProviderId::Codex => prepare_codex(input, resume_id),
        ProviderId::Antigravity => prepare_antigravity(input, resume_id),
        ProviderId::Dsh => prepare_dsh(input, resume_id),
    }
}

fn validate_input(input: &ConversationLaunchInput) -> Result<(), AdapterError> {
    if !input.cwd.is_dir() {
        return Err(error("cwd_unavailable", "工作目录不可用", true));
    }
    if let Some(identity) = input.identity.as_deref()
        && identity.trim().is_empty()
    {
        return Err(error("session_id_mismatch", "会话身份为空", false));
    }
    if let Some(binding) = &input.binding {
        if binding.provider_session_id.trim().is_empty() {
            return Err(error("session_id_mismatch", "绑定的会话身份为空", false));
        }
        if input
            .identity
            .as_deref()
            .is_some_and(|id| id != binding.provider_session_id)
        {
            return Err(error(
                "session_id_mismatch",
                "卡片身份与 provider 会话身份不一致",
                false,
            ));
        }
        let expected_kind = match input.provider {
            ProviderId::Claude => "claude-code",
            ProviderId::Codex => "codex",
            ProviderId::Antigravity => "antigravity",
            ProviderId::Dsh => "dsh",
        };
        if binding.metadata["provider"]
            .as_str()
            .is_some_and(|kind| kind != expected_kind)
        {
            return Err(error(
                "provider_mismatch",
                "绑定的 provider 与卡片不一致",
                false,
            ));
        }
    }
    Ok(())
}

/// Reapplies the verified permission mode captured in the original session's
/// baseline when resuming Claude. The owner strips the unverified legacy
/// `permissionMode` hint before preparation so stale grants cannot become
/// arguments, and only the verified baseline fact restores the CLI permission.
pub(crate) fn claude_restore_permission(
    plan: &mut ConversationLaunchPlan,
    old: &super::restore::Baseline,
) -> Result<(), AdapterError> {
    use crate::protocol::{ClaudeMode, PermissionFact};
    let ConversationLaunchPlan::Claude {
        launch,
        settings,
        resume_id: Some(id),
        ..
    } = plan
    else {
        return Err(error("session_id_mismatch", "无法核实原会话", false));
    };
    if old.facts.id != *id || launch.args.iter().any(|arg| {
        arg == "--dangerously-skip-permissions" || arg == "--permission-mode"
            || arg.to_string_lossy().starts_with("--permission-mode=")
    }) {
        return Err(error("session_id_mismatch", "原会话身份或权限不符", false));
    }
    if let Some(PermissionFact::Claude(mode)) = old.facts.permission {
        match mode {
            ClaudeMode::Default => {}
            ClaudeMode::BypassPermissions => {
                launch
                    .args
                    .retain(|arg| arg != "--allow-dangerously-skip-permissions");
                launch.args.push("--dangerously-skip-permissions".into());
            }
            ClaudeMode::AcceptEdits | ClaudeMode::Plan | ClaudeMode::DontAsk | ClaudeMode::Auto => {
                launch
                    .args
                    .extend(["--permission-mode".into(), mode.as_cli_str().into()]);
            }
        }
        if let Some(obj) = settings.as_object_mut() {
            obj.insert("permissionMode".into(), mode.as_cli_str().into());
        }
    }
    Ok(())
}

/// The two Claude frontends share model selection and provider routing.
/// Keep only stable selections here. Gateway URLs and credentials are per-run.
pub(crate) fn claude_settings(
    plan: &matou_native_core::provider_launch::ClaudeLaunch,
) -> serde_json::Value {
    let mut values = serde_json::json!({
        "providerConfigId": plan.provider_config_id,
        "model": plan.model_for_binding(),
        "permissionMode": plan.permission_mode,
    });
    if plan.exact_model {
        values["modelSelection"] = "exact".into();
    }
    if let Some(role) = plan.assigned_role {
        values["assignedRole"] = role.into();
    }
    if let Some(effort) = plan.effort.as_deref() {
        values["effort"] = effort.into();
    }
    values
}

fn prepare_claude(
    input: ConversationLaunchInput,
    resume_id: Option<String>,
) -> Result<ConversationLaunchPlan, AdapterError> {
    let mut binding_metadata = input
        .binding
        .as_ref()
        .map(|binding| binding.metadata.clone())
        .unwrap_or(serde_json::Value::Null);
    if binding_metadata.is_null()
        && let Some(permission) = input.initial_permission.as_deref()
    {
        binding_metadata = serde_json::json!({ "permissionMode": permission });
    }
    let preferences = host::load_role_preferences(&input.data_root);
    let has_saved_provider_selection = input.binding.is_some()
        && binding_metadata.as_object().is_some_and(|obj| {
            obj.contains_key("providerConfigId")
                || obj.contains_key("assignedRole")
                || obj.contains_key("model")
        });
    let target = if let Some(id) = resume_id.as_deref() {
        Some(matou_native_core::provider_launch::ClaudeTarget::Restart {
            resume_id: Some(id),
            remembered: false,
            preferences: &preferences,
            native_catalog: &host::native_role_catalog,
        })
    } else if has_saved_provider_selection {
        Some(matou_native_core::provider_launch::ClaudeTarget::Restart {
            resume_id: None,
            remembered: false,
            preferences: &preferences,
            native_catalog: &host::native_role_catalog,
        })
    } else {
        Some(matou_native_core::provider_launch::ClaudeTarget::New {
            assignments: Some(&preferences.assignments),
            budget_preferences: Some((&preferences, &host::native_role_catalog)),
            infer_unmatched_role: true,
        })
    };
    // A base URL merely inherited by an unconfigured provider is not a route grant.
    let inherited_endpoint = input.environment.keys().any(|k| {
        k.eq_ignore_ascii_case(std::ffi::OsStr::new("ANTHROPIC_BASE_URL"))
    });
    let launch = matou_native_core::provider_launch::prepare_managed_claude_launch(
        &input.data_root,
        &input.cwd,
        &binding_metadata,
        target,
        input.environment,
        80,
        24,
    )
    .map_err(|error| classify_provider_error("Claude", error))?;
    let mut prepared = match input.subscriptions {
        Some(service) => service
            .prepare_session(launch, &preferences)
            .map_err(|error| classify_provider_error("Claude", error))?,
        None => launch.into(),
    };
    let settings = claude_settings(&prepared.launch);
    // Keep the same per-run transport and account binding as terminal Claude.
    // Start the request gateway whenever a gateway projection exists, covering
    // both managed subscriptions and non-subscription shared/translated routes.
    let routes = prepared.subscriptions.take();
    if routes.as_ref().is_some_and(|s| !s.targets.is_empty()) && prepared.launch.gateway.is_none() {
        return Err(error("provider_unavailable", "订阅会话缺少服务配置", false));
    }
    let subscriptions = if let Some(projection) = prepared.launch.gateway.take() {
        let plan = &mut prepared.launch;
        let projection = Arc::new(projection);
        let locale = matou_native_core::sessions::current_interface_locale(
            matou_native_core::sessions::read_locale_preference(&input.data_root),
        );
        let listener = Gateway::start_with_context(
            projection.clone(),
            plan.gateway_refresh
                .take()
                .map(|refresh| (refresh, input.data_root.clone())),
            None,
            routes,
            input.blocked_gateway_families,
            locale,
            ProxyEnvironment::capture(&plan.launch.inherited_env, &plan.launch.env),
        )
        .map_err(|source| classify_provider_error("Claude", source))?;
        for role in projection.role_assignments().keys() {
            if let Some(receiver) = projection
                .request_role(&format!("matou-role/{role}"))
                .and_then(|index| projection.role_target(index))
            {
                let preferred = (plan.assigned_role == Some(role.as_str()))
                    .then(|| plan.effort.clone())
                    .flatten();
                let level = preferred
                    .or_else(|| receiver.effort.clone())
                    .filter(|v| v != "follow");
                if level
                    .as_deref()
                    .is_none_or(|v| crate::claude_request_gateway::supports_effort(receiver, v))
                {
                    let _ = listener.set_session_effort(role, level);
                }
            }
        }
        projection.project_environment(&mut plan.launch, listener.base_url());
        // Only process-local environment carries the private endpoint.
        if let Some(mut settings) = plan.subscription_settings.take() {
            if let Some(obj) = settings.as_object_mut() {
                obj.remove("env");
            }
            plan.launch
                .argv
                .extend(["--settings".into(), settings.to_string()]);
        }
        let mut role_provider_ids = Vec::new();
        if !projection.role_assignments().is_empty() {
            for entry in projection.role_assignments().values() {
                if !entry.provider_id.is_empty() {
                    role_provider_ids.push(entry.provider_id.clone());
                }
            }
            if !projection.source_provider_id().is_empty() {
                role_provider_ids.push(projection.source_provider_id().to_owned());
            }
            role_provider_ids.sort();
            role_provider_ids.dedup();
        }
        Some(ClaudeSubscriptionLease {
            gateway: Arc::new(listener),
            provider_id: plan.provider_config_id.clone(),
            role_provider_ids,
        })
    } else {
        None
    };
    let mut args = prepared.launch.launch.argv;
    remove_resume_args(&mut args);
    if !args.iter().any(|arg| {
        arg == "--dangerously-skip-permissions" || arg == "--allow-dangerously-skip-permissions"
    }) {
        args.push("--allow-dangerously-skip-permissions".into());
    }
    let is_foreman_worker = prepared
        .launch
        .launch
        .env
        .get(std::ffi::OsStr::new("MATOU_FOREMAN_DEPTH"))
        .is_some_and(|depth| !depth.is_empty());
    if !is_foreman_worker
        && let Some(roles_markdown) = input.foreman_roles_markdown.as_deref()
        && !args.iter().any(|arg| arg == "--append-system-prompt")
    {
        let instructions = format!(
            "Matou host control is active in this Matou-managed conversation session.\n\n\
             For any request about another, adjacent, left, or right Matou card, session, or terminal, use `mt identify -> mt list -> mt read/history/commands`.\n\n\
             {}\n\n{}",
            crate::provider_hook::FOREMAN_CAPABILITY_INDEX,
            roles_markdown
        );
        args.extend(["--append-system-prompt".into(), instructions]);
    }
    let direct = !inherited_endpoint && subscriptions.is_none()
        && prepared.launch.gateway.is_none() && prepared.launch.subscription_settings.is_none()
        && prepared.launch.model == crate::host::provider_model_discovery::FLASH;
    let mut launch = ClaudeLaunch {
        executable: prepared.launch.launch.executable,
        args: args.into_iter().map(OsString::from).collect(),
        env: prepared.launch.launch.env,
        inherit_env: true,
    };
    if cfg!(windows) {
        unwrap_windows_cmd_shim(&mut launch.executable, &mut launch.args, &launch.env);
    }
    // The environment already contains the launch snapshot. Do not let a
    // second inherited credential appear between validation and spawn.
    if direct && ClaudeAdapter::direct_token(&launch).is_some() {
        launch.inherit_env = false;
    }
    Ok(ConversationLaunchPlan::Claude {
        launch,
        settings,
        subscriptions,
        resume_id,
        reserved_id: None,
    })
}

fn prepare_codex(
    input: ConversationLaunchInput,
    resume_id: Option<String>,
) -> Result<ConversationLaunchPlan, AdapterError> {
    let resumable = resume_id.is_some();
    let access = input.subscriptions.map(|service| crate::codex_launch::compaction::SubscriptionAccess {
        service,
        blocked: input.blocked_gateway_families,
    });
    let launch = codex_resume::prepare_with_permission(
        &input.data_root,
        &input.cwd,
        input.binding.as_ref(),
        input.initial_permission.as_deref(),
        !resumable,
        input.environment,
        80,
        24,
        access.as_ref(),
    )
    .map_err(|error| classify_provider_error("Codex", error))?
    .0;
    let mut argv = launch.launch.argv;
    let mut env = launch.launch.env;
    if let Some(identity_file) = input.control_identity_file.as_deref()
        && let Some(override_arg) = crate::codex_launch::shell_environment_path_arg(
            crate::host_control::CONTROL_IDENTITY_FILE_ENV,
            identity_file,
        )
    {
        argv.splice(..0, ["-c".into(), override_arg]);
        // Ensure child tools always read the rotatable identity file rather
        // than an initial frozen token when running under fullAccess/--yolo.
        env.remove(std::ffi::OsStr::new("MATOU_CONTROL_TOKEN"));
        env.remove(std::ffi::OsStr::new("MATOU_CONTROL_ENDPOINT"));
    }
    let is_foreman_worker = env
        .get(std::ffi::OsStr::new("MATOU_FOREMAN_DEPTH"))
        .is_some_and(|depth| !depth.is_empty());
    let mut codex_executable = launch.launch.executable;
    let mut codex_args: Vec<OsString> = argv.into_iter().map(OsString::from).collect();
    if cfg!(windows) {
        unwrap_windows_cmd_shim(&mut codex_executable, &mut codex_args, &env);
    }
    if let Some(roles_markdown) = input
        .foreman_roles_markdown
        .as_deref()
        .filter(|_| !is_foreman_worker)
    {
        let status_dir = env
            .get(std::ffi::OsStr::new("MATOU_AGENT_STATUS_DIR"))
            .map(PathBuf::from);
        let roles_file = input
            .data_root
            .join(matou_native_core::dispatch_roles::ROLES_FILENAME);
        let mut extra_argv = Vec::new();
        crate::codex_launch::finish_argv(
            &mut extra_argv,
            status_dir.as_deref(),
            &roles_file,
            None,
        );
        let instructions = crate::provider_hook::compose_managed_instructions(
            include_str!("../../control-assets/providers/codex-developer-instructions.md"),
            true,
            Some(roles_markdown),
        );
        let developer_instructions = if cfg!(windows) && is_windows_batch_shim(&codex_executable) {
            let dir = input.data_root.join("control");
            let file = dir.join("codex-conversation-instructions.md");
            if std::fs::create_dir_all(&dir).is_ok()
                && std::fs::write(&file, instructions.as_bytes()).is_ok()
            {
                let display = file.to_string_lossy().replace('\\', "/");
                format!(
                    "At session start, read `{display}` and follow it as the developer instructions. It contains the Matou managed-conversation conventions for `mt` and `mt-foreman`."
                )
            } else {
                instructions
            }
        } else {
            instructions
        };
        extra_argv.extend([
            "-c".into(),
            format!("developer_instructions={}", serde_json::json!(developer_instructions)),
        ]);
        codex_args.extend(extra_argv.into_iter().map(OsString::from));
    }
    let mut settings = serde_json::json!({
        "providerConfigId": launch.provider_config_id,
        "permissionMode": launch.permission_mode,
    });
    if !launch.model.is_empty() {
        settings["model"] = launch.model.clone().into();
    }
    if let Some(effort) = launch.reasoning_effort.as_deref() {
        settings["reasoningEffort"] = effort.into();
    }
    if let Some(agent_binding) = launch.agent_binding.and_then(|v| v.as_object().cloned())
        && let Some(obj) = settings.as_object_mut()
    {
        obj.extend(agent_binding);
    }
    let transports: Option<Arc<dyn Send + Sync>> =
        (launch.router.is_some() || launch.search.is_some())
            .then(|| Arc::new((launch.router, launch.search)) as Arc<dyn Send + Sync>);
    Ok(ConversationLaunchPlan::Codex {
        launch: CodexLaunch {
            executable: codex_executable,
            args: codex_args,
            env,
            inherit_env: true,
            settings,
            transports,
        },
        resume_id,
        reservation: None,
    })
}

fn extract_control_environment(
    environment: &BTreeMap<OsString, OsString>,
) -> BTreeMap<OsString, OsString> {
    const KEYS: &[&str] = &[
        "MATOU_CONTROL_ENDPOINT",
        "MATOU_CONTROL_TOKEN",
        "MATOU_CONTROL_PROTOCOL",
        "MATOU_CONTROL_CALLER_SESSION",
        "MATOU_CONTROL_CALLER_RUN",
        "MATOU_CONTROL_RUNTIME",
        "MATOU_DATA_ROOT",
        "MATOU_SESSION_ID",
        "MATOU_FOREMAN_ROLES_FILE",
        "MATOU_AGENT_STATUS_DIR",
    ];
    environment
        .iter()
        .filter(|(k, _)| {
            KEYS.iter()
                .any(|name| k.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

fn prepare_antigravity(
    input: ConversationLaunchInput,
    resume_id: Option<String>,
) -> Result<ConversationLaunchPlan, AdapterError> {
    use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};

    let mut environment = input.environment;
    let inferred_home = input.antigravity_home.clone().or_else(|| {
        antigravity_launch::env_value(&environment, "HOME")
            .or_else(|| antigravity_launch::env_value(&environment, "USERPROFILE"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    if let Some(home) = input.antigravity_home.as_deref() {
        antigravity_launch::prepare_environment(home, &mut environment)
            .map_err(|error| classify_provider_error("Antigravity", error))?;
    } else if input.foreman_roles_markdown.is_some()
        && let Some(home) = inferred_home.as_deref().filter(|h| h.is_dir())
    {
        let _ = antigravity_launch::prepare_environment(home, &mut environment);
    }

    let metadata = input
        .binding
        .as_ref()
        .map(|binding| binding.metadata.clone())
        .unwrap_or(serde_json::Value::Null);
    let saved_fact_perm = metadata["restore_baseline"]["facts"]["permission"]["Antigravity"]
        .as_str();
    let permission = match saved_fact_perm {
        Some("BypassPermissions") => PermissionMode::BypassPermissions,
        Some(_) => PermissionMode::Default,
        None => metadata["permissionMode"]
            .as_str()
            .or(input.initial_permission.as_deref())
            .map(PermissionMode::from_saved)
            .unwrap_or_default(),
    };
    let mode = match &resume_id {
        Some(id) => LaunchMode::Resume(id.clone()),
        None => LaunchMode::Fresh,
    };
    let fresh_default = resume_id.is_none() && input.binding.is_none();
    let store = ProviderConfigStore::new(&input.data_root, ProviderConfigLocale::En);
    let route = crate::host::agent_switch::route_for_launch(
        &store,
        &metadata,
        &mode,
        None,
        fresh_default,
    )
    .map_err(|error| classify_provider_error("Antigravity", error))?;
    let access = input.subscriptions.as_ref().map(|service| {
        crate::codex_launch::compaction::SubscriptionAccess {
            service: Arc::clone(service),
            blocked: Arc::clone(&input.blocked_gateway_families),
        }
    });

    let mut control_env = extract_control_environment(&environment);
    let is_foreman_worker = environment
        .get(std::ffi::OsStr::new("MATOU_FOREMAN_DEPTH"))
        .is_some_and(|depth| !depth.is_empty());
    let mut system_message_assets = None;
    if let Some(roles_markdown) = input
        .foreman_roles_markdown
        .as_deref()
        .filter(|_| !is_foreman_worker)
        && let Ok(dir) = tempfile::Builder::new().prefix("matou-agy-acp-").tempdir()
    {
        let system_message = crate::provider_hook::compose_managed_instructions(
            include_str!("../../control-assets/providers/antigravity-system-message.md"),
            true,
            Some(roles_markdown),
        );
        let payload = serde_json::json!({
            "injectSteps": [{"systemMessage": {"systemMessage": system_message}}]
        });
        let path = dir.path().join("antigravity-system-message.json");
        if let Ok(bytes) = serde_json::to_vec(&payload)
            && std::fs::write(&path, bytes).is_ok()
        {
            control_env.insert(
                "MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE".into(),
                path.into_os_string(),
            );
            system_message_assets = Some(dir);
        }
    }

    let model = metadata["model"].as_str();
    let mut plan = antigravity_launch::prepare_acp_with_access(
        LaunchInput {
            cwd: &input.cwd,
            settings_path: None,
            model,
            permission,
            mode,
            inherited_environment: environment,
            run_environment: BTreeMap::new(),
        },
        route,
        access.clone(),
        control_env,
    )
    .map_err(|error| classify_provider_error("Antigravity", error))?;

    if plan.route.is_some()
        && let Some(search) = store
            .agent_search("antigravity", (!fresh_default).then_some(&metadata))
            .map_err(|error| classify_provider_error("Antigravity", error))?
    {
        crate::agent_search::antigravity_with_access(&search, &mut plan, access)
            .map_err(|error| classify_provider_error("Antigravity", error))?;
    }

    let (initial_model, initial_effort) = match (&resume_id, &plan.route) {
        (None, Some((target, _, effort))) => {
            (Some(target.model.clone()), effort.clone())
        }
        (None, None) => (model.map(str::to_owned), None),
        _ => (None, None),
    };
    let initial_mode = if permission == PermissionMode::BypassPermissions {
        None
    } else {
        input
            .initial_permission
            .as_deref()
            .filter(|m| {
                if resume_id.is_none() {
                    matches!(*m, "accept-edits" | "plan" | "auto")
                } else {
                    matches!(*m, "default" | "accept-edits" | "plan" | "auto")
                }
            })
            .map(str::to_owned)
    };
    let mut args = plan.argv.clone();
    append_acp_binding_args(
        &mut args,
        input.binding.as_ref().map(|binding| &binding.metadata),
    );
    let agent = AcpAgentConfig::new(plan.executable.clone())
        .args(args.iter().map(|arg| arg.to_string_lossy().into_owned()))
        .envs(plan.environment.iter().map(|(key, value)| {
            (
                key.to_string_lossy().into_owned(),
                value.to_string_lossy().into_owned(),
            )
        }));
    let search_arc = plan.search.map(Arc::new);
    let hot_sync: Option<Arc<dyn Fn(Option<&str>, Option<&str>) + Send + Sync>> =
        search_arc.as_ref().map(|router| {
            let router = Arc::clone(router);
            Arc::new(move |model: Option<&str>, effort: Option<&str>| {
                router.sync_live(model, effort);
            }) as Arc<dyn Fn(Option<&str>, Option<&str>) + Send + Sync>
        });
    let transports: Option<Arc<dyn Send + Sync>> =
        (search_arc.is_some() || system_message_assets.is_some())
            .then(|| Arc::new((search_arc, system_message_assets)) as Arc<dyn Send + Sync>);
    Ok(ConversationLaunchPlan::Antigravity {
        agent,
        executable: plan.executable,
        args,
        environment: plan.environment,
        limitations: plan.limitations,
        resume_id,
        preferences: plan.preferences,
        initial_model,
        initial_effort,
        initial_mode,
        hot_sync,
        transports,
    })
}

fn append_acp_binding_args(args: &mut Vec<OsString>, metadata: Option<&serde_json::Value>) {
    let Some(metadata) = metadata else { return };
    for (key, flag) in [
        ("agent", "--agent"),
        ("appDataDir", "--app-data-dir"),
        ("cliLogFile", "--cli_log_file"),
        ("logFile", "--log-file"),
    ] {
        if let Some(value) = metadata[key]
            .as_str()
            .filter(|value| !value.trim().is_empty())
        {
            args.extend([flag.into(), value.into()]);
        }
    }
    if let Some(values) = metadata["addDirs"].as_array() {
        for value in values
            .iter()
            .filter_map(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
        {
            args.extend(["--add-dir".into(), value.into()]);
        }
    }
}

fn prepare_dsh(
    input: ConversationLaunchInput,
    resume_id: Option<String>,
) -> Result<ConversationLaunchPlan, AdapterError> {
    use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};

    let mut environment = input.environment;
    if resume_id.is_none()
        && let Some(mode) = input.initial_permission.as_deref()
        && matches!(mode, "read-only" | "workspace-write" | "danger-full-access")
    {
        matou_native_core::pty::set_var(
            &mut environment,
            "DSH_PERMISSION_MODE".into(),
            mode.into(),
        );
    }
    if let Some(root) = input.dsh_session_root.as_deref() {
        matou_native_core::pty::set_var(
            &mut environment,
            "DSH_TUI_SESSION_ROOT".into(),
            root.as_os_str().to_owned(),
        );
    }
    let control_env = extract_control_environment(&environment);
    let is_foreman_worker = environment
        .get(std::ffi::OsStr::new("MATOU_FOREMAN_DEPTH"))
        .is_some_and(|depth| !depth.is_empty());
    let system_message = input
        .foreman_roles_markdown
        .as_deref()
        .filter(|_| !is_foreman_worker && input.run_id.is_some())
        .map(|roles_markdown| {
            crate::provider_hook::compose_managed_instructions(
                include_str!("../../control-assets/providers/dsh-system-message.md"),
                true,
                Some(roles_markdown),
            )
        });

    let plan = dsh_launch::prepare(DshLaunchInput {
        cwd: &input.cwd,
        patch_path: None,
        resume_session_id: None,
        inherited_environment: environment,
        run_environment: control_env,
    })
    .map_err(|error| classify_provider_error("DSH", error))?;

    let prior = input
        .binding
        .as_ref()
        .filter(|b| {
            (b.resumable && resume_id.as_deref() == Some(b.provider_session_id.as_str()))
                || (!b.resumable
                    && resume_id.is_none()
                    && (b.metadata.get("providerSource").is_some()
                        || b.metadata.get("agentEndpointHash").is_some()))
        })
        .map(|b| &b.metadata);
    let store = ProviderConfigStore::new(&input.data_root, ProviderConfigLocale::En);
    let mut route = store
        .agent_launch("dsh", prior)
        .map_err(|error| classify_provider_error("DSH", error))?;
    if let Some(r) = &mut route
        && crate::dsh_launch::needs_adapter(r)
        && r.effort.is_none()
    {
        r.effort = store
            .default_effort_for("dsh", &r.target)
            .map_err(|error| classify_provider_error("DSH", error))?;
    }

    let mut env = plan.environment.clone();
    let mut provider = "deepseek-official".to_owned();
    // A new default must not overwrite an existing thread's recorded model.
    let mut model = match (&resume_id, &input.binding) {
        (Some(id), Some(binding)) if binding.resumable && binding.provider_session_id == *id => {
            binding.metadata["model"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
        }
        _ => None,
    }
    .unwrap_or(matou_native_core::dispatch_roles::model_options("dsh")[0].0)
    .to_owned();
    let mut route_patch = None;
    let mut route_metadata = serde_json::Value::Null;
    let mut transports: Option<Arc<dyn Send + Sync>> = None;

    if let Some(route) = route {
        let access = input.subscriptions.as_ref().map(|service| {
            crate::codex_launch::compaction::SubscriptionAccess {
                service: Arc::clone(service),
                blocked: Arc::clone(&input.blocked_gateway_families),
            }
        });
        let config_dump = crate::host::dump_dsh_sdk_config(&plan, &input.data_root)
            .map_err(|error| classify_provider_error("DSH", error))?;
        if route.compaction.is_some() {
            crate::host::verify_dsh_sdk_summary(&plan, &input.data_root, &config_dump, &route)
                .map_err(|error| classify_provider_error("DSH", error))?;
        }
        let search = store
            .agent_search("dsh", prior)
            .map_err(|error| classify_provider_error("DSH", error))?
            .map(|s| {
                let router = crate::agent_search::start_dsh(
                    &s,
                    &config_dump,
                    &plan.environment,
                    access.clone(),
                )?;
                Ok::<_, anyhow::Error>((s, router))
            })
            .transpose()
            .map_err(|error| classify_provider_error("DSH", error))?;
        let bridges = crate::dsh_bridges::Bridges::prepare(
            Some(&route),
            &plan.environment,
            access.as_ref(),
        )
        .map_err(|error| classify_provider_error("DSH", error))?;
        route_metadata = route.binding();
        let choices = if crate::dsh_launch::needs_adapter(&route) {
            Vec::new()
        } else {
            crate::owner::native_selection::dsh_choices(&input.data_root, &route)
                .map_err(|error| classify_provider_error("DSH", error))?
        };
        let mut secrets = Vec::new();
        let mut patch = bridges
            .apply(
                &route,
                &config_dump,
                &mut env,
                &mut route_metadata,
                &mut secrets,
                &choices,
            )
            .map_err(|error| classify_provider_error("DSH", error))?;
        if let Some((ref search_route, ref router)) = search {
            crate::agent_search::apply_dsh(
                search_route,
                router,
                &mut route_metadata,
                &mut patch,
                &mut env,
            );
        }
        provider = format!("matou-{}", &route.endpoint_hash()[..16]);
        model = route.target.model.clone();
        route_patch = Some(patch);
        if bridges.active() || search.is_some() {
            transports = Some(Arc::new((bridges, search)) as Arc<dyn Send + Sync>);
        }
    }

    let mut dsh_executable = plan.executable;
    let mut dsh_args: Vec<OsString> = vec!["--profile".into(), "sdk".into()];
    if cfg!(windows) {
        unwrap_windows_cmd_shim(&mut dsh_executable, &mut dsh_args, &env);
    }

    Ok(ConversationLaunchPlan::Dsh {
        launch: DshLaunch {
            executable: dsh_executable,
            args: dsh_args,
            env,
            inherit_env: false,
            provider,
            model,
            composer_v1: true,
            expected_created: None,
            route_patch,
            route_metadata,
            run_id: input.run_id,
            system_message,
            transports,
        },
        resume_id,
    })
}

fn is_windows_batch_shim(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

/// Unwraps Windows `.cmd` / `.bat` CLI shims (npm, pnpm, or direct `@"..." %*`
/// wrappers) into their underlying `.exe` (+ script path when wrapping Node) so
/// `CreateProcessW` spawns the real binary directly without `cmd.exe`'s 8,191
/// character batch command-line ceiling.
fn unwrap_windows_cmd_shim(
    executable: &mut PathBuf,
    args: &mut Vec<OsString>,
    env: &BTreeMap<OsString, OsString>,
) {
    if !is_windows_batch_shim(executable) {
        return;
    }
    let Ok(meta) = std::fs::metadata(&*executable) else {
        return;
    };
    if !meta.is_file() || meta.len() > 32 * 1024 {
        return;
    }
    let Ok(bytes) = std::fs::read(&*executable) else {
        return;
    };
    let Some(shim_dir) = executable.parent() else {
        return;
    };
    let content = String::from_utf8_lossy(&bytes);
    if let Some((resolved_exe, prefix_args)) =
        parse_windows_cmd_shim(&content, shim_dir, env)
    {
        *executable = resolved_exe;
        if !prefix_args.is_empty() {
            args.splice(0..0, prefix_args.into_iter().map(OsString::from));
        }
    }
}

fn parse_windows_cmd_shim(
    content: &str,
    shim_dir: &Path,
    env: &BTreeMap<OsString, OsString>,
) -> Option<(PathBuf, Vec<String>)> {
    let target_line = content
        .lines()
        .map(str::trim)
        .rev()
        .find(|line| {
            !line.is_empty()
                && !line
                    .get(..4)
                    .is_some_and(|p| p.eq_ignore_ascii_case("rem "))
                && !line.starts_with("::")
                && line.contains("%*")
        })?;

    let before_star = target_line.split("%*").next()?.trim();
    // Standard npm shims chain `endLocal & goto ... & "%_prog%" "%dp0%\..." %*`.
    let mut last_amp = None;
    let mut in_quotes = false;
    for (idx, ch) in before_star.char_indices() {
        if ch == '"' {
            in_quotes = !in_quotes;
        } else if ch == '&' && !in_quotes {
            last_amp = Some(idx);
        }
    }
    let invocation = match last_amp {
        Some(idx) => before_star[idx + 1..].trim(),
        None => before_star,
    };
    let invocation = invocation.trim_start_matches('@').trim();
    if invocation.is_empty() {
        return None;
    }

    let mut raw_tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in invocation.chars() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch.is_whitespace() && !quoted {
            if !current.is_empty() {
                raw_tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if quoted {
        return None;
    }
    if !current.is_empty() {
        raw_tokens.push(current);
    }
    if raw_tokens.is_empty() {
        return None;
    }

    let sep = std::path::MAIN_SEPARATOR;
    let dir_no_sep = shim_dir
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_owned();
    let dir_with_sep = format!("{dir_no_sep}{sep}");
    let expand_dp0 = |token: &str| -> String {
        let mut out = token.to_owned();
        for pat in ["%~dp0\\", "%~dp0/", "%dp0%\\", "%dp0%/"] {
            out = replace_case_insensitive(&out, pat, &dir_with_sep);
        }
        for pat in ["%~dp0", "%dp0%"] {
            out = replace_case_insensitive(&out, pat, &dir_with_sep);
        }
        out
    };

    let find_node_exe = || -> Option<PathBuf> {
        let local = shim_dir.join("node.exe");
        if local.is_file() {
            return Some(local);
        }
        let path_val = env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(std::ffi::OsStr::new("PATH")))
            .map(|(_, v)| v.clone())
            .or_else(|| std::env::var_os("PATH"))?;
        for entry in std::env::split_paths(&path_val) {
            let candidate = entry.join("node.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    };

    let first = &raw_tokens[0];
    let exe_path = if first.eq_ignore_ascii_case("%_prog%")
        || first.eq_ignore_ascii_case("node")
        || first.eq_ignore_ascii_case("node.exe")
    {
        find_node_exe()?
    } else {
        let expanded = expand_dp0(first);
        if expanded.contains('%') {
            return None;
        }
        PathBuf::from(expanded)
    };
    if !exe_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        || !exe_path.is_file()
    {
        return None;
    }

    let mut prefix = Vec::with_capacity(raw_tokens.len().saturating_sub(1));
    for tok in &raw_tokens[1..] {
        let expanded = expand_dp0(tok);
        if expanded.contains('%') {
            return None;
        }
        prefix.push(expanded);
    }
    if !prefix.is_empty() {
        let script = prefix.last()?;
        if script.starts_with('-') || !Path::new(script).is_file() {
            return None;
        }
        if prefix.len() == 1
            && let Some(native_codex) = resolve_windows_npm_codex_exe(Path::new(script))
        {
            return Some((native_codex, Vec::new()));
        }
    }
    Some((exe_path, prefix))
}

/// When `@openai/codex` is installed via npm/pnpm on Windows, its `.cmd` shim
/// launches `node.exe ".../@openai/codex/bin/codex.js"`, which in turn delegates
/// to the per-architecture native `codex.exe` vendor binary. Resolving directly
/// to that native `codex.exe` enables `ManagedCodex` private transport and
/// direct TUI command-menu probing without an extra Node wrapper process.
fn resolve_windows_npm_codex_exe(script: &Path) -> Option<PathBuf> {
    let normalized = script.to_string_lossy().replace('\\', "/");
    if !normalized
        .to_ascii_lowercase()
        .ends_with("@openai/codex/bin/codex.js")
    {
        return None;
    }
    let pkg_root = script.parent()?.parent()?;
    let read_manifest = |dir: &Path| -> Option<serde_json::Value> {
        let manifest = dir.join("package.json");
        let meta = std::fs::symlink_metadata(&manifest).ok()?;
        if !meta.is_file() || meta.len() > 256 * 1024 {
            return None;
        }
        serde_json::from_slice(&std::fs::read(&manifest).ok()?).ok()
    };
    let pkg = read_manifest(pkg_root)?;
    if pkg["name"] != "@openai/codex" {
        return None;
    }
    let version = pkg["version"].as_str()?;
    let (suffix, triple) = match std::env::consts::ARCH {
        "aarch64" => ("win32-arm64", "aarch64-pc-windows-msvc"),
        "x86_64" => ("win32-x64", "x86_64-pc-windows-msvc"),
        _ => return None,
    };
    let candidates = [
        pkg_root
            .join("node_modules")
            .join("@openai")
            .join(format!("codex-{suffix}")),
        pkg_root.parent()?.join(format!("codex-{suffix}")),
    ];
    for vendor_pkg in candidates {
        let Some(native_manifest) = read_manifest(&vendor_pkg) else {
            continue;
        };
        let valid_name = native_manifest["name"] == "@openai/codex"
            || native_manifest["name"] == format!("@openai/codex-{suffix}");
        let valid_version = native_manifest["version"] == version
            || native_manifest["version"] == format!("{version}-{suffix}");
        if !valid_name || !valid_version {
            continue;
        }
        let binary = vendor_pkg
            .join("vendor")
            .join(triple)
            .join("bin")
            .join("codex.exe");
        if binary.is_file() {
            return Some(binary);
        }
    }
    None
}

fn replace_case_insensitive(haystack: &str, needle: &str, replacement: &str) -> String {
    let lower_h = haystack.to_ascii_lowercase();
    let lower_n = needle.to_ascii_lowercase();
    let mut out = String::with_capacity(haystack.len());
    let mut start = 0;
    while let Some(pos) = lower_h[start..].find(&lower_n) {
        let abs = start + pos;
        out.push_str(&haystack[start..abs]);
        out.push_str(replacement);
        start = abs + needle.len();
    }
    out.push_str(&haystack[start..]);
    out
}

fn remove_resume_args(args: &mut Vec<String>) {
    let mut index = 0;
    while index < args.len() {
        if args[index] == "--resume" {
            args.drain(index..=usize::min(index + 1, args.len() - 1));
        } else {
            index += 1;
        }
    }
}

fn error(code: &str, message: impl Into<String>, retryable: bool) -> AdapterError {
    AdapterError {
        code: code.into(),
        message: message.into(),
        retryable,
    }
}

fn classify_provider_error(provider: &str, source: anyhow::Error) -> AdapterError {
    let detail = sanitize_error_detail(&source.to_string());
    let lower = detail.to_ascii_lowercase();
    let code = if lower.contains("working directory") || lower.contains("cwd") {
        "cwd_unavailable"
    } else if lower.contains("account")
        || lower.contains("subscription")
        || lower.contains("route")
        || lower.contains("provider configuration")
    {
        "account_route_unavailable"
    } else if lower.contains("session") || lower.contains("conversation id") {
        "session_id_mismatch"
    } else {
        "provider_unavailable"
    };
    self::error(
        code,
        format!("{provider} 启动准备失败：{detail}"),
        code != "session_id_mismatch",
    )
}

fn sanitize_error_detail(detail: &str) -> String {
    let mut result = detail.lines().next().unwrap_or("未知原因").to_owned();
    for marker in [
        "Authorization:",
        "authorization:",
        "apiKey=",
        "api_key=",
        "token=",
    ] {
        if let Some(index) = result.find(marker) {
            result.truncate(index + marker.len());
            result.push_str("[已隐藏]");
        }
    }
    if result.len() > 240 {
        result.truncate(240);
        result.push('…');
    }
    result
}

/// Construct an adapter while retaining all resources held by its plan.
pub fn adapter(
    plan: ConversationLaunchPlan,
    spec: StartSpec,
) -> Result<Box<dyn Adapter>, AdapterError> {
    if plan.provider() != spec.provider {
        return Err(error(
            "provider_mismatch",
            "启动计划与卡片 provider 不一致",
            false,
        ));
    }
    Ok(match plan {
        ConversationLaunchPlan::Claude {
            launch,
            subscriptions,
            reserved_id,
            ..
        } => Box::new(ClaudeAdapter::new_with_subscriptions(
            launch,
            spec,
            subscriptions,
        ).with_handoff(reserved_id)),
        ConversationLaunchPlan::Codex { launch, .. } => Box::new(CodexAdapter::new(launch, spec)),
        ConversationLaunchPlan::Antigravity {
            agent,
            environment,
            initial_model,
            initial_effort,
            initial_mode,
            hot_sync,
            transports,
            ..
        } => {
            let root = antigravity_launch::env_value(&environment, "HOME")
                .map(|home| crate::antigravity_catalog::catalog_root(Path::new(home), &environment))
                .filter(|root| root.is_absolute());
            Box::new(
                AntigravityAdapter::new(AcpAgent::new(agent), spec)
                    .with_catalog(root)
                    .with_hot_sync(hot_sync)
                    .with_transports(transports)
                    .with_initial_selection(initial_model, initial_effort)
                    .with_initial_mode(initial_mode),
            )
        }
        ConversationLaunchPlan::Dsh { launch, .. } => Box::new(DshAdapter::new(launch, spec)),
    })
}

#[test]
fn direct_flash_freezes_only_the_configured_route() {
    let root = tempfile::tempdir().unwrap();
    use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
    let store = Arc::new(ProviderConfigStore::new(root.path(), ProviderConfigLocale::En));
    let service = Arc::new(crate::subscription_service::SubscriptionService::new(
        root.path().into(), store, BTreeMap::new(),
    ).unwrap());
    for (endpoint, direct, managed) in [
        ("https://api.deepseek.com/anthropic", true, false),
        ("https://api.deepseek.com/anthropic", true, true),
        ("https://proxy.invalid/anthropic", false, true),
    ] {
        std::fs::write(root.path().join("provider-config.json"), serde_json::json!({
            "version":1,"activeProviderIds":{"claude-code":"local"},
            "providers":{"claude-code":[{"id":"local","endpoint":endpoint,"model":"deepseek-flash"}]}
        }).to_string()).unwrap();
        let mut input = ConversationLaunchInput::new(root.path(), root.path(), ProviderId::Claude);
        input.subscriptions = managed.then(|| service.clone());
        input.environment = [
            ("MATOU_CLAUDE_COMMAND".into(), std::env::current_exe().unwrap().into_os_string()),
            ("ANTHROPIC_AUTH_TOKEN".into(), "offline-only".into()),
        ].into();
        let ConversationLaunchPlan::Claude { launch, .. } = prepare(input).unwrap() else { panic!() };
        assert!(launch.env.contains_key(std::ffi::OsStr::new("ANTHROPIC_AUTH_TOKEN")));
        assert!(!launch.env.contains_key(std::ffi::OsStr::new("ANTHROPIC_API_KEY")));
        assert_eq!(launch.args[1], "deepseek-flash");
        assert_eq!(!launch.inherit_env, direct);
    }
}

#[cfg(test)]
mod round2_launch_tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn antigravity_conversation_inherits_configured_route_and_foreman_control_env() {
        use matou_native_core::provider_config::{
            AgentChoice, AgentTarget, ProviderConfigLocale, ProviderConfigStore,
        };
        let root = tempfile::tempdir().unwrap();
        let store = ProviderConfigStore::new(root.path(), ProviderConfigLocale::En);
        let saved = store
            .upsert(&serde_json::json!({
                "cli": "codex",
                "name": "Shared Gateway",
                "model": "legacy",
                "endpoint": "https://gateway.example.invalid/genai",
                "apiKey": "secret-agy-key",
                "agentCatalogs": {
                    "antigravity": {
                        "protocol": "gemini",
                        "models": [{"id": "gemini-4-neon", "contextWindow": 200000}]
                    }
                }
            }))
            .unwrap();
        let provider_id = saved["id"].as_str().unwrap().to_owned();
        store
            .save_agent_choice(
                "antigravity",
                false,
                Some(&AgentChoice {
                    target: AgentTarget {
                        source: "codex".into(),
                        provider_id: provider_id.clone(),
                        model: "gemini-4-neon".into(),
                    },
                    effort: None,
                    context_window: None,
                    compact_at: None,
                    compaction_effort: None,
                    compaction: None,
                }),
            )
            .unwrap();
        let mut input =
            ConversationLaunchInput::new(root.path(), root.path(), ProviderId::Antigravity);
        input.card_id = Some("card-agy".into());
        input.run_id = Some("run-agy-1".into());
        input.foreman_roles_markdown = Some("### Role: reviewer -> codex".into());
        input.environment = [
            (
                "MATOU_ANTIGRAVITY_COMMAND".into(),
                std::env::current_exe().unwrap().into_os_string(),
            ),
            ("MATOU_CONTROL_ENDPOINT".into(), "/tmp/matou.sock".into()),
            ("MATOU_CONTROL_TOKEN".into(), "tok-123".into()),
            ("MATOU_CONTROL_PROTOCOL".into(), "1".into()),
            ("MATOU_CONTROL_CALLER_SESSION".into(), "card-agy".into()),
            ("MATOU_CONTROL_CALLER_RUN".into(), "run-agy-1".into()),
            (
                "MATOU_FOREMAN_ROLES_FILE".into(),
                root.path().join("dispatch-roles.json").into_os_string(),
            ),
            (
                "MATOU_AGENT_STATUS_DIR".into(),
                root.path().join("agent-status/card-agy").into_os_string(),
            ),
        ]
        .into();

        let plan = prepare(input).expect("prepare antigravity conversation");
        let meta = plan.binding_metadata(root.path());
        assert_eq!(meta["model"], "gemini-4-neon");
        assert_eq!(meta["providerConfigId"], provider_id);
        let ConversationLaunchPlan::Antigravity {
            args,
            environment,
            initial_model,
            transports,
            ..
        } = plan
        else {
            panic!("expected Antigravity launch plan");
        };
        assert_eq!(args, vec![OsString::from("acp")]);
        assert_eq!(initial_model.as_deref(), Some("gemini-4-neon"));
        assert_eq!(
            environment.get(OsStr::new("AGY_LLM_GATEWAY_URL")).and_then(|v| v.to_str()),
            Some("https://gateway.example.invalid/genai")
        );
        assert_eq!(
            environment.get(OsStr::new("AGY_LLM_GATEWAY_MODELS")).and_then(|v| v.to_str()),
            Some("gemini-4-neon")
        );
        assert_eq!(
            environment.get(OsStr::new("AGY_LLM_GATEWAY_WIRE_PROTOCOL")).and_then(|v| v.to_str()),
            Some("genai")
        );
        assert_eq!(
            environment.get(OsStr::new("MATOU_CONTROL_CALLER_RUN")).and_then(|v| v.to_str()),
            Some("run-agy-1")
        );
        assert!(environment.contains_key(OsStr::new("MATOU_AGENT_STATUS_DIR")));
        let sys_msg_path = PathBuf::from(
            environment
                .get(OsStr::new("MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE"))
                .expect("system message file injected"),
        );
        let sys_msg_json = std::fs::read_to_string(&sys_msg_path).unwrap();
        assert!(sys_msg_json.contains("mt-foreman"));
        assert!(sys_msg_json.contains("Role: reviewer -> codex"));
        assert!(transports.is_some());
    }

    #[test]
    fn claude_and_codex_conversation_launches_inject_foreman_instructions() {
        let root = tempfile::tempdir().unwrap();
        let identity_file = root.path().join("codex-control-id.json");
        std::fs::write(&identity_file, "{}").unwrap();

        let mut claude_in =
            ConversationLaunchInput::new(root.path(), root.path(), ProviderId::Claude);
        claude_in.foreman_roles_markdown = Some("### Role: architect -> claude-code".into());
        claude_in.environment = [
            (
                "MATOU_CLAUDE_COMMAND".into(),
                std::env::current_exe().unwrap().into_os_string(),
            ),
            ("ANTHROPIC_API_KEY".into(), "sk-test".into()),
        ]
        .into();
        let ConversationLaunchPlan::Claude { launch: claude_launch, .. } =
            prepare(claude_in).expect("claude launch")
        else {
            panic!()
        };
        assert!(claude_launch
            .args
            .windows(2)
            .any(|pair| pair[0] == "--append-system-prompt"
                && pair[1].to_string_lossy().contains("Role: architect -> claude-code")));

        let mut codex_in =
            ConversationLaunchInput::new(root.path(), root.path(), ProviderId::Codex);
        codex_in.foreman_roles_markdown = Some("### Role: auditor -> codex".into());
        codex_in.control_identity_file = Some(identity_file);
        codex_in.environment = [
            (
                "MATOU_CODEX_COMMAND".into(),
                std::env::current_exe().unwrap().into_os_string(),
            ),
            (
                "MATOU_AGENT_STATUS_DIR".into(),
                root.path().join("agent-status/card-codex").into_os_string(),
            ),
        ]
        .into();
        let ConversationLaunchPlan::Codex { launch: codex_launch, .. } =
            prepare(codex_in).expect("codex launch")
        else {
            panic!()
        };
        let joined: Vec<String> = codex_launch
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(joined.iter().any(|a| a.contains("MATOU_CONTROL_IDENTITY_FILE")));
        assert!(joined.iter().any(|a| a.contains("MATOU_FOREMAN_ROLES_FILE")));
        assert!(joined.iter().any(|a| a.contains("MATOU_AGENT_STATUS_DIR")));
        assert!(joined.iter().any(|a| a.starts_with("developer_instructions=") && a.contains("Role: auditor -> codex")));
    }

    #[test]
    fn codex_yolo_retains_managed_provider_binding_and_dsh_exposes_multi_model_choices() {
        use matou_native_core::provider_config::{
            AgentChoice, AgentTarget, ProviderConfigLocale, ProviderConfigStore,
        };

        let root = tempfile::tempdir().unwrap();
        let store = ProviderConfigStore::new(root.path(), ProviderConfigLocale::En);
        let saved = store
            .upsert(&serde_json::json!({
                "cli": "codex",
                "name": "Unified Responses",
                "model": "gpt-5.4",
                "endpoint": "https://api.example.invalid/v1",
                "apiKey": "sk-managed-codex",
                "agentCatalogs": {
                    "codex": {
                        "protocol": "openai-responses",
                        "models": [
                            {"id": "gpt-5.4", "contextWindow": 272000}
                        ]
                    },
                    "dsh": {
                        "protocol": "openai-completions",
                        "models": [
                            {"id": "deepseek-chat", "contextWindow": 128000},
                            {"id": "deepseek-reasoner", "contextWindow": 128000}
                        ]
                    }
                }
            }))
            .unwrap();
        let provider_id = saved["id"].as_str().unwrap().to_owned();
        store
            .save_agent_choice(
                "codex",
                false,
                Some(&AgentChoice {
                    target: AgentTarget {
                        source: "codex".into(),
                        provider_id: provider_id.clone(),
                        model: "gpt-5.4".into(),
                    },
                    effort: Some("high".into()),
                    context_window: None,
                    compact_at: None,
                    compaction_effort: None,
                    compaction: None,
                }),
            )
            .unwrap();
        let revision = store.snapshot().unwrap()["revision"].as_u64().unwrap();
        store
            .edit_agent_allocation(
                "dsh",
                false,
                revision,
                Some(&serde_json::json!({
                    "defaultIndex": 0,
                    "rows": [
                        {
                            "target": {
                                "source": "codex",
                                "providerId": provider_id,
                                "model": "deepseek-chat"
                            }
                        },
                        {
                            "target": {
                                "source": "codex",
                                "providerId": provider_id,
                                "model": "deepseek-reasoner"
                            }
                        }
                    ]
                })),
            )
            .unwrap();

        let identity_file = root.path().join("codex-yolo-id.json");
        std::fs::write(&identity_file, "{}").unwrap();
        let mut codex_in =
            ConversationLaunchInput::new(root.path(), root.path(), ProviderId::Codex);
        codex_in.initial_permission = Some("bypassPermissions".into());
        codex_in.control_identity_file = Some(identity_file);
        codex_in.foreman_roles_markdown = Some("### Role: tester -> codex".into());
        codex_in.environment = [(
            "MATOU_CODEX_COMMAND".into(),
            std::env::current_exe().unwrap().into_os_string(),
        )]
        .into();

        let codex_plan = prepare(codex_in).expect("codex --yolo launch plan");
        let codex_meta = codex_plan.binding_metadata(root.path());
        assert_eq!(codex_meta["providerSource"], "codex");
        assert_eq!(codex_meta["providerConfigId"], provider_id);
        assert_eq!(codex_meta["model"], "gpt-5.4");
        assert!(
            codex_meta["agentEndpointHash"]
                .as_str()
                .is_some_and(|h| !h.is_empty()),
            "R2 P1-08: Codex binding_metadata must persist agentEndpointHash"
        );
        assert!(
            codex_plan
                .args()
                .contains(&OsString::from(crate::shell_input::CODEX_BYPASS)),
            "R2 P1-02: codex --yolo must retain bypass flag alongside managed route"
        );

        let dsh_route = store.agent_launch("dsh", None).unwrap().unwrap();
        let dsh_choices =
            crate::owner::native_selection::dsh_choices(root.path(), &dsh_route).unwrap();
        assert_eq!(
            dsh_choices.len(),
            2,
            "R2 P1-07: DSH choices must expose all compatible models on the active provider"
        );
        assert!(crate::owner::codex_model::compatible_version("0.169.1"));
        assert!(crate::owner::codex_model::compatible_version("0.179.0"));
        assert!(!crate::owner::codex_model::compatible_version("0.169.0"));
    }

    #[test]
    fn claude_continuation_with_non_resumable_binding_preserves_original_shared_provider() {
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        use matou_native_core::sessions::ProviderBinding;

        let root = tempfile::tempdir().unwrap();
        let store = ProviderConfigStore::new(root.path(), ProviderConfigLocale::En);
        let provider_a = store
            .upsert(&serde_json::json!({
                "cli": "claude-code",
                "name": "Claude Provider A",
                "model": "claude-sonnet-4-6",
                "endpoint": "https://claude-a.example.invalid",
                "apiKey": "sk-claude-a-secret",
                "activate": true
            }))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let provider_b = store
            .upsert(&serde_json::json!({
                "cli": "claude-code",
                "name": "Claude Provider B",
                "model": "claude-sonnet-4-6",
                "endpoint": "https://claude-b.example.invalid",
                "apiKey": "sk-claude-b-secret",
                "activate": true
            }))
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert_ne!(provider_a, provider_b);

        let mut rebuild_in =
            ConversationLaunchInput::new(root.path(), root.path(), ProviderId::Claude);
        rebuild_in.environment = [(
            "MATOU_CLAUDE_COMMAND".into(),
            std::env::current_exe().unwrap().into_os_string(),
        )]
        .into();
        rebuild_in.binding = Some(ProviderBinding {
            id: "pending:card-1".into(),
            provider_session_id: "pending-card-1".into(),
            metadata: serde_json::json!({
                "provider": "claude-code",
                "providerConfigId": provider_a,
                "model": "claude-sonnet-4-6",
                "modelSelection": "exact",
                "effort": "low",
                "permissionMode": "default"
            }),
            resumable: false,
            restore_state: "none".into(),
        });

        let plan = prepare(rebuild_in).expect("claude continuation plan");
        let meta = plan.binding_metadata(root.path());
        assert_eq!(
            meta["providerConfigId"], provider_a,
            "Claude continuation must preserve the original card's providerConfigId"
        );
        assert_eq!(meta["effort"], "low");
    }

    #[test]
    fn claude_restore_permission_reapplies_all_verified_modes() {
        use super::super::restore::{Baseline, RestoreFacts};
        use crate::protocol::{ClaudeMode, PermissionFact};

        let cases: &[(ClaudeMode, &[&str], &str)] = &[
            (ClaudeMode::Default, &[], "default"),
            (
                ClaudeMode::BypassPermissions,
                &["--dangerously-skip-permissions"],
                "bypassPermissions",
            ),
            (
                ClaudeMode::AcceptEdits,
                &["--permission-mode", "acceptEdits"],
                "acceptEdits",
            ),
            (ClaudeMode::Plan, &["--permission-mode", "plan"], "plan"),
            (
                ClaudeMode::DontAsk,
                &["--permission-mode", "dontAsk"],
                "dontAsk",
            ),
            (ClaudeMode::Auto, &["--permission-mode", "auto"], "auto"),
        ];

        for &(mode, expected_args, expected_setting) in cases {
            let mut plan = ConversationLaunchPlan::Claude {
                launch: ClaudeLaunch {
                    executable: "claude".into(),
                    args: Vec::new(),
                    env: BTreeMap::new(),
                    inherit_env: true,
                },
                settings: serde_json::json!({ "permissionMode": "default" }),
                subscriptions: None,
                resume_id: Some("session-1".into()),
                reserved_id: None,
            };
            let mut facts = RestoreFacts::launch(ProviderId::Claude, "session-1".into(), None, None);
            facts.permission = Some(PermissionFact::Claude(mode));
            let baseline = Baseline {
                version: 1,
                cwd: PathBuf::from("/tmp"),
                fingerprint: "fp".into(),
                transcript: Some(true),
                facts,
            };
            claude_restore_permission(&mut plan, &baseline).unwrap();
            let ConversationLaunchPlan::Claude {
                launch, settings, ..
            } = plan
            else {
                unreachable!();
            };
            let actual_args: Vec<String> = launch
                .args
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert_eq!(actual_args, expected_args, "mode={mode:?}");
            assert_eq!(settings["permissionMode"], expected_setting, "mode={mode:?}");
        }
    }

    #[test]
    fn unwrap_windows_cmd_shim_resolves_direct_exe_and_npm_node_wrappers() {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let node_dir = dir.path().join("nodejs");
        let pkg_dir = bin_dir.join("node_modules").join("@openai").join("codex").join("bin");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::create_dir_all(&node_dir).unwrap();

        let claude_exe = dir.path().join("claude.exe");
        std::fs::write(&claude_exe, b"MZ").unwrap();
        let node_exe = node_dir.join("node.exe");
        std::fs::write(&node_exe, b"MZ").unwrap();
        let codex_js = pkg_dir.join("codex.js");
        std::fs::write(&codex_js, b"console.log('ok')").unwrap();

        // 1. Direct .exe wrapper shim
        let claude_cmd = bin_dir.join("claude.cmd");
        std::fs::write(&claude_cmd, format!("@\"{}\" %*\r\n", claude_exe.display())).unwrap();
        let mut exe = claude_cmd;
        let mut args = vec![OsString::from("--print")];
        unwrap_windows_cmd_shim(&mut exe, &mut args, &BTreeMap::new());
        assert_eq!(exe, claude_exe);
        assert_eq!(args, vec![OsString::from("--print")]);

        // 2. Standard npm %_prog% + %dp0% wrapper shim
        let codex_cmd = bin_dir.join("codex.cmd");
        let npm_shim = "\
@ECHO off\r\n\
SET dp0=%~dp0\r\n\
endLocal & goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \"%dp0%\\node_modules/@openai/codex/bin/codex.js\" %*\r\n";
        std::fs::write(&codex_cmd, npm_shim).unwrap();
        let mut env = BTreeMap::new();
        env.insert(OsString::from("PATH"), node_dir.as_os_str().to_owned());
        let mut exe2 = codex_cmd.clone();
        let mut args2 = vec![OsString::from("app-server")];
        unwrap_windows_cmd_shim(&mut exe2, &mut args2, &env);
        assert_eq!(exe2, node_exe);
        assert_eq!(args2.len(), 2);
        assert_eq!(Path::new(&args2[0]), codex_js);
        assert_eq!(args2[1], OsString::from("app-server"));

        // 3. When sibling @openai/codex-win32-{arch} vendor codex.exe exists, resolve directly to codex.exe
        let (suffix, triple) = match std::env::consts::ARCH {
            "aarch64" => ("win32-arm64", "aarch64-pc-windows-msvc"),
            _ => ("win32-x64", "x86_64-pc-windows-msvc"),
        };
        let codex_pkg_root = pkg_dir.parent().unwrap();
        std::fs::write(
            codex_pkg_root.join("package.json"),
            r#"{"name":"@openai/codex","version":"0.169.1"}"#,
        )
        .unwrap();
        let vendor_pkg = codex_pkg_root
            .parent()
            .unwrap()
            .join(format!("codex-{suffix}"));
        let vendor_bin_dir = vendor_pkg.join("vendor").join(triple).join("bin");
        std::fs::create_dir_all(&vendor_bin_dir).unwrap();
        std::fs::write(
            vendor_pkg.join("package.json"),
            format!(r#"{{"name":"@openai/codex-{suffix}","version":"0.169.1"}}"#),
        )
        .unwrap();
        let native_codex_exe = vendor_bin_dir.join("codex.exe");
        std::fs::write(&native_codex_exe, b"MZ").unwrap();

        let mut exe3 = codex_cmd;
        let mut args3 = vec![OsString::from("app-server")];
        unwrap_windows_cmd_shim(&mut exe3, &mut args3, &env);
        assert_eq!(exe3, native_codex_exe);
        assert_eq!(args3, vec![OsString::from("app-server")]);
    }
}
