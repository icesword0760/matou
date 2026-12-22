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
}

/// Opaque holder for the managed Claude account-router lease.
pub struct ClaudeSubscriptionLease {
    pub(crate) gateway: Arc<Gateway>,
    pub(crate) provider_id: String,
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
                metadata.insert("provider".into(), launch.provider.clone().into());
                metadata.insert("model".into(), launch.model.clone().into());
            }
            Self::Antigravity { args, .. } => {
                if let Some(model) = flag_value(args, "--model") {
                    metadata.insert("model".into(), model.into());
                }
                metadata.insert("permissionMode".into(), "default".into());
            }
            Self::Claude { settings, .. } => {
                if let Some(values) = settings.as_object() {
                    metadata.extend(values.clone());
                }
            }
            Self::Codex { .. } => {}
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

/// Only the verified original conversation may request plan. The managed
/// launcher normally consumes permissionMode itself; the owner strips that
/// legacy field before preparation so stale grants cannot become arguments.
pub(crate) fn claude_restore_permission(
    plan: &mut ConversationLaunchPlan,
    old: &super::restore::Baseline,
) -> Result<(), AdapterError> {
    use crate::protocol::{ClaudeMode, PermissionFact};
    let ConversationLaunchPlan::Claude { launch, resume_id: Some(id), .. } = plan else {
        return Err(error("session_id_mismatch", "无法核实原会话", false));
    };
    if old.facts.id != *id || launch.args.iter().any(|arg| {
        arg == "--dangerously-skip-permissions" || arg == "--permission-mode"
            || arg.to_string_lossy().starts_with("--permission-mode=")
    }) {
        return Err(error("session_id_mismatch", "原会话身份或权限不符", false));
    }
    if old.facts.permission == Some(PermissionFact::Claude(ClaudeMode::Plan)) {
        launch.args.extend(["--permission-mode".into(), "plan".into()]);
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
    let binding_metadata = input
        .binding
        .as_ref()
        .map(|binding| binding.metadata.clone())
        .unwrap_or(serde_json::Value::Null);
    let preferences = host::load_role_preferences(&input.data_root);
    let catalog = host::native_role_catalog();
    let target = if let Some(id) = resume_id.as_deref() {
        Some(matou_native_core::provider_launch::ClaudeTarget::Restart {
            resume_id: Some(id),
            remembered: false,
            preferences: &preferences,
            native_catalog: &|| catalog.clone(),
        })
    } else {
        Some(matou_native_core::provider_launch::ClaudeTarget::New {
            assignments: Some(&preferences.assignments),
            budget_preferences: Some((&preferences, &|| catalog.clone())),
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
    // A subscription launch on its own contains no usable upstream endpoint.
    let subscriptions = if let Some(routes) = prepared.subscriptions.filter(|s| !s.targets.is_empty()) {
        let plan = &mut prepared.launch;
        let projection = Arc::new(plan.gateway.take().ok_or_else(||
            error("provider_unavailable", "订阅会话缺少服务配置", false))?);
        let locale = matou_native_core::sessions::current_interface_locale(
            matou_native_core::sessions::read_locale_preference(&input.data_root),
        );
        let listener = Gateway::start_with_context(
            projection.clone(),
            plan.gateway_refresh.take().map(|refresh| (refresh, input.data_root.clone())),
            None, Some(routes), input.blocked_gateway_families, locale,
            ProxyEnvironment::capture(&plan.launch.inherited_env, &plan.launch.env),
        ).map_err(|source| classify_provider_error("Claude", source))?;
        projection.project_environment(&mut plan.launch, listener.base_url());
        // Only process-local environment carries the private endpoint.
        if let Some(mut settings) = plan.subscription_settings.take() {
            if let Some(obj) = settings.as_object_mut() { obj.remove("env"); }
            plan.launch.argv.extend(["--settings".into(), settings.to_string()]);
        }
        Some(ClaudeSubscriptionLease {
            gateway: Arc::new(listener), provider_id: plan.provider_config_id.clone(),
        })
    } else {
        None
    };
    let mut args = prepared.launch.launch.argv;
    remove_resume_args(&mut args);
    let direct = !inherited_endpoint && subscriptions.is_none()
        && prepared.launch.gateway.is_none() && prepared.launch.subscription_settings.is_none()
        && prepared.launch.model == crate::host::provider_model_discovery::FLASH;
    let mut launch = ClaudeLaunch {
        executable: prepared.launch.launch.executable,
        args: args.into_iter().map(OsString::from).collect(),
        env: prepared.launch.launch.env,
        inherit_env: true,
    };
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
    let launch = codex_resume::prepare(
        &input.data_root,
        &input.cwd,
        input.binding.as_ref(),
        !resumable,
        input.environment,
        80,
        24,
        access.as_ref(),
    )
    .map_err(|error| classify_provider_error("Codex", error))?
    .0;
    let transports: Option<Arc<dyn Send + Sync>> =
        (launch.router.is_some() || launch.search.is_some())
            .then(|| Arc::new((launch.router, launch.search)) as Arc<dyn Send + Sync>);
    Ok(ConversationLaunchPlan::Codex {
        launch: CodexLaunch {
            executable: launch.launch.executable,
            args: launch.launch.argv.into_iter().map(OsString::from).collect(),
            env: launch.launch.env,
            inherit_env: true,
            transports,
        },
        resume_id,
        reservation: None,
    })
}

fn prepare_antigravity(
    input: ConversationLaunchInput,
    resume_id: Option<String>,
) -> Result<ConversationLaunchPlan, AdapterError> {
    let mut environment = input.environment;
    if let Some(home) = input.antigravity_home.as_deref() {
        antigravity_launch::prepare_environment(home, &mut environment)
            .map_err(|error| classify_provider_error("Antigravity", error))?;
    }
    let permission = input
        .binding
        .as_ref()
        .and_then(|binding| binding.metadata["permissionMode"].as_str())
        .map(PermissionMode::from_saved)
        .unwrap_or_default();
    let model = input
        .binding
        .as_ref()
        .and_then(|binding| binding.metadata["model"].as_str());
    let plan = antigravity_launch::prepare_acp(LaunchInput {
        cwd: &input.cwd,
        settings_path: None,
        model,
        permission,
        mode: LaunchMode::Fresh,
        inherited_environment: environment,
        run_environment: BTreeMap::new(),
    })
    .map_err(|error| classify_provider_error("Antigravity", error))?;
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
    Ok(ConversationLaunchPlan::Antigravity {
        agent,
        executable: plan.executable,
        args,
        environment: plan.environment,
        limitations: plan.limitations,
        resume_id,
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
    // A new default must not overwrite an existing thread's recorded model.
    let model = match (&resume_id, &input.binding) {
        (Some(id), Some(binding)) if binding.resumable && binding.provider_session_id == *id => {
            binding.metadata["model"].as_str().filter(|v| !v.trim().is_empty())
        }
        _ => None,
    }.unwrap_or(matou_native_core::dispatch_roles::model_options("dsh")[0].0).to_owned();
    let mut environment = input.environment;
    if let Some(root) = input.dsh_session_root.as_deref() {
        matou_native_core::pty::set_var(
            &mut environment,
            "DSH_TUI_SESSION_ROOT".into(),
            root.as_os_str().to_owned(),
        );
    }
    let plan = dsh_launch::prepare(DshLaunchInput {
        cwd: &input.cwd,
        patch_path: None,
        resume_session_id: None,
        inherited_environment: environment,
        run_environment: BTreeMap::new(),
    })
    .map_err(|error| classify_provider_error("DSH", error))?;
    Ok(ConversationLaunchPlan::Dsh {
        launch: DshLaunch {
            executable: plan.executable,
            args: vec!["--profile".into(), "sdk".into()],
            env: plan.environment,
            inherit_env: false,
            provider: "deepseek-official".into(),
            model,
            composer_v1: true,
            expected_created: None,
        },
        resume_id,
    })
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
        ConversationLaunchPlan::Antigravity { agent, environment, .. } => {
            let root = antigravity_launch::env_value(&environment, "HOME")
                .map(|home| crate::antigravity_catalog::catalog_root(Path::new(home), &environment))
                .filter(|root| root.is_absolute());
            Box::new(AntigravityAdapter::new(AcpAgent::new(agent), spec).with_catalog(root))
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
