//! Exact CLI choices only. Dispatch aliases and last-known defaults are not
//! evidence that the current user can select a model or reasoning level.
use super::{AgentCli, agy_effort_suffix, agy_model_line, effort_is_fixed, run_cli};
use crate::{dispatch_roles::DSH_PROVIDER_EFFORTS, provider_config::CODEX_EFFORTS};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    path::Path,
};

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct NativeModel {
    pub id: String,
    pub efforts: Vec<String>,
    pub context_window: Option<u64>,
}

impl NativeModel {
    pub fn supports(&self, requested: Option<&str>) -> bool {
        requested.is_none_or(|level| self.efforts.iter().any(|item| item == level))
    }
}

fn exact(rows: impl Iterator<Item = Value>, allowed: &[&str]) -> Vec<NativeModel> {
    let mut seen = HashSet::new();
    rows.filter_map(|row| {
        let id = row["id"].as_str()?;
        if id.is_empty()
            || id.len() > 256
            || id.starts_with('-')
            || id.chars().any(|c| c.is_control() || c.is_whitespace())
            || !seen.insert(id.to_owned())
        {
            return None;
        }
        let efforts = allowed
            .iter()
            .filter(|level| {
                row["supportedEfforts"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v.as_str() == Some(**level)))
            })
            .map(|level| level.to_string())
            .collect();
        Some(NativeModel {
            id: id.to_owned(),
            efforts,
            context_window: row["contextWindow"].as_u64().filter(|n| *n > 0),
        })
    })
    .collect()
}

/// Caller supplies the active SubscriptionService account, never a CLI debug catalog.
pub fn codex_subscription(subscription: &Value) -> Vec<NativeModel> {
    if subscription["provider"] != "codex" {
        return Vec::new();
    }
    exact(
        subscription["modelMetadata"]
            .as_array()
            .into_iter()
            .flatten()
            .cloned(),
        CODEX_EFFORTS,
    )
}

pub fn antigravity(
    cwd: &Path,
    environment: &BTreeMap<OsString, OsString>,
) -> std::io::Result<Vec<NativeModel>> {
    let (out, _) = run_cli(AgentCli::Agy, &["models"], cwd, environment)?;
    Ok(agy_rows(&out))
}

fn agy_rows(out: &str) -> Vec<NativeModel> {
    let mut seen = HashSet::new();
    out.lines()
        .filter_map(agy_model_line)
        .filter(|(id, _)| seen.insert(*id))
        .map(|(id, _)| NativeModel {
            id: id.to_owned(),
            context_window: None,
            efforts: agy_effort_suffix(id)
                .filter(|_| !effort_is_fixed("agy", id))
                .map(str::to_owned)
                .into_iter()
                .collect(),
        })
        .collect()
}

/// Only explicit static declarations in this profile. No headless adapter,
/// credential store or remote catalog is consulted for TUI choices.
pub fn dsh_models(dump: &str, provider: &str) -> Vec<NativeModel> {
    let mut blocks = dump
        .split("\n- ")
        .map(|b| b.trim_start_matches("- "))
        .filter(|b| b.lines().next() == Some("id: llm-pi-ai"));
    let Some(block) = blocks.next() else {
        return vec![];
    };
    if blocks.next().is_some() || provider.is_empty() {
        return vec![];
    }
    let Ok([entry]) = serde_yaml_ng::from_str::<[Value; 1]>(&format!("- {block}")) else {
        return vec![];
    };
    if entry.get("disabled").is_some_and(|v| v != false) {
        return vec![];
    }
    let spec = &entry["config"]["providers"][provider];
    if spec.get("disabled").is_some_and(|v| v != false) {
        return vec![];
    }
    exact(spec["models"].as_array().into_iter().flatten().map(|row| {
        let levels = row["reasoningEfforts"].as_object().map(|obj|obj.keys().collect::<Vec<_>>());
        serde_json::json!({"id":row["id"],"contextWindow":row["contextWindow"],"supportedEfforts":levels})
    }), &DSH_PROVIDER_EFFORTS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn native_caps_never_synthesize_models_or_efforts() {
        assert!(codex_subscription(&json!({"models":[{"slug":"demo"}]})).is_empty());
        let models = codex_subscription(&json!({"provider":"codex","modelMetadata":[
            {"id":"actual","supportedEfforts":["high","wrong"]},
            {"id":"--help"}
        ]}));
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "actual");
        assert!(models[0].supports(Some("high")));
        assert!(!models[0].supports(Some("medium")));
        let agy = agy_rows("orchestrator-demo\ngemini-demo-high\ngemini-demo-low\n");
        assert_eq!(agy.len(), 3);
        assert_eq!(agy[1].id, "gemini-demo-high");
        assert!(!agy[1].supports(Some("low")));
        assert!(agy[0].supports(None));
        assert!(!agy[0].supports(Some("high")));
    }

    #[test]
    fn native_caps_dsh_scopes_models_to_configured_provider() {
        let dump = "- id: llm-pi-ai\n  config:\n    providers:\n      local:\n        models:\n          - id: demo\n            contextWindow: 128000\n            reasoningEfforts: {high: a, low: b}\n";
        let rows = dsh_models(dump, "local");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].context_window, Some(128000));
        assert!(rows[0].supports(Some("low")));
        assert!(!rows[0].supports(Some("medium")));
        assert!(dsh_models(dump, "other").is_empty());
        assert!(
            dsh_models(
                &dump.replace("  config:", "  disabled: true\n  config:"),
                "local"
            )
            .is_empty()
        );
    }
}
