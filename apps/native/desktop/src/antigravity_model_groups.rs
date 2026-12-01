//! Projects Antigravity's concrete model IDs into model choices for settings.
use std::collections::{HashMap, HashSet};

use serde_json::Value;

const LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];
const DEFAULT_ORDER: [&str; 4] = ["high", "medium", "xhigh", "low"];

pub(crate) fn is_antigravity(provider: &Value) -> bool {
    provider["subscription"]["provider"] == "antigravity"
}

fn split_variant(id: &str) -> Option<(&str, usize)> {
    let (base, suffix) = id.rsplit_once('-')?;
    LEVELS
        .iter()
        .position(|level| suffix.eq_ignore_ascii_case(level))
        .map(|index| (base, index))
}

fn series_label(base: &str, display_name: Option<&str>) -> String {
    let name = display_name.unwrap_or(base).trim();
    let clean = name
        .strip_suffix(')')
        .and_then(|name| name.rsplit_once('('))
        .filter(|(_, suffix)| {
            LEVELS
                .iter()
                .any(|level| suffix.trim().eq_ignore_ascii_case(level))
        })
        .map_or(name, |(label, _)| label.trim_end());
    let clean = if clean.is_empty() { base } else { clean };
    if base.to_ascii_lowercase().ends_with("-tiered")
        && !clean.to_ascii_lowercase().contains("tiered")
    {
        format!("{clean} (Tiered)")
    } else {
        clean.to_owned()
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Variant<'a> {
    pub(crate) id: &'a str,
    pub(crate) effort: &'static str,
}

/// Resolve the effort only when the concrete ID is still in the catalog.
pub(crate) fn concrete_effort<'a>(
    models: impl IntoIterator<Item = &'a Value>,
    id: &str,
) -> Option<&'static str> {
    let (_, level) = split_variant(id)?;
    models
        .into_iter()
        .any(|row| row["id"] == id)
        .then_some(LEVELS[level])
}

pub(crate) struct ModelChoice<'a> {
    pub(crate) value: String,
    pub(crate) label: String,
    pub(crate) metadata: &'a Value,
    variants: [Vec<&'a str>; LEVELS.len()],
}

impl<'a> ModelChoice<'a> {
    pub(crate) fn efforts(&self) -> impl Iterator<Item = &'static str> + '_ {
        LEVELS
            .into_iter()
            .zip(&self.variants)
            .filter_map(|(effort, ids)| (!ids.is_empty()).then_some(effort))
    }

    pub(crate) fn variant(&self, effort: &str) -> Option<Variant<'a>> {
        let index = LEVELS.iter().position(|level| *level == effort)?;
        Some(Variant {
            id: self.variants[index].first()?,
            effort: LEVELS[index],
        })
    }

    pub(crate) fn resolve_variant(&self, preferred_effort: &str) -> Option<Variant<'a>> {
        self.variant(preferred_effort).or_else(|| {
            DEFAULT_ORDER
                .into_iter()
                .find_map(|effort| self.variant(effort))
        })
    }

    pub(crate) fn is_series(&self) -> bool {
        self.efforts().next().is_some()
    }

    fn contains(&self, id: &str) -> bool {
        if self.is_series() {
            split_variant(id).is_some_and(|(_, index)| self.variants[index].contains(&id))
        } else {
            self.value == id
        }
    }
}

pub(crate) struct ModelGroups<'a> {
    pub(crate) choices: Vec<ModelChoice<'a>>,
}

impl<'a> ModelGroups<'a> {
    pub(crate) fn new(models: impl IntoIterator<Item = &'a Value>) -> Self {
        let mut choices: Vec<ModelChoice<'a>> = Vec::new();
        let mut groups = HashMap::new();
        let mut ids = HashSet::new();
        for row in models {
            let Some(id) = row["id"].as_str() else {
                continue;
            };
            if !ids.insert(id.to_owned()) {
                continue;
            }
            let name = row["displayName"].as_str();
            if let Some((base, level)) = split_variant(id) {
                let index = *groups.entry(base).or_insert_with(|| {
                    let index = choices.len();
                    choices.push(ModelChoice {
                        value: base.to_owned(),
                        label: series_label(base, name),
                        metadata: row,
                        variants: Default::default(),
                    });
                    index
                });
                choices[index].variants[level].push(id);
            } else {
                choices.push(ModelChoice {
                    value: id.to_owned(),
                    label: name.unwrap_or(id).to_owned(),
                    metadata: row,
                    variants: Default::default(),
                });
            }
        }
        let mut labels: HashSet<_> = choices
            .iter()
            .filter(|choice| !choice.is_series())
            .map(|choice| choice.label.clone())
            .collect();
        for choice in choices.iter_mut().filter(|choice| choice.is_series()) {
            let base = choice.value.clone();
            while !labels.insert(choice.label.clone()) {
                choice.label = format!("{} ({base})", choice.label);
            }
            // An upstream catalog can list both the base ID and suffixed IDs.
            // Preserve the standalone value and give the series its own menu key.
            while !ids.insert(choice.value.clone()) {
                choice.value.insert_str(0, "series:");
            }
        }
        Self { choices }
    }

    pub(crate) fn for_model(&self, id: &str) -> Option<&ModelChoice<'a>> {
        self.choices.iter().find(|choice| choice.contains(id))
    }

    pub(crate) fn for_selection(&self, value: &str) -> Option<&ModelChoice<'a>> {
        self.choices.iter().find(|choice| choice.value == value)
    }
}

#[cfg(test)]
pub(crate) fn antigravity_provider_fixture() -> Value {
    use serde_json::json;

    let mut models = Vec::new();
    for (id, name, levels, window) in [
        ("gemini-4-neon", "Gemini 4 Neon", LEVELS.as_slice(), 512_000),
        ("gemini-4-carbon", "Gemini 4 Carbon", &LEVELS[..3], 512_000),
        (
            "gemini-4-hydrogen",
            "Gemini 4 Hydrogen",
            LEVELS.as_slice(),
            200_000,
        ),
        (
            "gemini-4-hydrogen-tiered",
            "Gemini 4 Hydrogen",
            &LEVELS[2..],
            512_000,
        ),
        ("claude-opus-5-5", "Claude Opus 5.5", &LEVELS[..3], 512_000),
        ("gpt-oss-120b", "GPT-OSS 120B", &LEVELS[1..2], 512_000),
    ] {
        // Reverse the upstream order and give each concrete row independent
        // metadata so the view cannot infer the menu from supportedEfforts.
        for level in levels.iter().rev() {
            let display_level = match *level {
                "low" => "Low",
                "medium" => "Medium",
                "high" => "High",
                _ => "XHigh",
            };
            models.push(json!({
                "id": format!("{id}-{level}"), "displayName": format!("{name} ({display_level})"),
                "supportedEfforts": [level], "contextWindow": window,
            }));
        }
    }
    models.extend([
        json!({"id":"gemini-3.8-flash-tiered","displayName":"Gemini 3.8 Flash Tiered","supportedEfforts":["low"],"contextWindow":512_000}),
        json!({"id":"gemini-3-flash","displayName":"Gemini 3 Flash","supportedEfforts":["low","high"],"contextWindow":512_000}),
        json!({"id":"gemini-4-hydrogen-sonar","displayName":"Gemini 4 Hydrogen Sonar","contextWindow":512_000}),
    ]);
    json!({
        "id": "antigravity", "name": "Antigravity", "kind": "subscription", "cli": "claude-code",
        "modelMapping": {
            "opus":"claude-opus-5-5-high", "fable":"gemini-4-neon-xhigh",
            "sonnet":"gemini-4-hydrogen-xhigh", "haiku":"gemini-3-flash"
        },
        "effortMapping": {"opus":"follow", "fable":"low", "sonnet":"medium", "haiku":"low"},
        "subscription": {
            "provider":"antigravity", "account":{"status":"ready"}, "modelMetadata":models
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_catalog_families_and_resolves_only_real_variants() {
        let provider = antigravity_provider_fixture();
        let models = provider["subscription"]["modelMetadata"]
            .as_array()
            .unwrap();
        let groups = ModelGroups::new(models);
        let choices: Vec<_> = groups
            .choices
            .iter()
            .map(|choice| choice.label.as_str())
            .collect();
        assert_eq!(
            choices,
            [
                "Gemini 4 Neon",
                "Gemini 4 Carbon",
                "Gemini 4 Hydrogen",
                "Gemini 4 Hydrogen (Tiered)",
                "Claude Opus 5.5",
                "GPT-OSS 120B",
                "Gemini 3.8 Flash Tiered",
                "Gemini 3 Flash",
                "Gemini 4 Hydrogen Sonar"
            ]
        );
        let neon = groups.for_model("gemini-4-neon-xhigh").unwrap();
        assert_eq!(neon.value, "gemini-4-neon");
        assert_eq!(neon.efforts().collect::<Vec<_>>(), LEVELS);
        assert!(neon.variant("follow").is_none());
        assert_eq!(
            neon.resolve_variant("medium").unwrap().id,
            "gemini-4-neon-medium"
        );
        let tiered = groups.for_selection("gemini-4-hydrogen-tiered").unwrap();
        assert_eq!(tiered.efforts().collect::<Vec<_>>(), ["high", "xhigh"]);
        assert_eq!(
            tiered.resolve_variant("low").unwrap().id,
            "gemini-4-hydrogen-tiered-high"
        );
        let single = groups.for_selection("gpt-oss-120b").unwrap();
        assert_eq!(single.efforts().collect::<Vec<_>>(), ["medium"]);
        assert_eq!(single.resolve_variant("follow").unwrap().effort, "medium");
        assert!(
            !groups
                .for_model("gemini-3.8-flash-tiered")
                .unwrap()
                .is_series()
        );
        assert!(groups.for_model("gemini-3.5-neon-high").is_none());
        assert_eq!(concrete_effort(models, "gemini-3.5-neon-high"), None);
        assert!(ModelGroups::new(&[]).choices.is_empty());
    }

    #[test]
    fn preserves_original_ids_and_disambiguates_new_labels_and_menu_values() {
        let models = [
            json!({"id":"alpha-LoW", "displayName":"  Shared ( lOw )  "}),
            json!({"id":"alpha-XHIGH", "displayName":"Shared (XHigh)"}),
            json!({"id":"beta-MEDIUM", "displayName":"Shared (Medium)"}),
            json!({"id":"alpha", "displayName":"Independent (High)"}),
        ];
        let groups = ModelGroups::new(&models);
        let alpha = groups.for_model("alpha-LoW").unwrap();
        assert_eq!(alpha.label, "Shared");
        assert_ne!(alpha.value, "alpha");
        assert_eq!(alpha.resolve_variant("high").unwrap().id, "alpha-XHIGH");
        assert_eq!(concrete_effort(&models, "alpha-LoW"), Some("low"));
        assert_eq!(
            groups.for_model("alpha").unwrap().label,
            "Independent (High)"
        );
        assert_eq!(groups.for_selection("beta").unwrap().label, "Shared (beta)");
    }
}
