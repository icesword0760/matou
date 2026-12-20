//! Per-run transports are prepared off the PTY owner thread. Summary requests
//! use a separate capability so the child cannot repoint the primary.
use crate::{
    chat_adapter::ChatAdapter, codex_launch::compaction::SubscriptionAccess, dsh_launch,
    managed_bridge::ManagedBridge,
};
use anyhow::{Context, Result};
use matou_native_core::provider_config::AgentRoute;
use std::{collections::BTreeMap, ffi::OsString};

type Env = BTreeMap<OsString, OsString>;

enum Bridge {
    Chat(ChatAdapter),
    Subscription(ManagedBridge),
}

impl Bridge {
    fn start(
        route: &AgentRoute,
        env: &Env,
        access: Option<&SubscriptionAccess>,
    ) -> Result<Option<Self>> {
        if route.is_managed_subscription() {
            Ok(Some(Self::Subscription(ManagedBridge::start(
                "dsh",
                route,
                access.context("Subscription unavailable")?.clone(),
            )?)))
        } else if dsh_launch::needs_adapter(route) {
            Ok(Some(Self::Chat(ChatAdapter::start("dsh", route, env)?)))
        } else {
            Ok(None)
        }
    }

    fn connection(&self) -> (String, &str) {
        let (base, key) = match self {
            Self::Chat(b) => (&b.base_url, &b.token),
            Self::Subscription(b) => (&b.base_url, &b.token),
        };
        (format!("{base}/v1"), key)
    }
}

#[derive(Default)]
pub(crate) struct Bridges {
    primary: Option<Bridge>,
    summary: Option<Bridge>,
}

impl Bridges {
    pub fn prepare(
        route: Option<&AgentRoute>,
        env: &Env,
        access: Option<&SubscriptionAccess>,
    ) -> Result<Self> {
        let Some(route) = route else {
            return Ok(Self::default());
        };
        Ok(Self {
            primary: Bridge::start(route, env, access)?,
            summary: route
                .compaction
                .as_deref()
                .map(|r| Bridge::start(r, env, access))
                .transpose()?
                .flatten(),
        })
    }

    pub fn hot(&self) -> Option<&ChatAdapter> {
        match &self.primary {
            Some(Bridge::Chat(bridge)) => Some(bridge),
            _ => None,
        }
    }

    pub fn active(&self) -> bool {
        self.primary.is_some() || self.summary.is_some()
    }

    pub fn apply(
        &self,
        route: &AgentRoute,
        dump: &str,
        env: &mut Env,
        metadata: &mut serde_json::Value,
        secrets: &mut Vec<String>,
        choices: &[serde_json::Value],
    ) -> Result<String> {
        if self.active() {
            crate::agent_search::bypass_loopback(env);
        }
        let (base, key) = if let Some(b) = &self.primary {
            metadata["dshEffortAdapter"] = serde_json::json!(true);
            b.connection()
        } else {
            anyhow::ensure!(
                !dsh_launch::needs_adapter(route),
                "Missing primary transport"
            );
            (route.endpoint.clone(), route.api_key.as_str())
        };
        env.insert("MATOU_DSH_ROUTE_KEY".into(), key.into());
        secrets.push(key.to_owned());
        let mut summary_base = None;
        if let Some(summary) = &route.compaction
            && (self.active()
                || summary.target.source != route.target.source
                || summary.target.provider_id != route.target.provider_id)
        {
            let key = if let Some(b) = &self.summary {
                let (base, key) = b.connection();
                summary_base = Some(base);
                key
            } else {
                anyhow::ensure!(
                    !dsh_launch::needs_adapter(summary),
                    "Missing summary transport"
                );
                summary.api_key.as_str()
            };
            env.insert("MATOU_DSH_SUMMARY_KEY".into(), key.into());
            secrets.push(key.to_owned());
        }
        dsh_launch::model_patch_with_choices(dump, route, &base, choices, summary_base.as_deref())
    }
}
