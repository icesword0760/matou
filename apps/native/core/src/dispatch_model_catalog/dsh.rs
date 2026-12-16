//! Use DSH's own adapters for both discovery and execution. Only provider
//! references cross profiles. Never read the credential store into Matou.
use super::{AgentCli, ProbedModels, model, run_cli};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

const OFFICIAL: &str = "deepseek-official";

fn home() -> Option<PathBuf> {
    std::env::var_os("DSH_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::home_dir().map(|p| p.join(".dsh")))
}

fn providers(home: &Path) -> Result<BTreeMap<String, Value>> {
    let mut routes = BTreeMap::new();
    // The profile used to run tasks wins if several profiles name the same route.
    for profile in ["desktop", "dsh-tui", "headless"] {
        let path = home.join("profiles").join(profile).join("cordis.patch.yml");
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if text.trim().is_empty() {
            continue;
        }
        let entries: Vec<serde_yaml_ng::Value> = serde_yaml_ng::from_str(&text)
            .ok()
            .context("无法解析 DSH 提供商配置")?;
        for entry in entries {
            if entry["id"] != "llm-pi-ai" || entry["disabled"] == true {
                continue;
            }
            let Some(items) = entry["config"]["providers"].as_mapping() else {
                continue;
            };
            for (key, spec) in items {
                let Some(id) = key.as_str() else { continue };
                // Do not copy arbitrary headers, inline tokens or executable YAML
                // into persistent task files. Native headless routes need no copy.
                if profile == "headless" {
                    routes.insert(id.to_owned(), Value::Null);
                }
                if spec.as_mapping().is_some_and(|fields| {
                    fields
                        .keys()
                        .all(|k| matches!(k.as_str(), Some("apiKeyEnv" | "displayName")))
                }) && let Some(key) = spec["apiKeyEnv"].as_str()
                    && !key.is_empty()
                    && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    routes.insert(id.to_owned(), json!({"apiKeyEnv":key}));
                }
            }
        }
    }
    Ok(routes)
}

fn overlay(routes: &BTreeMap<String, Value>) -> String {
    let mut patch = String::from("- id: credentials\n  disabled: false\n");
    let copies: BTreeMap<_, _> = routes.iter().filter(|(_, v)| !v.is_null()).collect();
    if !copies.is_empty() {
        patch.push_str(&format!(
            "- id: llm-pi-ai\n  config:\n    providers: {}\n",
            json!(copies)
        ));
    }
    patch
}

#[derive(Deserialize)]
struct Row {
    provider: String,
    id: String,
    name: String,
    efforts: Vec<String>,
}

pub(super) fn probe(env: &BTreeMap<OsString, OsString>) -> Option<ProbedModels> {
    let routes = providers(&home()?).ok()?;
    let temp = tempfile::tempdir().ok()?;
    let plugin = temp.path().join("catalog.mjs");
    let patch = temp.path().join("catalog.yml");
    fs::write(&plugin, include_str!("dsh.mjs")).ok()?;
    let source = format!(
        "{}- id: headless-runner\n  disabled: true\n- insert:\n    - id: matou-models\n      name: {}\n      inject: [llm]\n",
        overlay(&routes),
        json!(plugin)
    );
    fs::write(&patch, source).ok()?;
    let (out, cli) = run_cli(
        AgentCli::Dsh,
        &["headless", "--patch", patch.to_str()?],
        temp.path(),
        env,
    )
    .ok()?;
    let data = out
        .lines()
        .find_map(|line| line.strip_prefix("MATOU_MODELS="))?;
    let rows: Vec<Row> = serde_json::from_str(data).ok()?;
    let mut models = Vec::new();
    for row in rows {
        let (group, value) = if row.provider == OFFICIAL && !row.id.contains('/') {
            ("DeepSeek", row.id)
        } else if routes.contains_key(&row.provider) && !row.provider.contains('/') {
            (
                row.provider.as_str(),
                format!("{}/{}", row.provider, row.id),
            )
        } else {
            continue;
        };
        if value.len() > 128 || value.chars().any(char::is_whitespace) {
            continue;
        }
        let label = format!("{group} · {}", row.name);
        let mut entry = model(group, &value, &label, &[]);
        for value in &row.efforts {
            let level = native_level(&row.provider, &entry.value, value);
            if crate::dispatch_roles::DSH_PROVIDER_EFFORTS.contains(&level)
                && !entry.efforts.iter().any(|v| v == level)
            {
                entry.efforts.push(level.to_owned());
            }
        }
        models.push(entry);
    }
    (!models.is_empty()).then_some((models, cli))
}

/// Existing bare IDs and aliases continue to use the official API.
pub fn task_patch(selection: &str, effort: &str) -> Result<String> {
    let (provider, id) = selection.split_once('/').unwrap_or((OFFICIAL, selection));
    let mut patch = String::new();
    if provider != OFFICIAL {
        let routes = providers(&home().context("找不到 DSH 配置目录")?)?;
        let spec = routes
            .get(provider)
            .context("所选 DSH 提供商已不可用，请刷新本机模型并重新选择")?;
        patch = overlay(&BTreeMap::from([(provider.to_owned(), spec.clone())]));
    }
    ensure!(!id.is_empty(), "缺少 DSH 模型");
    patch.push_str(&format!(
        "- id: agent-default-model\n  config:\n    provider: {}\n    model: {}\n",
        json!(provider),
        json!(id)
    ));
    let effort = native_level(provider, id, effort);
    if effort != "none" {
        patch.push_str(&format!("    reasoningEffort: {}\n", json!(effort)));
    }
    Ok(patch)
}

fn native_level<'a>(provider: &str, id: &str, level: &'a str) -> &'a str {
    if provider == OFFICIAL && matches!(id, "deepseek-flash" | "deepseek-v4-pro") {
        return match level {
            "none" => "off",
            other => {
                crate::provider_config::canonical_effort("https://api.deepseek.com", id, other)
            }
        };
    }
    level
}

#[test]
fn native_off_is_distinct_from_an_absent_effort() {
    for (selection, expected) in [
        ("none", "off"),
        ("off", "off"),
        ("medium", "high"),
        ("max", "max"),
    ] {
        let patch = task_patch("deepseek-flash", selection).unwrap();
        assert!(patch.contains(&format!("reasoningEffort: {}", json!(expected))));
    }
}
