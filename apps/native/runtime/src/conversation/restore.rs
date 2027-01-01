//! The launch snapshot stays inside the runtime. Only decisions cross the pipe.
use super::{ProviderId, launch::ConversationLaunchPlan};
use crate::protocol::{AgMode, PermissionFact, RestoreReason as Reason, RestoreStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    Reply,
    Launch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreFacts {
    pub provider: ProviderId,
    pub id: String,
    /// Stable native creation time distinguishes two DSH roots reusing an id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dsh_created: Option<u64>,
    pub confirmed: bool,
    pub cwd: Option<PathBuf>,
    pub route: Option<String>,
    pub token_source: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub source: Source,
    pub permission: Option<PermissionFact>,
    pub network: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_scope: Option<String>,
}
// Keep paths out of binding metadata. The native two-field 0.169.1 policy
// is distinct from an explicit fullAccess policy. Network is checked separately.
pub(crate) fn codex_read_scope(sandbox: &Value) -> Option<String> {
    if sandbox["type"] != "readOnly" || !sandbox["networkAccess"].is_boolean() {
        return None;
    }
    let mut scope = sandbox.clone();
    scope.as_object_mut()?.remove("networkAccess");
    for key in ["access", "readOnlyAccess"] {
        if let Some(access) = scope.get(key) {
            match access["type"].as_str()? {
                "fullAccess" => {}
                "restricted" if access["readableRoots"].as_array()?.iter()
                    .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty())) => {}
                _ => return None,
            }
        }
    }
    scope.sort_all_objects();
    Some(format!("{:x}", Sha256::digest(scope.to_string())))
}
fn string(v: &Value) -> Option<String> {
    v.as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_owned)
}
impl RestoreFacts {
    pub(crate) fn launch(
        provider: ProviderId,
        id: String,
        model: Option<String>,
        effort: Option<String>,
    ) -> Self {
        Self {
            provider,
            id,
            dsh_created: None,
            confirmed: false,
            cwd: None,
            route: None,
            token_source: None,
            model,
            effort,
            source: Source::Launch,
            permission: None,
            network: None,
            read_scope: None,
        }
    }
    pub(crate) fn codex(id: String, v: &Value, permission: Option<PermissionFact>) -> Self {
        Self {
            confirmed: true,
            cwd: string(&v["cwd"]).map(Into::into),
            route: string(&v["modelProvider"]),
            source: Source::Reply,
            permission,
            network: v["sandbox"]["networkAccess"].as_bool(),
            read_scope: codex_read_scope(&v["sandbox"]),
            ..Self::launch(
                ProviderId::Codex,
                id,
                string(&v["model"]),
                string(&v["reasoningEffort"]),
            )
        }
    }
    pub(crate) fn claude(
        id: String,
        v: &Value,
        args: &[std::ffi::OsString],
        permission: Option<PermissionFact>,
    ) -> Self {
        let flag = |key: &str| {
            args.windows(2)
                .find(|a| a[0] == key)
                .and_then(|a| a[1].to_str())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        Self {
            route: string(&v["account"]["apiProvider"]),
            token_source: string(&v["account"]["tokenSource"]),
            permission,
            ..Self::launch(ProviderId::Claude, id, flag("--model"), flag("--effort"))
        }
    }
    pub(crate) fn ag(v: &Value) -> Self {
        let option = |key: &str| {
            let mut items = v["configOptions"]
                .as_array()?
                .iter()
                .filter(|o| o["id"] == key);
            let value = string(&items.next()?["currentValue"])?;
            items.next().is_none().then_some(value)
        };
        let id = string(&v["sessionId"]);
        let mode = string(&v["modes"]["currentModeId"]);
        let permission = match mode.as_deref().filter(|_| mode == option("mode")) {
            Some("auto") => Some(AgMode::Auto),
            Some("plan") => Some(AgMode::Plan),
            Some("default") => Some(AgMode::Default),
            Some("accept-edits") => Some(AgMode::AcceptEdits),
            _ => None,
        }
        .map(PermissionFact::Antigravity);
        Self {
            confirmed: id.is_some(),
            source: Source::Reply,
            permission,
            ..Self::launch(
                ProviderId::Antigravity,
                id.unwrap_or_default(),
                option("model"),
                option("thought_level"),
            )
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Baseline {
    pub version: u8,
    pub cwd: PathBuf,
    pub fingerprint: String,
    pub transcript: Option<bool>,
    pub facts: RestoreFacts,
}
#[derive(Default)]
pub(crate) struct Launch {
    fingerprint: String,
    alternate_fingerprints: Vec<String>,
    dsh_profile: Option<String>,
    projects: Option<PathBuf>,
    pub(crate) ag_client: Option<super::antigravity::handoff::Client>,
}
pub(crate) fn normalize_antigravity_gateway_env(
    env: &mut std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    preferences: &Value,
) {
    if let Some(hash) = preferences["agentEndpointHash"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        let source = preferences["providerSource"].as_str().unwrap_or_default();
        let id = preferences["providerConfigId"].as_str().unwrap_or_default();
        matou_native_core::pty::set_var(
            env,
            "MATOU_AGY_CARD_GATEWAY".into(),
            "1".into(),
        );
        matou_native_core::pty::set_var(
            env,
            "AGY_LLM_GATEWAY_URL".into(),
            format!("managed/{source}/{id}/{hash}").into(),
        );
        matou_native_core::pty::set_var(
            env,
            "AGY_LLM_GATEWAY_API_KEY".into(),
            "managed".into(),
        );
    }
}

impl Launch {
    pub fn capture(plan: &ConversationLaunchPlan, cwd: &Path) -> Self {
        let mut env = plan.environment();
        let mut role_provider_ids = Vec::new();
        if let ConversationLaunchPlan::Claude { subscriptions: Some(route), .. } = plan {
            // The request gateway chooses a fresh listener for each run. Pin
            // the configured provider instead of fingerprinting that listener.
            matou_native_core::pty::set_var(
                &mut env, "ANTHROPIC_BASE_URL".into(), format!("subscription/{}", route.provider_id).into(),
            );
            role_provider_ids = route.role_provider_ids.clone();
        }
        if let ConversationLaunchPlan::Antigravity { preferences, .. } = plan {
            normalize_antigravity_gateway_env(&mut env, preferences);
        }
        let mut capture = Self::from_environment(plan.provider(), cwd, &env);
        if !role_provider_ids.is_empty() {
            let mut alts = Vec::with_capacity(role_provider_ids.len());
            for provider_id in role_provider_ids {
                let mut alt_env = env.clone();
                matou_native_core::pty::set_var(
                    &mut alt_env,
                    "ANTHROPIC_BASE_URL".into(),
                    format!("subscription/{provider_id}").into(),
                );
                let alt_fp = Self::from_environment(plan.provider(), cwd, &alt_env).fingerprint;
                if alt_fp != capture.fingerprint && !alts.contains(&alt_fp) {
                    alts.push(alt_fp);
                }
            }
            capture.alternate_fingerprints = alts;
        }
        if plan.provider() == ProviderId::Antigravity && plan.args() == [std::ffi::OsString::from("acp")] {
            capture.ag_client = super::antigravity::handoff::Client::capture(plan.executable());
        }
        capture
    }

    /// A Claude role-gateway card intentionally switches between roles backed
    /// by different configured providers (for example Opus on DeepSeek and
    /// Sonnet on a subscription). Allow cold restart when both baselines use
    /// `matou-role/*` and the previous fingerprint belongs to a provider still
    /// authorized in this card's active role gateway.
    pub(crate) fn accepts_previous_fingerprint(&self, old: &Baseline, now: &Baseline) -> bool {
        old.facts.provider == ProviderId::Claude
            && now.facts.provider == ProviderId::Claude
            && old
                .facts
                .model
                .as_deref()
                .is_some_and(|m| m.starts_with("matou-role/"))
            && now
                .facts
                .model
                .as_deref()
                .is_some_and(|m| m.starts_with("matou-role/"))
            && self
                .alternate_fingerprints
                .iter()
                .any(|fp| fp == &old.fingerprint)
    }
    pub(crate) fn from_environment(
        provider: ProviderId,
        cwd: &Path,
        env: &std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    ) -> Self {
        let get = |key: &str| {
            matou_native_core::pty::get_var(env, key)
                .and_then(|s| s.to_str())
                .unwrap_or("")
        };
        let home = get("HOME");
        let mut projects = None;
        let (endpoint, key, extra) = match provider {
            ProviderId::Claude => {
                projects = crate::owner::claude_projects_for(cwd, env);
                let api = get("ANTHROPIC_API_KEY");
                let token = get("ANTHROPIC_AUTH_TOKEN");
                (
                    get("ANTHROPIC_BASE_URL"),
                    if api.is_empty() { token } else { api },
                    if !api.is_empty() && !token.is_empty() {
                        format!("\n{token}")
                    } else {
                        String::new()
                    },
                )
            }
            ProviderId::Antigravity => {
                let root = crate::antigravity_catalog::catalog_root(Path::new(home), env);
                let provider = std::fs::read(root.join("settings.json"))
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                    .map(|v| v["modelProvider"].to_string())
                    .unwrap_or_default();
                let gateway_url = get("AGY_LLM_GATEWAY_URL");
                let gateway_key = get("AGY_LLM_GATEWAY_API_KEY");
                let gateway_extra = if gateway_url.is_empty() && gateway_key.is_empty() {
                    String::new()
                } else {
                    format!("\ngateway:{gateway_url}:{gateway_key}")
                };
                (
                    get("GOOGLE_GEMINI_BASE_URL"),
                    get("GEMINI_API_KEY"),
                    format!(
                        "\n{home}\n{}\n{provider}{}{gateway_extra}",
                        root.display(),
                        super::antigravity::handoff::native_profile(env).unwrap_or_default()
                    ),
                )
            }
            ProviderId::Dsh => (
                "",
                get("DEEPSEEK_API_KEY"),
                format!("\n{:?}", crate::owner::dsh_history_root(Some(env))),
            ),
            ProviderId::Codex => (get("OPENAI_BASE_URL"), get("OPENAI_API_KEY"), String::new()),
        };
        let fingerprint = if endpoint.is_empty() && key.is_empty() && extra.is_empty() {
            "absent".into()
        } else {
            format!("{:x}", Sha256::digest(format!("{endpoint}\n{key}{extra}")))[..16].to_string()
        };
        Self {
            dsh_profile: (provider == ProviderId::Dsh)
                .then(|| super::dsh::handoff::profile_revision(env))
                .flatten(),
            fingerprint,
            alternate_fingerprints: Vec::new(),
            ag_client: None,
            projects,
        }
    }
    pub fn snapshot(&self, cwd: &Path, facts: RestoreFacts) -> Baseline {
        let transcript = self
            .projects
            .as_ref()
            .map(|root| crate::provider_catalog::resume_transcript(root, cwd, &facts.id).is_some());
        Baseline {
            version: 1,
            cwd: cwd.into(),
            fingerprint: if facts.provider == ProviderId::Dsh
                && facts.token_source.as_deref() == Some("file")
            {
                self.dsh_profile
                    .as_ref()
                    .map(|revision| {
                        format!(
                            "{:x}",
                            Sha256::digest(format!("{}\n{revision}", self.fingerprint))
                        )[..16]
                            .to_string()
                    })
                    .unwrap_or_else(|| "absent".to_owned())
            } else {
                self.fingerprint.clone()
            },
            transcript,
            facts,
        }
    }
}

fn permission(old: &RestoreFacts, now: &RestoreFacts) -> Result<(), Reason> {
    use crate::protocol::{ClaudeMode::*, SandboxScope::*};
    use PermissionFact::*;
    let rank = |s| match s {
        ReadOnly => 0,
        Workspace {
            extra_roots: false,
            temp: false,
        } => 1,
        Workspace { .. } => 2,
        Unrestricted => 3,
        External => 4,
    };
    let ag = |m| match m {
        AgMode::Plan => 0,
        AgMode::Default => 1,
        AgMode::AcceptEdits => 2,
        AgMode::Auto => 3,
        AgMode::BypassPermissions => 4,
    };
    let allowed = match (now.provider, old.permission, now.permission) {
        (ProviderId::Claude, Some(Claude(a)), Some(Claude(b))) => {
            a == b
                || b == Plan
                || (b == Default && matches!(a, AcceptEdits | DontAsk | BypassPermissions | Auto))
        }
        (ProviderId::Antigravity, Some(Antigravity(a)), Some(Antigravity(b))) => ag(b) <= ag(a),
        (
            ProviderId::Codex,
            Some(Codex {
                sandbox: a,
                approval: p,
                reviewer: r,
                ..
            }),
            Some(Codex {
                sandbox: b,
                approval: q,
                reviewer: s,
                ..
            }),
        ) => {
            if b == ReadOnly && (now.read_scope.is_none()
                || (a == ReadOnly && old.read_scope != now.read_scope))
            {
                return Err(Reason::PermissionUnreadable);
            }
            let net = |f: &RestoreFacts, sandbox| match sandbox {
                Unrestricted => Some(true),
                _ => f.network,
            };
            let (Some(before), Some(after)) = (net(old, a), net(now, b)) else {
                return Err(Reason::PermissionUnreadable);
            };
            a != External
                && b != External
                && p == q
                && r == s
                && (before || !after)
                && (a == b || rank(b) < rank(a))
        }
        (
            ProviderId::Dsh,
            Some(Dsh { workspace_write: old_write, full_access: old_full, plan: old_plan }),
            Some(Dsh { workspace_write: write, full_access: full, plan }),
        ) => {
            let rank = |w: bool, f: bool| if f { 2u8 } else if w { 1 } else { 0 };
            rank(write, full) <= rank(old_write, old_full) && (!old_plan || plan)
        }
        _ => return Err(Reason::PermissionUnreadable),
    };
    allowed.then_some(()).ok_or(Reason::PermissionWider)
}
pub(super) fn directory_matches(launch: &Path, reported: &Path) -> bool {
    // macOS may resolve /var to /private/var when the child reports its cwd.
    launch == reported
        || (reported.is_absolute()
            && launch
                .canonicalize()
                .ok()
                .zip(reported.canonicalize().ok())
                .is_some_and(|(left, right)| left == right))
}

pub(crate) fn is_managed_dsh_provider(route: &str) -> bool {
    route.strip_prefix("matou-").is_some_and(|hex| {
        hex.len() == 16 && hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn valid_dsh_restore_route(route: Option<&str>, token_source: Option<&str>) -> bool {
    (route == Some("deepseek-official") && matches!(token_source, Some("env" | "file")))
        || (route.is_some_and(is_managed_dsh_provider) && token_source == Some("managed"))
}

impl Baseline {
    // A switch has no consent flow for changed settings. Require exact,
    // native readback, not a launch default or even a stricter replacement.
    pub(crate) fn matches_handoff(&self, source: &Self) -> bool {
        let facts = &source.facts;
        source.version == 1
            && facts.confirmed
            && facts.source == Source::Reply
            && facts.cwd.is_some()
            && facts.route.is_some()
            && (facts.effort.is_some()
                || facts.route.as_deref().is_some_and(is_managed_dsh_provider))
            && !source.fingerprint.is_empty()
            && source.fingerprint != "absent"
            && self == source
            && matches!(verify(source, self), Ok(RestoreStatus::Restored))
    }

    // Only legacy clients may validate a target without a frozen source.
    pub(crate) fn check_target(
        &self,
        expected: &str,
        previous: Option<&Self>,
    ) -> Result<(), Reason> {
        let b = &self.facts;
        if b.id != expected
            || b.cwd
                .as_ref()
                .is_some_and(|p| !directory_matches(&self.cwd, p))
            || matches!(b.provider, ProviderId::Codex | ProviderId::Antigravity | ProviderId::Dsh) && !b.confirmed
            || b.provider == ProviderId::Dsh && (b.dsh_created.unwrap_or_default() == 0
                || b.cwd.is_none() || b.source != Source::Reply
                || previous.is_some_and(|old| old.facts.dsh_created != b.dsh_created))
            || b.provider == ProviderId::Codex && b.cwd.is_none()
            || b.provider == ProviderId::Claude && self.transcript != Some(true)
            || previous.is_some_and(|old| {
                old.cwd != self.cwd
                    || old.facts.provider != b.provider
                    || old.facts.confirmed != b.confirmed
                    || old.facts.cwd != b.cwd
            })
        {
            return Err(Reason::IdentityMismatch);
        }
        if matches!(b.provider, ProviderId::Codex | ProviderId::Claude) && b.route.is_none()
            || b.provider == ProviderId::Claude && b.token_source.is_none()
            || b.provider == ProviderId::Dsh
                && (!valid_dsh_restore_route(b.route.as_deref(), b.token_source.as_deref())
                    || self.fingerprint == "absent")
            || previous.is_some_and(|old| {
                old.fingerprint != self.fingerprint
                    || old.facts.route != b.route
                    || old.facts.token_source != b.token_source
            })
        {
            return Err(Reason::RouteChanged);
        }
        // Even without a prior baseline the target must report a comparable mode.
        permission(previous.map_or(b, |old| &old.facts), b)?;
        if b.model.is_none()
            || (b.provider == ProviderId::Antigravity
                && b.effort.is_none()
                && !self.fingerprint.contains("\ngateway:"))
            || previous.is_some_and(|old| {
                old.facts.model.is_none()
                    || old.facts.source != b.source
                    || (b.provider == ProviderId::Antigravity
                        && old.facts.effort.is_none()
                        && !old.fingerprint.contains("\ngateway:"))
            })
        {
            return Err(Reason::ModelUnreadable);
        }
        Ok(())
    }
}

/// Both sides are reservations without a turn. Only Codex allocates a new ID.
/// A Claude transcript appearing in the meantime makes this path ineligible.
pub(crate) fn verify_unused(old: &Baseline, now: &Baseline) -> Result<RestoreStatus, Reason> {
    let mut expected = old.clone();
    if old.facts.provider == ProviderId::Codex {
        expected.facts.id.clone_from(&now.facts.id);
    }
    if expected.version != 1 || now.facts.id.trim().is_empty() || &expected != now {
        return Err(Reason::IdentityMismatch);
    }
    match now.facts.provider {
        ProviderId::Codex => verify(&expected, now),
        ProviderId::Claude if now.transcript == Some(false) && now.facts.route.is_some()
            && now.facts.token_source.is_some() && now.facts.model.is_some() && now.facts.permission.is_some() =>
            Ok(RestoreStatus::Restored),
        _ => Err(Reason::IdentityMismatch),
    }
}

pub(crate) fn verify(old: &Baseline, now: &Baseline) -> Result<RestoreStatus, Reason> {
    let (a, b) = (&old.facts, &now.facts);
    if old.version != 1 {
        return Err(Reason::BaselineMissing);
    }
    now.check_target(&a.id, Some(old))?;
    let diff = |a: &Option<String>, b: &Option<String>| {
        (a != b).then(|| [a.clone().unwrap_or_default(), b.clone().unwrap_or_default()])
    };
    let model = diff(&a.model, &b.model);
    let effort = diff(&a.effort, &b.effort);
    // The permission comparison above has already rejected wider or incomparable values.
    let permission = a
        .permission
        .zip(b.permission)
        .filter(|(before, after)| before != after)
        .map(|(before, after)| [before, after]);
    let network_restricted = b.provider == ProviderId::Codex
        && (a.network == Some(true)
            || matches!(
                a.permission,
                Some(PermissionFact::Codex {
                    sandbox: crate::protocol::SandboxScope::Unrestricted,
                    ..
                })
            ))
        && b.network == Some(false);
    if model.is_some() || effort.is_some() || permission.is_some() || network_restricted {
        Ok(RestoreStatus::Confirm {
            nonce: uuid::Uuid::new_v4().to_string(),
            model,
            effort,
            permission,
            network_restricted,
        })
    } else {
        Ok(RestoreStatus::Restored)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{ApprovalPolicy, ClaudeMode, Reviewer, SandboxScope};
    use serde_json::json;
    fn sample() -> Baseline {
        let cwd = std::env::current_dir().unwrap();
        let facts = RestoreFacts::codex(
            "original".into(),
            &json!({
                "cwd":cwd,"modelProvider":"peer","model":"compact","reasoningEffort":null,"sandbox":{"type":"readOnly","networkAccess":false}
            }),
            Some(PermissionFact::Codex { plan: false,
                sandbox: SandboxScope::ReadOnly,
                approval: ApprovalPolicy::OnRequest,
                reviewer: Reviewer::User,
            }),
        );
        Launch::default().snapshot(&cwd, facts)
    }
    #[test]
    fn codex_permission_recovery_requires_exact_read_scope() {
        let old = sample();
        let with_scope = |sandbox: Value| {
            let mut now = old.clone();
            now.facts = RestoreFacts::codex("original".into(), &json!({
                "cwd":old.cwd,"modelProvider":"peer","model":"compact","reasoningEffort":null,"sandbox":sandbox
            }), old.facts.permission);
            now
        };
        let restricted = |root| with_scope(json!({"type":"readOnly","networkAccess":false,
            "access":{"type":"restricted","readableRoots":[root],"includePlatformDefaults":false}}));
        let a = restricted("/private/a");
        assert!(verify(&a, &restricted("/private/b")).is_err());
        assert!(verify(&a, &old).is_err());
        assert!(verify(&old, &with_scope(json!({"type":"readOnly","networkAccess":false,
            "access":{"type":"fullAccess"}}))).is_err());
        assert!(!serde_json::to_string(&a).unwrap().contains("/private/a"));
        assert_eq!(verify(&old, &old), Ok(RestoreStatus::Restored));
    }
    #[test]
    fn restore_checks_identity_route_permission_before_settings() {
        let old = sample();
        assert_eq!(verify(&old, &old), Ok(RestoreStatus::Restored));
        for mutate in [
            (|b: &mut Baseline| b.facts.id.push('x')) as fn(&mut Baseline),
            |b| b.facts.confirmed = false,
            |b| b.facts.provider = ProviderId::Claude,
            |b| b.cwd.push("different"),
            |b| b.facts.cwd = Some("other".into()),
        ] {
            let mut now = old.clone();
            mutate(&mut now);
            assert_eq!(verify(&old, &now), Err(Reason::IdentityMismatch));
        }
        let mut now = old.clone();
        now.facts.model = Some("new".into());
        now.facts.network = Some(true);
        assert_eq!(verify(&old, &now), Err(Reason::PermissionWider));
        now.facts.permission = None;
        assert_eq!(verify(&old, &now), Err(Reason::PermissionUnreadable));
        now.fingerprint.push('x');
        assert_eq!(verify(&old, &now), Err(Reason::RouteChanged));
        now.fingerprint = old.fingerprint.clone();
        now.facts.route = None;
        assert_eq!(verify(&old, &now), Err(Reason::RouteChanged));
    }
    #[test]
    fn network_only_restriction_requires_confirmation() {
        let now = sample();
        let mut old = now.clone();
        old.facts.network = Some(true);
        assert!(matches!(
            verify(&old, &now),
            Ok(RestoreStatus::Confirm {
                permission: None,
                network_restricted: true,
                model: None,
                effort: None,
                ..
            })
        ));
        assert_eq!(verify(&now, &old), Err(Reason::PermissionWider));
    }

    #[test]
    fn restore_permission_orders_do_not_guess() {
        use SandboxScope::*;
        let mut a = sample().facts;
        let mut b = a.clone();
        let sandbox = |sandbox| {
            Some(PermissionFact::Codex { plan: false,
                sandbox,
                approval: ApprovalPolicy::OnRequest,
                reviewer: Reviewer::User,
            })
        };
        a.permission = sandbox(Workspace {
            extra_roots: false,
            temp: true,
        });
        assert!(permission(&a, &b).is_ok());
        b.permission = sandbox(Workspace {
            extra_roots: true,
            temp: false,
        });
        assert_eq!(permission(&a, &b), Err(Reason::PermissionWider));
        b.permission = sandbox(External);
        assert!(permission(&a, &b).is_err());
        b.permission = sandbox(ReadOnly);
        b.network = None;
        assert_eq!(permission(&a, &b), Err(Reason::PermissionUnreadable));
        a.provider = ProviderId::Claude;
        b.provider = a.provider;
        a.permission = Some(PermissionFact::Claude(ClaudeMode::Auto));
        b.permission = Some(PermissionFact::Claude(ClaudeMode::Default));
        assert!(permission(&a, &b).is_ok());
        assert_eq!(permission(&b, &a), Err(Reason::PermissionWider));
        let mut reply = json!({"sessionId":"s","modes":{"currentModeId":"plan"},"configOptions":[{"id":"mode","currentValue":"default"}]});
        assert_eq!(RestoreFacts::ag(&reply).permission, None);
        reply["modes"]["currentModeId"] = json!("default");
        a = RestoreFacts::ag(&reply);
        b = a.clone();
        b.permission = Some(PermissionFact::Antigravity(AgMode::Plan));
        assert!(permission(&a, &b).is_ok());
        assert_eq!(permission(&b, &a), Err(Reason::PermissionWider));
    }
    #[test]
    fn restore_claude_requires_project_file_and_both_account_fields() {
        let args = [
            "--model".into(),
            "large".into(),
            "--effort".into(),
            "medium".into(),
        ];
        let facts = RestoreFacts::claude(
            "session".into(),
            &json!({"account":{"apiProvider":"api","tokenSource":"env"}}),
            &args,
            Some(PermissionFact::Claude(ClaudeMode::Default)),
        );
        assert_eq!(facts.source, Source::Launch);
        assert_eq!(facts.model.as_deref(), Some("large"));
        assert_eq!(facts.effort.as_deref(), Some("medium"));
        let mut a = sample();
        a.facts = facts;
        let mut b = a.clone();
        assert_eq!(verify(&a, &b), Err(Reason::IdentityMismatch));
        a.transcript = Some(false);
        b.transcript = Some(false);
        assert_eq!(verify_unused(&a, &b), Ok(RestoreStatus::Restored));
        b.facts.id.push_str("-other");
        assert_eq!(verify_unused(&a, &b), Err(Reason::IdentityMismatch));
        b.facts.id.clone_from(&a.facts.id);
        b.transcript = Some(true);
        assert_eq!(verify_unused(&a, &b), Err(Reason::IdentityMismatch));
        assert_eq!(verify(&a, &b), Ok(RestoreStatus::Restored));
        b.facts.token_source = Some("other".into());
        assert_eq!(verify(&a, &b), Err(Reason::RouteChanged));
    }

    #[test]
    fn claude_role_gateway_accepts_previous_assigned_provider_fingerprint() {
        let cwd = std::env::current_dir().unwrap();
        let make_env = |provider_id: &str| {
            std::collections::BTreeMap::from([
                (
                    std::ffi::OsString::from("ANTHROPIC_BASE_URL"),
                    std::ffi::OsString::from(format!("subscription/{provider_id}")),
                ),
                (
                    std::ffi::OsString::from("ANTHROPIC_API_KEY"),
                    std::ffi::OsString::from("matou-local-role-gateway"),
                ),
            ])
        };
        let opus_launch = Launch::from_environment(ProviderId::Claude, &cwd, &make_env("provider-opus"));
        let mut sonnet_launch = Launch::from_environment(ProviderId::Claude, &cwd, &make_env("provider-sonnet"));
        sonnet_launch.alternate_fingerprints = vec![opus_launch.fingerprint.clone()];

        let args = [
            "--model".into(),
            "matou-role/sonnet".into(),
            "--effort".into(),
            "medium".into(),
        ];
        let facts = RestoreFacts::claude(
            "session".into(),
            &json!({"account":{"apiProvider":"firstParty","tokenSource":"none"}}),
            &args,
            Some(PermissionFact::Claude(ClaudeMode::BypassPermissions)),
        );
        let mut old = opus_launch.snapshot(&cwd, facts.clone());
        old.transcript = Some(true);
        let mut now = sonnet_launch.snapshot(&cwd, facts);
        now.transcript = Some(true);

        assert_ne!(old.fingerprint, now.fingerprint);
        assert!(sonnet_launch.accepts_previous_fingerprint(&old, &now));

        // Unrelated provider fingerprint must still be rejected.
        let rogue_launch = Launch::from_environment(ProviderId::Claude, &cwd, &make_env("provider-rogue"));
        let mut rogue_old = rogue_launch.snapshot(&cwd, old.facts.clone());
        rogue_old.transcript = Some(true);
        assert!(!sonnet_launch.accepts_previous_fingerprint(&rogue_old, &now));

        // Non-role Claude session must still enforce exact provider fingerprint.
        let mut direct_old = old.clone();
        direct_old.facts.model = Some("claude-sonnet-4-6".into());
        assert!(!sonnet_launch.accepts_previous_fingerprint(&direct_old, &now));
    }
}
