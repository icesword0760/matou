//! Compare a completed resolution with the settings catalog without probing either CLI.
use super::{CODEX_MODELS, DispatchModelCatalog, write_dispatch_json};
use crate::sessions::InterfaceLocale;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

const FILE: &str = "foreman-model-resolution.json";

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForemanModelResolution {
    request: String,
    effort: String,
    model: String,
    cli: PathBuf,
    cli_version: Option<String>,
    settings_model: Option<String>,
    mismatch: bool,
    #[serde(default)]
    missing_from_catalog: bool,
    terra_model: Option<String>,
    settings_terra_model: Option<String>,
    #[serde(default)]
    terra_mismatch: bool,
    at: u64,
}

fn cli_version(cli: &Path) -> Option<String> {
    // npm installs bin/codex.js next to the package manifest. Never run another CLI.
    let path = cli.canonicalize().ok()?;
    if !path.ends_with("bin/codex.js") {
        return None;
    }
    let manifest = path.parent()?.parent()?.join("package.json");
    let package: Value = serde_json::from_slice(&fs::read(manifest).ok()?).ok()?;
    if package["name"] != "@openai/codex" {
        return None;
    }
    Some(package["version"].as_str()?.to_owned())
}

impl DispatchModelCatalog {
    fn expected(&self, request: &str, effort: &str) -> Option<&str> {
        self.codex
            .iter()
            .find(|row| row.value == request)?
            .resolved_models
            .get(effort)
            .map(String::as_str)
            .filter(|s| !s.trim().is_empty())
    }

    pub fn compare_foreman(
        &self,
        request: &str,
        effort: &str,
        model: &str,
        terra: Option<&str>,
        cli: &Path,
        models: &[Value],
    ) -> ForemanModelResolution {
        let expected = if CODEX_MODELS.contains(&request) {
            self.expected(request, effort)
        } else {
            Some(model)
        };
        let settings_terra = terra.and_then(|_| self.expected("terra", effort));
        ForemanModelResolution {
            request: request.into(),
            effort: effort.into(),
            model: model.into(),
            cli: cli.into(),
            cli_version: cli_version(cli),
            settings_model: expected.map(str::to_owned),
            mismatch: expected.is_some_and(|s| s != model),
            missing_from_catalog: !models.is_empty()
                && models.iter().all(|row| {
                    row["slug"]
                        .as_str()
                        .is_some_and(|slug| Some(slug) != expected)
                }),
            terra_model: terra.map(str::to_owned),
            settings_terra_model: settings_terra.map(str::to_owned),
            terra_mismatch: settings_terra.is_some() && settings_terra != terra,
            at: super::epoch_seconds(),
        }
    }
}

impl ForemanModelResolution {
    pub fn save(&self, root: &Path) -> io::Result<()> {
        write_dispatch_json(&root.join(FILE), self)
    }

    pub fn load(root: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(root.join(FILE)).ok()?).ok()
    }

    pub fn feed_notice(&self) -> Option<String> {
        let expected = self.settings_model.as_deref()?;
        if !self.mismatch {
            return None;
        }
        let reason = if self.missing_from_catalog {
            format!("派活使用的 Codex 不认识 {expected}")
        } else {
            "两边使用的 Codex 程序或模型目录不同，解析结果不一致".into()
        };
        Some(format!(
            "⚠ 设置页显示 {} → {expected}（推理档位 {}），本次派活实际使用 {}（{}）。{reason}。请将会话中的 CODEX_BIN 指向设置页使用的 Codex，或升级 Codex CLI。",
            self.request,
            self.effort,
            self.model,
            self.cli_label()
        ))
    }

    fn cli_label(&self) -> String {
        self.cli_version
            .as_ref()
            .map(|v| format!("Codex {v}"))
            .unwrap_or_else(|| "Codex".into())
    }

    pub fn notice(
        &self,
        catalog: &DispatchModelCatalog,
        locale: InterfaceLocale,
    ) -> Option<String> {
        let expected = self.settings_model.as_deref()?;
        // A settings refresh may have invalidated the comparison since dispatch.
        if !self.mismatch || catalog.expected(&self.request, &self.effort) != Some(expected) {
            return None;
        }
        let cli = self.cli_label();
        let reason = if self.missing_from_catalog {
            locale.text(
                "派活目录中没有设置页的型号",
                "The dispatch catalog lacks the settings model",
            )
        } else {
            locale.text(
                "两边的 Codex 程序或模型目录解析结果不同",
                "The CLIs or catalogs resolved the alias differently",
            )
        };
        let request = &self.request;
        let effort = &self.effort;
        let model = &self.model;
        Some(match locale {
            InterfaceLocale::Chinese => format!(
                "⚠ 设置页 {request}（{effort}）→ {expected}，上次派活用了 {model}（{cli}）。{reason}。请统一 CODEX_BIN 或升级 Codex CLI。"
            ),
            InterfaceLocale::English => format!(
                "⚠ Settings show {request} ({effort}) → {expected}. Last dispatch used {model} ({cli}). {reason}. Align CODEX_BIN with Settings or upgrade the CLI."
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_matching_alias_and_effort_can_warn() {
        let mut catalog = DispatchModelCatalog::default();
        catalog
            .codex
            .iter_mut()
            .find(|row| row.value == "best")
            .unwrap()
            .resolved_models
            .insert("medium".into(), "gpt-6.3-astra".into());
        let notice = |request, effort, models: &[Value]| {
            catalog
                .compare_foreman(
                    request,
                    effort,
                    "gpt-6.2-astra",
                    None,
                    Path::new("codex"),
                    models,
                )
                .notice(&catalog, InterfaceLocale::Chinese)
        };
        assert!(notice("best", "high", &[]).is_none());
        assert!(notice("sol", "medium", &[]).is_none());
        assert!(notice("gpt-6.2-astra", "medium", &[]).is_none());
        for models in [vec![], vec![json!({"slug":"gpt-6.3-astra"})]] {
            let message = notice("best", "medium", &models).unwrap();
            assert!(message.contains("解析结果不同"));
            assert!(!message.contains("不认识"));
        }
    }
}
