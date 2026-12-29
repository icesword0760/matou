mod account_details;
mod callback;
mod login;
mod settings;

use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, ensure};
use matou_native_core::{
    claude_role_budget::{CLAUDE_ROLES, disables_1m_context},
    provider_config::{
        AgentRoute, ProviderConfigStore, StoredSubscription, SubscriptionAccountIdentity, iso_time,
    },
    provider_launch::{
        ClaudeLaunch, PreparedSubscriptionLaunch, PreparedSubscriptionTarget, role_model_env_key,
    },
    sessions::{
        ClaudeRoleLaunchPreferences, InterfaceLocale, current_interface_locale,
        read_locale_preference,
    },
};
use serde_json::{Value, json};
use tokio::sync::{OnceCell, watch};

use crate::{
    model_router::{
        self, ManagementClient, ModelRouterManager, READY_TIMEOUT, RouterConnection, RouterLease,
    },
    subscription_launch::{
        self, CatalogModel, LaunchInput, ModelRole, RoleModels, SubscriptionProvider,
    },
};

const POLL: Duration = Duration::from_millis(50);

#[derive(Clone, Debug)]
pub(crate) enum LaunchIssue {
    ServiceNotStarted,
    AccountUnavailable,
    CredentialInvalid,
    ModelsMissing,
    UnsupportedPlatform,
    CredentialUnavailable(CredentialIssue),
}

#[derive(Clone, Debug)]
pub(crate) struct CredentialIssue {
    account: String,
    reason: CredentialReason,
    retry_after: Option<String>,
}

#[derive(Clone, Copy, Debug)]
enum CredentialReason {
    QuotaExhausted,
    SignInRequired,
    Disabled,
    Unavailable,
}

impl CredentialReason {
    fn status(self) -> &'static str {
        match self {
            Self::QuotaExhausted => "quota",
            Self::SignInRequired => "sign-in",
            Self::Disabled => "disabled",
            Self::Unavailable => "unavailable",
        }
    }
}

fn epoch_millis(timestamp: &str) -> Option<i64> {
    quota_timestamp(&Value::String(timestamp.to_owned()))?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_millis()
        .try_into()
        .ok()
}

impl std::fmt::Display for LaunchIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ServiceNotStarted => "Subscription launch service is unavailable",
            Self::AccountUnavailable => "Subscription provider is unavailable",
            Self::CredentialInvalid => "Subscription credential is missing or no longer valid",
            Self::ModelsMissing => "Subscription model is missing from the saved catalog",
            Self::UnsupportedPlatform => "Subscriptions require macOS 15 or later",
            Self::CredentialUnavailable(_) => "Subscription credential is unavailable",
        })
    }
}

impl std::error::Error for LaunchIssue {}

impl LaunchIssue {
    pub(crate) fn quota_blocked(&self) -> bool {
        matches!(
            self,
            Self::CredentialUnavailable(CredentialIssue {
                reason: CredentialReason::QuotaExhausted,
                ..
            })
        )
    }

    pub(crate) fn cacheable_for_request(&self) -> bool {
        !matches!(
            self,
            Self::AccountUnavailable
                | Self::CredentialUnavailable(CredentialIssue {
                    reason: CredentialReason::Unavailable | CredentialReason::QuotaExhausted,
                    ..
                })
        )
    }

    /// HTTP status code for the local Claude request gateway.
    /// Deterministic auth / account blocks must NOT return 502, otherwise the
    /// Anthropic SDK in Claude Code CLI blindly retries 10 times (~3 min)
    /// while hiding the real sign-in / account guidance behind a generic retry banner.
    pub(crate) fn gateway_status_code(&self) -> u16 {
        match self {
            Self::CredentialInvalid
            | Self::CredentialUnavailable(CredentialIssue {
                reason: CredentialReason::SignInRequired,
                ..
            }) => 401,
            Self::AccountUnavailable
            | Self::ModelsMissing
            | Self::UnsupportedPlatform
            | Self::CredentialUnavailable(CredentialIssue {
                reason: CredentialReason::Disabled | CredentialReason::QuotaExhausted,
                ..
            }) => 403,
            Self::ServiceNotStarted
            | Self::CredentialUnavailable(CredentialIssue {
                reason: CredentialReason::Unavailable,
                ..
            }) => 502,
        }
    }

    pub(crate) fn localized(&self, locale: InterfaceLocale) -> LaunchMessage {
        LaunchMessage(self.message(locale), None)
    }

    pub(crate) fn message(&self, locale: InterfaceLocale) -> String {
        match self {
            Self::ServiceNotStarted => locale.text(
                "订阅服务未启动，请重新打开设置或重启码头",
                "The subscription service hasn't started. Reopen Settings or restart Matou.",
            )
            .into(),
            Self::AccountUnavailable => locale.text(
                "还没有可用的订阅账号，请先在设置里添加并启用",
                "No subscription account is available. Add and enable one in Settings.",
            )
            .into(),
            Self::CredentialInvalid => locale.text(
                "该订阅账号需要重新登录",
                "Sign in to this subscription account again in Settings.",
            )
            .into(),
            Self::ModelsMissing => locale.text(
                "订阅账号的模型信息缺失，请刷新账号或重新登录",
                "Model information is missing for this subscription account. Refresh the account or sign in again.",
            )
            .into(),
            Self::UnsupportedPlatform => locale.text(
                "订阅账号需要 macOS 15 或更新版本",
                "Subscription accounts require macOS 15 or later.",
            )
            .into(),
            Self::CredentialUnavailable(issue) => issue.message(locale),
        }
    }
}

impl CredentialIssue {
    fn message(&self, locale: InterfaceLocale) -> String {
        let account = if self.account.is_empty() {
            locale.text("订阅账号", "Subscription account")
        } else {
            &self.account
        };
        match self.reason {
            CredentialReason::QuotaExhausted => match locale {
                InterfaceLocale::Chinese => format!(
                    "账号「{}」额度已用尽，预计于 {} 恢复。请在档位表更换账号。",
                    account,
                    self.retry_after.as_deref().unwrap_or("未知时间")
                ),
                InterfaceLocale::English => format!(
                    "Account \"{}\" has used all available quota. Expected recovery: {}. Choose another account in the role table.",
                    account,
                    self.retry_after.as_deref().unwrap_or("unknown")
                ),
            },
            CredentialReason::SignInRequired => match locale {
                InterfaceLocale::Chinese => {
                    format!("账号「{}」需要重新登录，请在设置中登录后重试。", account)
                }
                InterfaceLocale::English => format!(
                    "Account \"{}\" needs sign-in. Sign in again in Settings and retry.",
                    account
                ),
            },
            CredentialReason::Disabled => match locale {
                InterfaceLocale::Chinese => {
                    format!("账号「{}」已禁用，请在档位表更换账号。", account)
                }
                InterfaceLocale::English => format!(
                    "Account \"{}\" is disabled. Choose another account in the role table.",
                    account
                ),
            },
            CredentialReason::Unavailable => match locale {
                InterfaceLocale::Chinese => {
                    format!("账号「{}」暂时不可用，请在档位表更换账号。", account)
                }
                InterfaceLocale::English => format!(
                    "Account \"{}\" is temporarily unavailable. Choose another account in the role table.",
                    account
                ),
            },
        }
    }
}

/// Safe to display in the terminal card or the environment transition footer.
#[derive(Debug)]
pub(crate) struct LaunchMessage(pub(crate) String, pub(crate) Option<Value>);

impl std::fmt::Display for LaunchMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchMessage {}

pub(crate) fn launch_issue_message(locale: InterfaceLocale, error: &anyhow::Error) -> String {
    if let Some(issue) = error.downcast_ref::<LaunchIssue>() {
        return issue.message(locale);
    }
    // Router, filesystem and upstream errors can carry private data. Display
    // a fixed reason for known failures and omit the underlying error chain.
    let reason = match error.to_string().as_str() {
        "Model router binary is unavailable" | "Model router development binary is unavailable" => {
            return LaunchIssue::ServiceNotStarted.message(locale);
        }
        message if message.starts_with("Model router version does not match ") => locale.text(
            "本地服务版本不匹配，请更新码头",
            "The local service version doesn't match. Update Matou.",
        ),
        "Model router did not become ready" | "Model router stopped after repeated crashes" => locale.text(
            "本地服务没有响应，请重新打开设置或重启码头",
            "The local service didn't respond. Reopen Settings or restart Matou.",
        ),
        "Subscription credential is not active" => locale.text(
            "订阅账号暂时不可用，请在档位表更换账号",
            "The subscription account is temporarily unavailable. Choose another account in the role table.",
        ),
        "Invalid subscription credential reference" => {
            return LaunchIssue::CredentialInvalid.message(locale);
        }
        _ => locale.text(
            "本地服务无法完成请求，请在设置中刷新账号后重试",
            "The local service couldn't complete the request. Refresh the account in Settings and retry.",
        ),
    };
    let prefix = locale.text(
        "连接订阅服务失败：",
        "Couldn't connect to the subscription service: ",
    );
    format!("{prefix}{reason}")
}

pub(crate) struct SubscriptionService {
    root: PathBuf,
    pub store: Arc<ProviderConfigStore>,
    manager: ModelRouterManager,
    // Alias and credential edits affect a shared engine, so prepare against one
    // stored account at a time. The PTY owner never takes this lock.
    serial: Mutex<()>,
    bindings: Mutex<HashMap<String, Vec<Weak<TargetBinding>>>>,
    target_caches: Mutex<Vec<Weak<SubscriptionTargetCache>>>,
    login_attempts: Mutex<HashMap<String, login::LoginAttempt>>,
    login_options: login::LoginOptions,
    settings_rounds: Mutex<HashMap<u64, Arc<settings::SettingsRound>>>,
    account_details: Mutex<HashMap<String, settings::CachedDetails>>,
}

pub(crate) struct TargetBinding {
    target: PreparedSubscriptionTarget,
    pub provider_name: String,
    identity: SubscriptionAccountIdentity,
    auth_index: String,
    validated_generation: Mutex<u64>,
    revoked: watch::Sender<bool>,
    lease: Mutex<Option<RouterLease>>,
}

impl TargetBinding {
    pub(crate) fn footer_key(&self) -> String {
        format!(
            "{}:{}:{}",
            self.target.provider, self.target.provider_id, self.auth_index
        )
    }

    pub(crate) fn model_prefix(&self) -> &'static str {
        if self.is_antigravity() { "matou-antigravity" } else { "matou-chatgpt" }
    }

    pub(crate) fn is_antigravity(&self) -> bool {
        self.target.provider == "antigravity"
    }

    pub fn is_revoked(&self) -> bool {
        *self.revoked.borrow()
    }

    pub async fn cancelled(&self) {
        let mut signal = self.revoked.subscribe();
        let _ = signal.wait_for(|value| *value).await;
    }

    fn revoke(&self) {
        self.revoked.send_replace(true);
        self.lease.lock().unwrap().take();
    }
}

pub(crate) struct SessionSubscriptions {
    pub service: Arc<SubscriptionService>,
    pub targets: HashMap<PreparedSubscriptionTarget, Arc<TargetBinding>>,
    pub cache: Arc<SubscriptionTargetCache>,
}

impl SessionSubscriptions {
    pub(crate) fn fork(&self) -> Self {
        let cache = Arc::new(SubscriptionTargetCache::default());
        self.service.register_target_cache(&cache);
        Self {
            service: Arc::clone(&self.service),
            targets: self.targets.clone(),
            cache,
        }
    }
}

pub(crate) struct SubscriptionTargetCache {
    entries: Mutex<HashMap<PreparedSubscriptionTarget, Arc<OnceCell<TargetPreparationResult>>>>,
}

pub(crate) type TargetPreparationResult = Result<Arc<TargetBinding>, CachedPreparationFailure>;

#[derive(Clone, Debug)]
pub(crate) struct CachedPreparationFailure {
    pub(crate) message: String,
    pub(crate) cacheable: bool,
    pub(crate) status_code: u16,
}

impl Default for SubscriptionTargetCache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
        }
    }
}

impl SubscriptionTargetCache {
    pub(crate) fn cell(
        &self,
        target: &PreparedSubscriptionTarget,
    ) -> Arc<OnceCell<TargetPreparationResult>> {
        let mut entries = self.entries.lock().unwrap();
        if entries.get(target).is_some_and(|cell| {
            cell.get().is_some_and(|result| {
                result
                    .as_ref()
                    .map_or_else(|failure| !failure.cacheable, |binding| binding.is_revoked())
            })
        }) {
            entries.remove(target);
        }
        entries
            .entry(target.clone())
            .or_insert_with(|| Arc::new(OnceCell::new()))
            .clone()
    }

    pub(crate) fn invalidate_failures(&self) {
        self.entries.lock().unwrap().retain(|_, cell| {
            !cell.get().is_some_and(|result| {
                result.is_err() || result.as_ref().is_ok_and(|binding| binding.is_revoked())
            })
        });
    }
}

pub(crate) struct PreparedClaudeLaunch {
    pub launch: ClaudeLaunch,
    pub subscriptions: Option<SessionSubscriptions>,
}

impl From<ClaudeLaunch> for PreparedClaudeLaunch {
    fn from(launch: ClaudeLaunch) -> Self {
        Self {
            launch,
            subscriptions: None,
        }
    }
}

impl SubscriptionService {
    pub fn new(
        root: PathBuf,
        store: Arc<ProviderConfigStore>,
        environment: BTreeMap<OsString, OsString>,
    ) -> Result<Self> {
        Ok(Self {
            manager: ModelRouterManager::new(root.clone(), environment)?,
            root,
            store,
            serial: Mutex::new(()),
            bindings: Mutex::default(),
            target_caches: Mutex::default(),
            login_attempts: Mutex::default(),
            login_options: login::LoginOptions::default(),
            settings_rounds: Mutex::default(),
            account_details: Mutex::default(),
        })
    }

    pub fn codex_egress_proxy(&self) -> Result<Option<Option<String>>> {
        self.store
            .has_subscription("codex")?
            .then(|| self.manager.egress_proxy())
            .transpose()
    }

    pub fn shutdown(&self) {
        self.manager.shutdown();
    }

    pub fn activate(&self, id: &str) -> Result<Value> {
        let _serial = self.serial.lock().unwrap();
        let Some(row) = self.store.subscription(id)? else {
            return self.store.set_active("claude-code", id);
        };
        let target = PreparedSubscriptionTarget {
            provider_id: id.to_owned(),
            provider: provider(&row)?.router_provider(),
            model: None,
        };
        let request = self.prepare_account(&target, row, true)?;
        self.prepare_launch(&request, ModelRole::Opus, None, &[])?;
        self.store
            .set_active_checked("claude-code", id, Some(&request.row.identity))
    }

    #[cfg(test)]
    pub fn delete(&self, cli: &str, id: &str) -> Result<Value> {
        self.delete_with_replacement(cli, id, None)
    }

    pub fn delete_with_replacement(
        &self,
        cli: &str,
        id: &str,
        replacement: Option<&str>,
    ) -> Result<Value> {
        let _serial = self.serial.lock().unwrap();
        let account = if cli == "claude-code" {
            self.store.subscription(id)?
        } else {
            None
        };
        let Some(account) = account else {
            return self.store.delete_with_replacement(cli, id, replacement);
        };
        if replacement.is_none() && self.store.snapshot()?["activeProviderIds"][cli] == id {
            return self.store.delete_with_replacement(cli, id, replacement);
        }
        // Disable before dropping the saved reference. An absent credential
        // can already be deleted, even when the router is unavailable.
        let name = &account.identity.credential_name;
        let connection = if model_router::credential_path(&self.root, name).is_ok()
            || self.manager.current_connection().is_some()
        {
            Some(self.manager.acquire()?)
        } else {
            None
        };
        let mut restore = false;
        if let Some((connection, _)) = &connection {
            let client = ManagementClient::new(connection);
            if let Some(file) = credential_entry(
                &client.credentials()?,
                provider(&account)?,
                &account.identity,
            ) && file["disabled"] != true
            {
                client.set_disabled(name, true)?;
                restore = true;
            }
        }
        match self.store.delete_with_replacement(cli, id, replacement) {
            Ok(result) => {
                self.revoke_provider_targets(id);
                self.account_details.lock().unwrap().remove(name);
                Ok(result)
            }
            Err(error) => {
                if restore && let Some((connection, _)) = &connection {
                    ManagementClient::new(connection)
                        .set_disabled(name, false)
                        .context("Could not restore the subscription after deletion failed")?;
                }
                Err(error)
            }
        }
    }

    pub fn switch_account(
        &self,
        owner: u64,
        provider_id: &str,
        account_id: &str,
    ) -> Result<crate::protocol::SubscriptionSettingsView> {
        self.require_supported()?;
        ensure!(
            self.settings_rounds.lock().unwrap().contains_key(&owner),
            "Subscription settings are closed"
        );
        {
            let _serial = self.serial.lock().unwrap();
            let row = self
                .store
                .subscription(provider_id)?
                .context("Subscription account is unavailable")?;
            let pool = self.store.subscription_accounts(provider_id)?;
            let target = pool
                .iter()
                .find(|entry| entry.id == account_id)
                .context("Subscription account does not exist")?
                .clone();
            if target.active {
                drop(_serial);
                return self.read_settings(owner);
            }
            let kind = provider(&row)?;
            let name = &target.identity.credential_name;
            ensure!(
                model_router::credential_path(&self.root, name).is_ok(),
                account_details::SignInRequired
            );
            let (connection, lease) = self.manager.acquire()?;
            let client = ManagementClient::new(&connection);
            let files = client.credentials()?;
            let current = credential_entry(&files, kind, &target.identity)
                .filter(|file| {
                    credential_identity_matches(
                        file,
                        &target.identity,
                        target.identity.auth_index.as_deref(),
                    ) && !needs_sign_in(file)
                })
                .context(account_details::SignInRequired)?
                .clone();
            let expected_index = current["auth_index"]
                .as_str()
                .filter(|value| !value.is_empty())
                .context(account_details::SignInRequired)?
                .to_owned();
            login::pin_client_headers(&client, kind, &current)?;
            let details = account_details::read_details(
                &client,
                kind,
                &current,
                Some(&row.model_metadata),
            );
            ensure!(
                details.account["status"] != "needs-sign-in",
                account_details::SignInRequired
            );
            let old_aliases = client.aliases(kind)?;
            let other_enabled = files
                .iter()
                .filter(|file| {
                    file["provider"] == kind.router_provider()
                        && file["disabled"] != true
                        && file["name"] != *name
                })
                .filter_map(|file| file["name"].as_str().map(str::to_owned))
                .collect::<Vec<_>>();
            self.revoke_provider_targets(provider_id);
            let next_row = StoredSubscription {
                name: row.name.clone(),
                provider: row.provider.clone(),
                identity: SubscriptionAccountIdentity {
                    credential_name: name.clone(),
                    auth_index: Some(expected_index.clone()),
                    email: details.account["email"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| target.identity.email.clone()),
                },
                account: details.account.clone(),
                model_metadata: if details.models.is_empty() {
                    row.model_metadata.clone()
                } else {
                    details.models.clone()
                },
                model_mapping: row.model_mapping.clone(),
                context_window: row.context_window,
            };
            let switch_result = (|| {
                for other in &other_enabled {
                    client.set_disabled(other, true)?;
                }
                client.set_extra_models(name, kind.prefix(), extra_models(&next_row))?;
                client.set_disabled(name, false)?;
                let deadline = Instant::now() + READY_TIMEOUT;
                loop {
                    let files = client.credentials()?;
                    if credential_entry(&files, kind, &next_row.identity).is_some_and(|file| {
                        file["auth_index"] == expected_index
                            && credential_active(file)
                            && credential_identity_matches(
                                file,
                                &next_row.identity,
                                Some(&expected_index),
                            )
                    }) {
                        break;
                    }
                    ensure!(
                        Instant::now() < deadline,
                        "Subscription credential is not active"
                    );
                    thread::sleep(POLL);
                }
                let prepared = PreparedAccount {
                    row: next_row,
                    provider: kind,
                    connection: connection.clone(),
                    lease,
                    auth_index: expected_index,
                };
                self.prepare_launch(&prepared, ModelRole::Opus, None, &[])?;
                self.store.switch_subscription_account(
                    provider_id,
                    account_id,
                    Some(&details.account),
                    (!details.models.is_empty()).then_some(details.models.as_slice()),
                )
            })();
            match switch_result {
                Ok(_) => {
                    self.remember_details(name, settings::fingerprint(&current), details);
                }
                Err(error) => {
                    let mut rollback = client.set_aliases(kind, &old_aliases);
                    self.manager
                        .remember_aliases(kind.router_provider(), old_aliases);
                    rollback = rollback.and(client.set_disabled(name, true));
                    rollback = rollback.and(client.set_prefix(name, ""));
                    for other in &other_enabled {
                        rollback = rollback.and(client.set_disabled(other, false));
                    }
                    let _ = rollback;
                    return Err(error);
                }
            }
        }
        self.read_settings(owner)
    }

    pub fn remove_account(
        &self,
        owner: u64,
        provider_id: &str,
        account_id: &str,
    ) -> Result<crate::protocol::SubscriptionSettingsView> {
        ensure!(
            self.settings_rounds.lock().unwrap().contains_key(&owner),
            "Subscription settings are closed"
        );
        {
            let _serial = self.serial.lock().unwrap();
            let row = self
                .store
                .subscription(provider_id)?
                .context("Subscription account is unavailable")?;
            let pool = self.store.subscription_accounts(provider_id)?;
            ensure!(
                pool.len() > 1,
                "Cannot remove the last account here; delete the provider channel instead"
            );
            let target = pool
                .iter()
                .find(|entry| entry.id == account_id)
                .context("Subscription account does not exist")?
                .clone();
            let kind = provider(&row)?;
            let replacement = if target.active {
                pool.iter()
                    .find(|entry| {
                        entry.id != target.id
                            && entry.account["status"].as_str() != Some("needs-sign-in")
                    })
                    .or_else(|| pool.iter().find(|entry| entry.id != target.id))
                    .cloned()
            } else {
                None
            };
            if let Ok((connection, _lease)) = self.manager.acquire() {
                let client = ManagementClient::new(&connection);
                if let Some(next) = &replacement {
                    if let Ok(files) = client.credentials()
                        && let Some(file) = credential_entry(&files, kind, &next.identity)
                        && !needs_sign_in(file)
                    {
                        let _ = client.set_disabled(&target.identity.credential_name, true);
                        let _ = client.set_prefix(&target.identity.credential_name, "");
                        let _ = client.set_extra_models(
                            &next.identity.credential_name,
                            kind.prefix(),
                            extra_models(&row),
                        );
                        let _ = client.set_disabled(&next.identity.credential_name, false);
                    }
                }
                let _ = client.set_disabled(&target.identity.credential_name, true);
                let _ = client.delete_credential(&target.identity.credential_name);
            }
            if target.active {
                self.revoke_provider_targets(provider_id);
            }
            let (_, removed_identity) = self.store.remove_subscription_account(
                provider_id,
                account_id,
                replacement.as_ref().map(|entry| entry.id.as_str()),
            )?;
            self.account_details
                .lock()
                .unwrap()
                .remove(&removed_identity.credential_name);
        }
        self.read_settings(owner)
    }

    /// Called within the account mutation boundary before another identity binds.
    pub fn revoke_provider_targets(&self, id: &str) {
        self.target_caches.lock().unwrap().retain(|cache| {
            cache.upgrade().is_some_and(|cache| {
                cache.invalidate_failures();
                true
            })
        });
        if let Some(targets) = self.bindings.lock().unwrap().remove(id) {
            for binding in targets.into_iter().filter_map(|target| target.upgrade()) {
                binding.revoke();
            }
        }
    }

    fn register_target_cache(&self, cache: &Arc<SubscriptionTargetCache>) {
        self.target_caches
            .lock()
            .unwrap()
            .push(Arc::downgrade(cache));
    }

    pub(crate) fn footer_windows(&self, binding: &TargetBinding) -> Result<Vec<Value>> {
        self.assert_identity(binding)?;
        if binding.is_antigravity() {
            let email = binding
                .identity
                .email
                .as_deref()
                .context("Account identity unavailable")?;
            let windows = crate::subscription_footer::antigravity_windows(
                email,
                self.manager.footer_environment(),
            )?;
            self.assert_identity(binding)?;
            return Ok(windows);
        }
        let connection = self
            .manager
            .current_connection()
            .context("Router offline")?;
        let files = ManagementClient::new(&connection).credentials()?;
        let file = credential_entry(&files, SubscriptionProvider::ChatGpt, &binding.identity)
            .filter(|file| {
                credential_identity_matches(file, &binding.identity, Some(&binding.auth_index))
            })
            .context("Account changed")?;
        Ok(codex_footer_windows(&file["quota"]))
    }

    pub(crate) fn recovery_credentials(&self) -> Result<Vec<Value>> {
        let (connection, _lease) = self.manager.acquire()?;
        ManagementClient::new(&connection).credentials()
    }

    pub fn prepare_session(
        self: &Arc<Self>,
        launch: ClaudeLaunch,
        preferences: &ClaudeRoleLaunchPreferences,
    ) -> Result<PreparedClaudeLaunch> {
        self.prepare_session_routes(launch, preferences, true)
            .map_err(|error| self.safe_launch_error(error))
    }

    pub fn prepare_fork_session(
        self: &Arc<Self>,
        launch: ClaudeLaunch,
        preferences: &ClaudeRoleLaunchPreferences,
    ) -> Result<PreparedClaudeLaunch> {
        self.prepare_session_routes(launch, preferences, false)
            .map_err(|error| self.safe_launch_error(error))
    }

    fn safe_launch_error(&self, error: anyhow::Error) -> anyhow::Error {
        if error.is::<LaunchMessage>() {
            return error;
        }
        let locale = current_interface_locale(read_locale_preference(&self.root));
        LaunchMessage(launch_issue_message(locale, &error), None).into()
    }

    fn prepare_session_routes(
        self: &Arc<Self>,
        mut launch: ClaudeLaunch,
        preferences: &ClaudeRoleLaunchPreferences,
        record_sign_in_status: bool,
    ) -> Result<PreparedClaudeLaunch> {
        let mut targets = HashMap::new();
        let current_role = launch.assigned_role.or(launch.subscription_role);
        let required: Vec<_> = launch
            .gateway
            .iter()
            .flat_map(|gateway| gateway.startup_connections(current_role))
            .filter_map(|connection| connection.subscription.clone())
            .collect();
        let _serial = self.serial.lock().unwrap();
        for target in required {
            if targets.contains_key(&target) {
                continue;
            }
            let row = self
                .store
                .subscription(&target.provider_id)?
                .context(LaunchIssue::AccountUnavailable)?;
            let model = target.model.clone().or_else(|| {
                current_role
                    .and_then(|role| row.model_mapping[role].as_str())
                    .map(str::to_owned)
            });
            let account = self
                .prepare_account(&target, row, record_sign_in_status)
                .map_err(|error| {
                    let Some(issue @ LaunchIssue::CredentialUnavailable(credential)) =
                        error.downcast_ref::<LaunchIssue>()
                    else {
                        return error;
                    };
                    let message =
                        issue.message(current_interface_locale(read_locale_preference(&self.root)));
                    let snapshot = json!({
                        "kind": credential.reason.status(),
                        "account": credential.account,
                        "role": current_role,
                        "providerId": target.provider_id,
                        "model": model,
                        "retryAt": credential.retry_after.as_deref().and_then(epoch_millis),
                        "message": message,
                    });
                    anyhow::Error::new(LaunchMessage(message, Some(snapshot)))
                })?;
            if let Some(model) = target.model.as_deref() {
                self.prepare_exact_model(&account, model)?;
            } else {
                let role = match launch.subscription_role {
                    Some("fable") => ModelRole::Fable,
                    Some("sonnet") => ModelRole::Sonnet,
                    Some("haiku") => ModelRole::Haiku,
                    _ => ModelRole::Opus,
                };
                let names = launch
                    .launch
                    .env
                    .keys()
                    .filter_map(|key| key.to_str())
                    .collect::<Vec<_>>();
                let window = launch_window(
                    &account,
                    preferences.context_preference(&target.provider_id),
                )
                .into_iter()
                .chain(
                    launch
                        .gateway
                        .as_ref()
                        .and_then(|gateway| gateway.context_window),
                )
                .min();
                let mut projection = self.prepare_launch(&account, role, window, &names)?;
                if launch.provider_config_id == target.provider_id
                    && launch.subscription_role.is_none()
                    && !launch.model.is_empty()
                {
                    let prefix = format!("{}/", target.prefix());
                    let model = launch.model.strip_prefix(&prefix).unwrap_or(&launch.model);
                    self.prepare_exact_model(&account, model)?;
                    projection.main_model = format!("{prefix}{model}");
                }
                launch.apply_subscription_launch(projection);
            }
            let binding = self.bind(target.clone(), account)?;
            targets.insert(target, binding);
        }
        let cache = Arc::new(SubscriptionTargetCache::default());
        self.register_target_cache(&cache);
        Ok(PreparedClaudeLaunch {
            launch,
            subscriptions: Some(SessionSubscriptions {
                service: Arc::clone(self),
                targets,
                cache,
            }),
        })
    }

    /// The logical endpoint identifies a saved account, never a network address.
    /// Re-read on both sides of preparation: a re-login may reuse the provider id.
    pub(crate) fn bind_subscription(&self, route: &AgentRoute) -> Result<Arc<TargetBinding>> {
        self.prepare_subscription_binding(route)
            .map_err(|e| self.safe_launch_error(e))
    }

    fn prepare_subscription_binding(&self, route: &AgentRoute) -> Result<Arc<TargetBinding>> {
        let check = || -> Result<()> {
            ensure!(
                route.is_managed_subscription()
                    && route.api_key.is_empty()
                    && !route.needs_adapter()
                    && self
                        .store
                        .managed_subscription_route(&route.target)?
                        .endpoint_hash()
                        == route.endpoint_hash(),
                LaunchIssue::AccountUnavailable
            );
            Ok(())
        };
        check()?;
        let binding = self.prepare_model_target(&PreparedSubscriptionTarget {
            provider_id: route.target.provider_id.clone(),
            provider: if route.target.source == "antigravity-subscription" { "antigravity" } else { "codex" },
            model: Some(route.target.model.clone()),
        })?;
        check()?;
        self.subscription_connection(&binding)?;
        Ok(binding)
    }

    /// A lease keeps the engine alive, not the account authorized. Check the
    /// current engine view even if its generation hasn't changed since launch.
    pub(crate) fn subscription_connection(&self, binding: &TargetBinding) -> Result<RouterConnection> {
        let _serial = self.serial.lock().unwrap();
        ensure!(
            matches!(binding.target.provider, "codex" | "antigravity"),
            LaunchIssue::AccountUnavailable
        );
        let connection = self.connection(binding, None)?;
        let row = self
            .store
            .subscription(&binding.target.provider_id)?
            .context(LaunchIssue::AccountUnavailable)?;
        let files = ManagementClient::new(&connection).credentials()?;
        let file = credential_entry(&files, provider(&row)?, &binding.identity)
            .context(LaunchIssue::AccountUnavailable)?;
        let fallback = if quota_timestamp(&file["next_retry_after"])
            .is_some_and(|until| until > SystemTime::now())
        {
            CredentialReason::QuotaExhausted
        } else {
            CredentialReason::Unavailable
        };
        if let Some(issue) = credential_issue(&row, Some(file), fallback) {
            return Err(issue.into());
        }
        ensure!(
            credential_active(file)
                && file["auth_index"] == binding.auth_index
                && binding
                    .identity
                    .email
                    .as_deref()
                    .is_none_or(|expected| file["email"] == expected)
                && files
                    .iter()
                    .filter(|entry| entry["provider"] == binding.target.provider && entry["disabled"] != true)
                    .count()
                    == 1,
            LaunchIssue::AccountUnavailable
        );
        self.assert_identity(binding)?;
        Ok(connection)
    }

    pub fn prepare_model_target(
        &self,
        target: &PreparedSubscriptionTarget,
    ) -> Result<Arc<TargetBinding>> {
        self.prepare_model_target_with_model(target, None)
    }

    pub fn prepare_model_target_with_model(
        &self,
        target: &PreparedSubscriptionTarget,
        request_model: Option<&str>,
    ) -> Result<Arc<TargetBinding>> {
        let _serial = self.serial.lock().unwrap();
        let row = self
            .store
            .subscription(&target.provider_id)?
            .context(LaunchIssue::AccountUnavailable)?;
        let account = self.prepare_account(target, row, true)?;
        if let Some(model) = target.model.as_deref().or(request_model) {
            self.prepare_exact_model(&account, model)?;
        } else {
            self.prepare_launch(&account, ModelRole::Opus, None, &[])?;
        }
        self.bind(target.clone(), account)
    }

    fn prepare_account(
        &self,
        target: &PreparedSubscriptionTarget,
        row: StoredSubscription,
        record_sign_in_status: bool,
    ) -> Result<PreparedAccount> {
        let major = model_router::macos_version()
            .and_then(|version| version.split('.').next()?.parse().ok());
        ensure!(
            subscription_launch::subscription_supported(cfg!(target_os = "macos"), major),
            LaunchIssue::UnsupportedPlatform
        );
        if let Some(issue) = credential_issue(&row, None, CredentialReason::Unavailable) {
            return Err(issue.into());
        }
        let provider = provider(&row)?;
        ensure!(
            provider.router_provider() == target.provider,
            LaunchIssue::AccountUnavailable
        );
        if model_router::credential_path(&self.root, &row.identity.credential_name).is_err() {
            if record_sign_in_status {
                self.store
                    .mark_subscription_needs_sign_in(&target.provider_id, &row.identity)?;
            }
            return Err(account_unavailable_issue(&row).into());
        }
        let (connection, lease) = self.manager.acquire()?;
        let client = ManagementClient::new(&connection);
        let deadline = Instant::now() + READY_TIMEOUT;
        let mut expected_index = row.identity.auth_index.clone();
        let auth_index = loop {
            let files = client.credentials()?;
            if let Some(file) = credential_entry(&files, provider, &row.identity) {
                if let Some(issue) =
                    credential_issue(&row, Some(file), CredentialReason::Unavailable)
                {
                    if matches!(
                        issue,
                        LaunchIssue::CredentialUnavailable(CredentialIssue {
                            reason: CredentialReason::SignInRequired,
                            ..
                        })
                    ) {
                        if record_sign_in_status {
                            self.store.mark_subscription_needs_sign_in(
                                &target.provider_id,
                                &row.identity,
                            )?;
                        }
                    }
                    return Err(issue.into());
                }
                if !credential_identity_matches(file, &row.identity, expected_index.as_deref()) {
                    if record_sign_in_status {
                        self.store
                            .mark_subscription_needs_sign_in(&target.provider_id, &row.identity)?;
                    }
                    return Err(account_unavailable_issue(&row).into());
                }
                if let Some(index) = file["auth_index"]
                    .as_str()
                    .filter(|index| !index.is_empty())
                {
                    if credential_active(file) {
                        if provider == SubscriptionProvider::Antigravity {
                            login::pin_client_headers(&client, provider, file)?;
                        }
                        disable_other_credentials(&client, &files, provider, &row.identity)?;
                        break index.to_owned();
                    }
                    expected_index = Some(index.to_owned());
                }
            } else if Instant::now() >= deadline {
                if record_sign_in_status {
                    self.store
                        .mark_subscription_needs_sign_in(&target.provider_id, &row.identity)?;
                }
                return Err(account_unavailable_issue(&row).into());
            }
            ensure!(
                Instant::now() < deadline,
                "Subscription credential is not active"
            );
            thread::sleep(POLL);
        };
        Ok(PreparedAccount {
            row,
            provider,
            connection,
            lease,
            auth_index,
        })
    }

    fn prepare_launch(
        &self,
        account: &PreparedAccount,
        role: ModelRole,
        window: Option<u64>,
        env: &[&str],
    ) -> Result<PreparedSubscriptionLaunch> {
        let models = account
            .row
            .model_metadata
            .iter()
            .filter_map(catalog_model)
            .collect::<Vec<_>>();
        let get = |role: &str| {
            let id = account.row.model_mapping[role].as_str()?;
            models.iter().find(|model| model.id == id)
        };
        let locale = current_interface_locale(read_locale_preference(&self.root));
        let project = |window| {
            subscription_launch::build_launch(LaunchInput {
                locale,
                provider: account.provider,
                provider_name: &account.row.name,
                router_url: &account.connection.base_url(),
                client_key: &account.connection.client_key,
                models: RoleModels {
                    opus: get("opus"),
                    fable: get("fable"),
                    sonnet: get("sonnet"),
                    haiku: get("haiku"),
                    ..Default::default()
                },
                main_role: role,
                context_window: window,
                inherited_env_names: env,
            })
            .map_err(|error| match error {
                subscription_launch::LaunchError::MissingRoleModels(_) => {
                    LaunchIssue::ModelsMissing.into()
                }
                _ => anyhow!("Subscription launch configuration is unavailable ({error:?})"),
            })
        };
        let mut plan = project(None)?;
        if let Some(window) = window {
            plan = project(Some(window))?;
            plan.env
                .insert("CLAUDE_AUTOCOMPACT_PCT_OVERRIDE".into(), "90".into());
            plan.env.insert(
                "CLAUDE_CODE_DISABLE_1M_CONTEXT".into(),
                u8::from(disables_1m_context(window)).to_string(),
            );
        }
        let client = ManagementClient::new(&account.connection);
        let name = &account.row.identity.credential_name;
        let registered_aliases = client.aliases(account.provider)?;
        let registered = client.models(name)?;
        let registered_ids = model_ids(&registered);
        let management =
            plan.management_plan(true, false, false, &registered_aliases, &registered_ids);
        if management.write_aliases {
            client.set_aliases(account.provider, &plan.aliases)?;
        }
        if management.write_prefix {
            let has_upstream = |upstream: &str| {
                registered_ids.iter().any(|id| {
                    *id == upstream
                        || id
                            .strip_prefix(account.provider.prefix())
                            .and_then(|tail| tail.strip_prefix('/'))
                            == Some(upstream)
                })
            };
            if plan.aliases.iter().any(|alias| !has_upstream(&alias.name)) {
                client.set_extra_models(
                    name,
                    account.provider.prefix(),
                    extra_models(&account.row),
                )?;
            } else {
                client.set_prefix(name, account.provider.prefix())?;
            }
        }
        if management.wait_for_aliases {
            let ids = plan
                .aliases
                .iter()
                .map(|alias| format!("{}/{}", account.provider.prefix(), alias.alias))
                .collect::<Vec<_>>();
            wait_for_models(&client, name, |registered| {
                ids.iter().all(|id| registered.contains(&id.as_str()))
            })?;
        }
        let mut catalog_models = models
            .iter()
            .map(|model| (model.id.clone(), model.id.clone()))
            .collect::<BTreeMap<_, _>>();
        catalog_models.extend(
            plan.aliases
                .iter()
                .map(|alias| (alias.alias.clone(), alias.name.clone())),
        );
        self.manager
            .remember_aliases(plan.alias_provider(), plan.aliases);
        let models = CLAUDE_ROLES.map(|role| plan.env[&role_model_env_key(role)].clone());
        let mut environment = plan.env;
        environment.remove("ANTHROPIC_BASE_URL");
        environment.remove("ANTHROPIC_AUTH_TOKEN");
        let mut settings = plan.settings;
        settings["env"]
            .as_object_mut()
            .expect("subscription settings environment")
            .extend(
                environment
                    .iter()
                    .map(|(name, value)| (name.clone(), json!(value))),
            );
        Ok(PreparedSubscriptionLaunch {
            models,
            catalog_models,
            environment,
            clear_environment: plan.clear_env,
            settings,
            main_model: plan.main_model,
        })
    }

    fn prepare_exact_model(&self, account: &PreparedAccount, model: &str) -> Result<()> {
        ensure!(
            !model.is_empty()
                && model.encode_utf16().count() <= 240
                && !model.chars().any(|c| c.is_control() || c.is_whitespace()),
            LaunchIssue::ModelsMissing
        );
        ensure!(
            account
                .row
                .model_metadata
                .iter()
                .any(|item| item["id"] == model),
            LaunchIssue::ModelsMissing
        );
        let client = ManagementClient::new(&account.connection);
        let name = &account.row.identity.credential_name;
        let prefix = account.provider.prefix();
        let routed = format!("{prefix}/{model}");
        let registered = client.models(name)?;
        let ids = model_ids(&registered);
        if ids.contains(&routed.as_str()) {
            return Ok(());
        }
        if ids.contains(&model) {
            client.set_prefix(name, prefix)?;
        } else {
            client.set_extra_models(name, prefix, extra_models(&account.row))?;
        }
        wait_for_models(&client, name, |registered| {
            registered.contains(&routed.as_str())
        })
    }

    fn bind(
        &self,
        target: PreparedSubscriptionTarget,
        account: PreparedAccount,
    ) -> Result<Arc<TargetBinding>> {
        ensure!(
            self.store
                .subscription(&target.provider_id)?
                .is_some_and(|row| row.identity == account.row.identity),
            "Subscription account changed during preparation"
        );
        let id = target.provider_id.clone();
        let binding = Arc::new(TargetBinding {
            target,
            provider_name: account.row.name,
            identity: account.row.identity,
            auth_index: account.auth_index,
            validated_generation: Mutex::new(account.connection.generation),
            revoked: watch::channel(false).0,
            lease: Mutex::new(Some(account.lease)),
        });
        let mut bindings = self.bindings.lock().unwrap();
        bindings.retain(|_, entries| {
            entries.retain(|entry| entry.strong_count() > 0);
            !entries.is_empty()
        });
        bindings
            .entry(id)
            .or_default()
            .push(Arc::downgrade(&binding));
        Ok(binding)
    }

    pub fn assert_identity(&self, binding: &TargetBinding) -> Result<()> {
        if binding.is_revoked()
            || !self
                .store
                .subscription(&binding.target.provider_id)?
                .is_some_and(|row| {
                    row.identity == binding.identity && row.provider == binding.target.provider
                })
        {
            binding.revoke();
            return Err(anyhow!(
                "Subscription account changed. Restart this Claude session."
            ));
        }
        Ok(())
    }

    pub fn connection(
        &self,
        binding: &TargetBinding,
        failed_generation: Option<u64>,
    ) -> Result<RouterConnection> {
        self.assert_identity(binding)?;
        let (connection, _lease) = match failed_generation {
            Some(generation) => self.manager.recover(generation)?,
            None => self.manager.acquire()?,
        };
        let mut validated = binding.validated_generation.lock().unwrap();
        if *validated == connection.generation {
            return Ok(connection);
        }
        let client = ManagementClient::new(&connection);
        let provider = match binding.target.provider {
            "codex" => SubscriptionProvider::ChatGpt,
            _ => SubscriptionProvider::Antigravity,
        };
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            self.assert_identity(binding)?;
            let files = client.credentials()?;
            if let Some(file) = credential_entry(&files, provider, &binding.identity) {
                if !credential_identity_matches(file, &binding.identity, Some(&binding.auth_index))
                    || needs_sign_in(file)
                {
                    return Err(anyhow!("Subscription credential did not recover"));
                }
                if credential_active(file) {
                    if provider == SubscriptionProvider::Antigravity {
                        login::pin_client_headers(&client, provider, file)?;
                    }
                    disable_other_credentials(&client, &files, provider, &binding.identity)?;
                    *validated = connection.generation;
                    return Ok(connection);
                }
            }
            ensure!(
                Instant::now() < deadline,
                "Subscription credential did not recover"
            );
            thread::sleep(POLL);
        }
    }

    pub fn mark_needs_sign_in(&self, binding: &TargetBinding) {
        if self.assert_identity(binding).is_ok() {
            let _ = self
                .store
                .mark_subscription_needs_sign_in(&binding.target.provider_id, &binding.identity);
        }
    }
}

struct PreparedAccount {
    row: StoredSubscription,
    provider: SubscriptionProvider,
    connection: RouterConnection,
    lease: RouterLease,
    auth_index: String,
}

fn launch_window(account: &PreparedAccount, preference: Option<&Value>) -> Option<u64> {
    if let Some(window) = preference
        .and_then(Value::as_u64)
        .or(account.row.context_window)
    {
        return Some(window);
    }
    let mode = preference.and_then(Value::as_str).unwrap_or_else(|| {
        if account.provider == SubscriptionProvider::ChatGpt {
            "512k"
        } else {
            "default"
        }
    });
    match mode {
        "512k" => Some(512_000),
        "maximum" => {
            let mapping = &account.row.model_mapping;
            let mut limit = 1_000_000;
            for role in CLAUDE_ROLES {
                let mapped = mapping[role].as_str().filter(|id| !id.is_empty());
                let id = if role == "fable" {
                    mapped.or_else(|| mapping["opus"].as_str())?
                } else {
                    mapped?
                };
                let model = account
                    .row
                    .model_metadata
                    .iter()
                    .find(|model| model["id"] == id)?;
                limit = limit.min(
                    model["maxContextWindow"]
                        .as_u64()
                        .or_else(|| model["contextWindow"].as_u64())?,
                );
            }
            Some(limit)
        }
        _ => None,
    }
}

fn provider(row: &StoredSubscription) -> Result<SubscriptionProvider> {
    match row.provider.as_str() {
        "codex" => Ok(SubscriptionProvider::ChatGpt),
        "antigravity" => Ok(SubscriptionProvider::Antigravity),
        _ => Err(LaunchIssue::AccountUnavailable.into()),
    }
}

fn credential_entry<'a>(
    files: &'a [Value],
    provider: SubscriptionProvider,
    identity: &SubscriptionAccountIdentity,
) -> Option<&'a Value> {
    files.iter().find(|file| {
        file["name"] == identity.credential_name && file["provider"] == provider.router_provider()
    })
}

fn credential_identity_matches(
    file: &Value,
    identity: &SubscriptionAccountIdentity,
    auth_index: Option<&str>,
) -> bool {
    auth_index.is_none_or(|index| {
        file["auth_index"]
            .as_str()
            .is_none_or(|actual| actual.is_empty() || actual == index)
    }) && identity
        .email
        .as_deref()
        .is_none_or(|email| file["email"].as_str().is_none_or(|actual| actual == email))
}

fn disable_other_credentials(
    client: &ManagementClient<'_>,
    files: &[Value],
    provider: SubscriptionProvider,
    identity: &SubscriptionAccountIdentity,
) -> Result<()> {
    // A prefixed inference request must never select another account
    // imported into the same private engine directory.
    for file in files
        .iter()
        .filter(|file| file["provider"] == provider.router_provider() && file["disabled"] != true)
    {
        if let Some(name) = file["name"]
            .as_str()
            .filter(|name| *name != identity.credential_name)
        {
            client.set_disabled(name, true)?;
        }
    }
    Ok(())
}

fn credential_active(file: &Value) -> bool {
    file["status"] == "active"
        && file["disabled"] != true
        && file["requires_sign_in"] != true
        && file["auth_index"]
            .as_str()
            .is_some_and(|index| !index.is_empty())
}

fn credential_issue(
    row: &StoredSubscription,
    file: Option<&Value>,
    fallback: CredentialReason,
) -> Option<LaunchIssue> {
    credential_issue_at(row, file, fallback, SystemTime::now())
}

fn credential_issue_at(
    row: &StoredSubscription,
    file: Option<&Value>,
    fallback: CredentialReason,
    now: SystemTime,
) -> Option<LaunchIssue> {
    let account = clean_account_name(&row.name);
    let file = file.unwrap_or(&Value::Null);
    let status = file["status"].as_str().unwrap_or_default();
    let saved_status = row.account["status"].as_str().unwrap_or_default();
    let reason = if needs_sign_in(file) || matches!(saved_status, "needs-sign-in" | "expired") {
        CredentialReason::SignInRequired
    } else if file["disabled"] == true
        || matches!(status, "disabled" | "needs-activation")
        || matches!(saved_status, "disabled" | "needs-activation")
    {
        CredentialReason::Disabled
    } else if quota_exhausted_at(file, now)
        || matches!(
            status,
            "usage_limit_reached" | "quota-exhausted" | "rate-limited"
        )
        || matches!(
            saved_status,
            "usage_limit_reached" | "quota-exhausted" | "rate-limited"
        )
    {
        CredentialReason::QuotaExhausted
    } else {
        fallback
    };
    if matches!(reason, CredentialReason::Unavailable) {
        return None;
    }
    Some(LaunchIssue::CredentialUnavailable(CredentialIssue {
        account,
        reason,
        retry_after: retry_after(row, file),
    }))
}

/// Only the fixed status and quota window fields leave the subscription service.
pub(crate) fn recovery_account(row: &StoredSubscription, files: &[Value]) -> Value {
    let file = provider(row)
        .ok()
        .and_then(|p| credential_entry(files, p, &row.identity));
    let issue = credential_issue(row, file, CredentialReason::Unavailable);
    let mut retry = None;
    let status = match issue {
        Some(LaunchIssue::CredentialUnavailable(credential)) => {
            retry = credential.retry_after.as_deref().and_then(epoch_millis);
            credential.reason.status()
        }
        _ if file.is_some_and(credential_active) => "available",
        _ => "unavailable",
    };
    let mut usage = serde_json::Map::new();
    if row.provider == "codex"
        && let Some(file) = file
        && let Some(signals) = file["quota"]["signals"].as_object()
    {
        for (key, value) in signals {
            let lowercase = key.to_ascii_lowercase();
            let Some(prefix) = lowercase.strip_suffix("used-percent") else {
                continue;
            };
            let window = match prefix {
                "x-codex-primary-" | "primary-" => "fiveHour",
                "x-codex-secondary-" | "secondary-" => "weekly",
                _ => continue,
            };
            if let Some(used) = value
                .as_f64()
                .or_else(|| value.as_str()?.parse().ok())
                .filter(|n| (0.0..=100.0).contains(n))
            {
                let mut data = json!({"used":used});
                if let Some(reset) =
                    quota_window_reset(signals, prefix, &file["quota"]["observed_at"])
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .and_then(|d| i64::try_from(d.as_millis()).ok())
                {
                    data["resetsAt"] = json!(reset);
                }
                usage.insert(window.into(), data);
            }
        }
    }
    json!({"status":status,"retryAt":retry,"usage":(!usage.is_empty()).then_some(usage)})
}

fn account_unavailable_issue(row: &StoredSubscription) -> LaunchIssue {
    LaunchIssue::CredentialUnavailable(CredentialIssue {
        account: clean_account_name(&row.name),
        reason: CredentialReason::Unavailable,
        retry_after: None,
    })
}

fn clean_account_name(name: &str) -> String {
    let cleaned = name
        .chars()
        .map(|character| character.is_control().then_some(' ').unwrap_or(character))
        .collect::<String>();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.is_empty() {
        String::new()
    } else {
        cleaned.chars().take(80).collect()
    }
}

fn quota_exhausted_at(file: &Value, now: SystemTime) -> bool {
    let used_percent = |value: &Value| {
        value
            .as_f64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))
            .is_some_and(|used: f64| used >= 100.0)
    };
    file["quota_blocked"] == true
        || file["recovery_stage"] == "quota_blocked"
        || file["quota"]["signals"].as_object().is_some_and(|signals| {
            signals.iter().any(|(key, value)| {
                let key = key.to_ascii_lowercase();
                let Some(prefix) = key.strip_suffix("used-percent") else {
                    return false;
                };
                used_percent(value)
                    && quota_window_reset(signals, prefix, &file["quota"]["observed_at"])
                        .is_none_or(|reset| reset > now)
            })
        })
        || file["status_message"].as_str().is_some_and(|message| {
            let message = message.to_ascii_lowercase();
            message.contains("usage_limit_reached") || message.contains("rate_limit")
        })
}

fn codex_footer_windows(quota: &Value) -> Vec<Value> {
    let mut windows = Vec::new();
    if let Some(signals) = quota["signals"].as_object() {
        for prefix in ["x-codex-primary-", "x-codex-secondary-"] {
            let field = |suffix: &str| {
                signals
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&format!("{prefix}{suffix}")))
                    .map(|(_, v)| v)
            };
            let label = match field("window-minutes").and_then(quota_seconds) {
                Some(300) => "5h",
                Some(10080) => "Weekly",
                _ => continue,
            };
            let reset = quota_window_reset(signals, prefix, &quota["observed_at"])
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as f64);
            if let Some(used) =
                field("used-percent").and_then(|v| v.as_f64().or_else(|| v.as_str()?.parse().ok()))
                && let Some(w) = crate::subscription_footer::window(label, 100. - used, reset)
            {
                windows.push(w);
            }
        }
    }
    windows
}

fn quota_window_reset(
    signals: &serde_json::Map<String, Value>,
    prefix: &str,
    observed_at: &Value,
) -> Option<SystemTime> {
    let signal = |suffix: &str| {
        let name = format!("{prefix}{suffix}");
        signals
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(&name))
            .map(|(_, value)| value)
    };
    if let Some(reset) = signal("reset-at").or_else(|| signal("reset_at")) {
        return quota_timestamp(reset);
    }
    let delay = quota_seconds(signal("reset-after-seconds")?)?;
    quota_timestamp(observed_at)?.checked_add(Duration::from_secs(delay))
}

fn quota_seconds(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn quota_timestamp(value: &Value) -> Option<SystemTime> {
    if let Some(seconds) = quota_seconds(value) {
        return UNIX_EPOCH.checked_add(Duration::from_secs(seconds));
    }
    // Validate the calendar date and retain the precision below a millisecond.
    let date = value.as_str()?.parse::<toml::value::Datetime>().ok()?;
    let nanos = date.time?.nanosecond.unwrap_or(0) % 1_000_000;
    let millis = crate::agent_hud_projection::timestamp_ms(value)? as i64;
    let offset = Duration::from_millis(millis.unsigned_abs());
    let time = if millis < 0 {
        UNIX_EPOCH.checked_sub(offset)?
    } else {
        UNIX_EPOCH.checked_add(offset)?
    };
    time.checked_add(Duration::from_nanos(u64::from(nanos)))
}

fn retry_after(row: &StoredSubscription, file: &Value) -> Option<String> {
    let direct = [file, &row.account]
        .into_iter()
        .find_map(|source| retry_time_value(&source["next_retry_after"]));
    direct.or_else(|| {
        let signals = file["quota"]["signals"].as_object()?;
        // Every exhausted window must reset. An unrelated window cannot tell us when.
        let mut latest = None;
        for (key, value) in signals {
            let key = key.to_ascii_lowercase();
            let Some(prefix) = key.strip_suffix("used-percent") else {
                continue;
            };
            if value
                .as_f64()
                .or_else(|| value.as_str()?.parse().ok())
                .is_some_and(|used| used >= 100.0)
            {
                let reset = quota_window_reset(signals, prefix, &file["quota"]["observed_at"])?;
                latest = latest.max(Some(reset));
            }
        }
        iso_time(latest?).ok()
    })
}

fn retry_time_value(value: &Value) -> Option<String> {
    value.as_str().and_then(validated_time).or_else(|| {
        let seconds = value
            .as_u64()
            .or_else(|| value.as_str().and_then(|value| value.parse().ok()))?;
        iso_time(UNIX_EPOCH.checked_add(Duration::from_secs(seconds))?).ok()
    })
}

fn validated_time(value: &str) -> Option<String> {
    crate::agent_hud_projection::timestamp_ms(&Value::String(value.to_owned()))
        .filter(|time| time.is_finite())
        .map(|_| value.to_owned())
}

fn needs_sign_in(file: &Value) -> bool {
    static TERMINAL_REFRESH: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:invalid[_ -]grant|invalid[_ -](?:refresh[_ -])?token|refresh[_ -]token[_ -](?:revoked|expired)|sign[_ -]in[_ -]required)\b")
            .expect("subscription refresh status pattern")
    });
    let refresh = &file["refresh_error"];
    file["requires_sign_in"] == true
        || matches!(
            file["status"].as_str(),
            Some("needs-sign-in" | "expired" | "unauthorized")
        )
        || matches!(
            file["renewal_state"].as_str(),
            Some(
                "failed"
                    | "requires_sign_in"
                    | "needs-sign-in"
                    | "sign_in_required"
                    | "expired_sign_in_required"
                    | "error"
            )
        )
        || refresh["http_status"] == 401
        || [
            refresh.as_str(),
            refresh["code"].as_str(),
            refresh["message"].as_str(),
        ]
        .into_iter()
        .flatten()
        .any(|text| TERMINAL_REFRESH.is_match(text))
}

fn model_ids(registered: &[Value]) -> Vec<&str> {
    registered
        .iter()
        .filter_map(|model| model["id"].as_str())
        .collect()
}

fn wait_for_models(
    client: &ManagementClient<'_>,
    name: &str,
    matches: impl Fn(&[&str]) -> bool,
) -> Result<()> {
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if matches(&model_ids(&client.models(name)?)) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "Subscription models were not registered before the deadline"
        );
        thread::sleep(POLL);
    }
}

fn catalog_model(model: &Value) -> Option<CatalogModel> {
    let string = |key: &str| model[key].as_str().map(str::to_owned);
    Some(CatalogModel {
        id: string("id")?,
        display_name: string("displayName"),
        owned_by: string("ownedBy"),
        context_window: model["contextWindow"].as_u64(),
        max_context_window: model["maxContextWindow"].as_u64(),
        max_output_tokens: model["maxOutputTokens"].as_u64(),
        supported_efforts: model["supportedEfforts"].as_array().map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        }),
    })
}

fn extra_models(row: &StoredSubscription) -> Vec<Value> {
    row.model_metadata
        .iter()
        .filter_map(catalog_model)
        .map(|model| {
            let mut extra = json!({"id": model.id});
            for (key, value) in [
                ("display_name", json!(model.display_name)),
                ("owned_by", json!(model.owned_by)),
                ("context_length", json!(model.context_window)),
                ("max_completion_tokens", json!(model.max_output_tokens)),
                ("thinking_levels", json!(model.supported_efforts)),
            ] {
                if !value.is_null() {
                    extra[key] = value;
                }
            }
            extra
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn row(status: &str) -> StoredSubscription {
        StoredSubscription {
            name: "  Team\nAccount  ".into(),
            provider: "codex".into(),
            identity: SubscriptionAccountIdentity {
                credential_name: "codex.json".into(),
                auth_index: Some("auth".into()),
                email: None,
            },
            account: json!({"status": status}),
            model_metadata: Vec::new(),
            model_mapping: json!({}),
            context_window: None,
        }
    }

    #[test]
    fn subscription_footer_identifies_week_by_duration_and_omits_zero_length_window() {
        let windows = codex_footer_windows(&json!({"signals":{
            "X-Codex-Primary-Used-Percent":"24","X-Codex-Primary-Window-Minutes":"10080",
            "X-Codex-Secondary-Used-Percent":"0","X-Codex-Secondary-Window-Minutes":"0"
        }}));
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["label"], "Weekly");
        assert_eq!(windows[0]["remaining"], 76.);
    }

    #[test]
    fn recovery_usage_keeps_only_reported_windows_and_known_reset_times() {
        let account = row("ready");
        let mut file = json!({"provider":"codex","name":"codex.json","auth_index":"idx","status":"active",
            "quota":{"signals":{"X-Codex-Secondary-Used-Percent":"97","primary-used-percent":"bad"}}});
        let result = recovery_account(&account, std::slice::from_ref(&file));
        assert_eq!(result["usage"], json!({"weekly":{"used":97.0}}));
        assert_eq!(result["status"], "available");
        file["quota"]["signals"] = json!({"primary-used-percent":100,"secondary-reset-at":1500});
        let result = recovery_account(&account, &[file]);
        assert_eq!(result["status"], "quota");
        assert!(result["retryAt"].is_null());
    }

    #[test]
    fn quota_issue_uses_structured_fields_and_never_status_message() {
        let file = json!({
            "status": "usage_limit_reached",
            "next_retry_after": "2026-12-10T20:23:41+08:00",
            "status_message": "private upstream text",
            "quota": {"signals": {"X-Codex-Primary-Used-Percent": 100}}
        });
        let issue = credential_issue(&row("active"), Some(&file), CredentialReason::Unavailable)
            .expect("terminal quota issue");
        let message = launch_issue_message(InterfaceLocale::Chinese, &anyhow::Error::new(issue));
        assert!(message.contains("Team Account"));
        assert!(message.contains("2026-12-10T20:23:41+08:00"));
        assert!(message.contains("额度已用尽"));
        assert!(!message.contains("private upstream text"));
    }

    #[test]
    fn missing_quota_time_uses_fixed_fallback_copy() {
        let file = json!({"status": "quota-exhausted"});
        let issue = credential_issue(&row("active"), Some(&file), CredentialReason::Unavailable)
            .expect("terminal quota issue");
        let message = launch_issue_message(InterfaceLocale::English, &anyhow::Error::new(issue));
        assert!(message.contains("Expected recovery: unknown"));
        assert!(!message.contains("status_message"));
    }

    #[test]
    fn cached_codex_snapshot_releases_at_the_window_reset() {
        let mut account = row("active");
        account.name = "ChatGPT".into();
        let mut file = json!({
            "status": "active", "quota_blocked": false, "requires_sign_in": false,
            "quota": {
                "observed_at": "2026-12-07T20:24:31.808069+08:00",
                "signals": {
                    "X-Codex-Primary-Used-Percent": "100",
                    "X-Codex-Primary-Reset-At": "1796905421"
                }
            }
        });
        let reset = UNIX_EPOCH + Duration::from_secs(1796905421);
        let issue_at = |file: &Value, now| {
            credential_issue_at(&account, Some(file), CredentialReason::Unavailable, now)
        };
        let issue = issue_at(&file, reset - Duration::from_secs(1)).unwrap();
        assert_eq!(
            issue.message(InterfaceLocale::Chinese),
            "账号「ChatGPT」额度已用尽，预计于 2026-12-10T12:23:41.000Z 恢复。请在档位表更换账号。"
        );
        assert!(!issue.cacheable_for_request());
        assert!(issue_at(&file, reset).is_none());
        assert!(issue_at(&file, reset + Duration::from_secs(1)).is_none());

        let signals = file["quota"]["signals"].as_object_mut().unwrap();
        signals.remove("X-Codex-Primary-Reset-At");
        signals.insert("X-Codex-Secondary-Reset-At".into(), json!(1));
        assert!(matches!(
            issue_at(&file, reset),
            Some(LaunchIssue::CredentialUnavailable(CredentialIssue {
                reason: CredentialReason::QuotaExhausted,
                ..
            }))
        ));
    }

    #[test]
    fn quota_windows_reset_independently_and_require_valid_times() {
        let mut file = json!({"quota": {
            "observed_at": "1970-01-01T08:00:01.000100+08:00",
            "signals": {
                "Primary-Used-Percent": 100, "PRIMARY-RESET_AT": "1970-01-01T00:00:01Z",
                "secondary-used-percent": 100, "Secondary-Reset-After-Seconds": "2"
            }
        }});
        let now = UNIX_EPOCH + Duration::from_secs(3);
        let reset = now + Duration::from_micros(100);
        assert!(quota_exhausted_at(&file, now));
        assert!(!quota_exhausted_at(&file, reset));
        file["quota"]["signals"]["secondary-reset-at"] = json!("bad epoch");
        assert!(quota_exhausted_at(&file, reset));
        file["quota"]["signals"]
            .as_object_mut()
            .unwrap()
            .remove("secondary-reset-at");
        for invalid in [
            Value::Null,
            json!("2026-02-31T00:00:00Z"),
            json!("bad date"),
        ] {
            file["quota"]["observed_at"] = invalid;
            assert!(quota_exhausted_at(&file, reset));
        }
    }

    #[test]
    fn sign_in_failure_stays_cached_and_unavailable_is_rechecked() {
        let account = row("expired");
        assert!(
            credential_issue(&account, None, CredentialReason::Unavailable)
                .unwrap()
                .cacheable_for_request()
        );
        assert!(!account_unavailable_issue(&account).cacheable_for_request());
    }

    #[test]
    fn real_quota_blocked_shape_is_immediate_and_structured() {
        let file = json!({
            "status": "error",
            "quota_blocked": true,
            "recovery_stage": "quota_blocked",
            "next_retry_after": "2026-12-10T20:23:41+08:00",
            "status_message": "usage_limit_reached: private upstream details",
            "quota": {"signals": {
                "X-Codex-Primary-Used-Percent": "100",
                "X-Codex-Primary-Reset-At": "1796905421"
            }}
        });
        let issue = credential_issue(&row("active"), Some(&file), CredentialReason::Unavailable)
            .expect("quota blocked issue");
        let message = launch_issue_message(InterfaceLocale::English, &anyhow::Error::new(issue));
        assert!(message.contains("Team Account"));
        assert!(message.contains("2026-12-10T20:23:41+08:00"));
        assert!(message.contains("used all available quota"));
        assert!(!message.contains("private upstream details"));
    }

    #[test]
    fn target_cache_shares_a_failed_preparation() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let cache = SubscriptionTargetCache::default();
            let target = PreparedSubscriptionTarget {
                provider_id: "fixture".into(),
                provider: "codex",
                model: Some("fixture-model".into()),
            };
            let calls = Arc::new(AtomicUsize::new(0));
            let cell = cache.cell(&target);
            let first = {
                let calls = Arc::clone(&calls);
                let cell = Arc::clone(&cell);
                tokio::spawn(async move {
                    cell.get_or_init(|| async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Err(CachedPreparationFailure {
                            message: "quota".into(),
                            cacheable: false,
                            status_code: 403,
                        })
                    })
                    .await
                    .clone()
                })
            };
            let second = {
                let cell = Arc::clone(&cell);
                tokio::spawn(async move {
                    cell.get_or_init(|| async {
                        Err(CachedPreparationFailure {
                            message: "other".into(),
                            cacheable: false,
                            status_code: 502,
                        })
                    })
                    .await
                    .clone()
                })
            };
            assert!(matches!(
                first.await.unwrap(),
                Err(error) if error.message == "quota"
            ));
            assert!(matches!(
                second.await.unwrap(),
                Err(error) if error.message == "quota"
            ));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            cache.invalidate_failures();
            assert!(cache.cell(&target).get().is_none());
        });
    }

    #[test]
    fn launch_issue_maps_deterministic_account_errors_to_non_retryable_gateway_status() {
        let sign_in = LaunchIssue::CredentialUnavailable(CredentialIssue {
            account: "ChatGPT".into(),
            reason: CredentialReason::SignInRequired,
            retry_after: None,
        });
        assert_eq!(sign_in.gateway_status_code(), 401);
        assert_eq!(LaunchIssue::CredentialInvalid.gateway_status_code(), 401);

        let quota = LaunchIssue::CredentialUnavailable(CredentialIssue {
            account: "ChatGPT".into(),
            reason: CredentialReason::QuotaExhausted,
            retry_after: Some("18:00".into()),
        });
        assert_eq!(quota.gateway_status_code(), 403);
        let disabled = LaunchIssue::CredentialUnavailable(CredentialIssue {
            account: "ChatGPT".into(),
            reason: CredentialReason::Disabled,
            retry_after: None,
        });
        assert_eq!(disabled.gateway_status_code(), 403);
        assert_eq!(LaunchIssue::AccountUnavailable.gateway_status_code(), 403);
        assert_eq!(LaunchIssue::ServiceNotStarted.gateway_status_code(), 502);
    }
}
