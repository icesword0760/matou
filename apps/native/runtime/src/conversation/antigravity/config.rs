use std::collections::HashSet;

use agent_client_protocol::v1::schema::{
    SessionConfigKind, SessionConfigOption, SessionConfigOptionCategory, SessionConfigSelectOptions,
};
use serde_json::Value;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Selector {
    pub id: String,
    pub values: Vec<String>,
    pub current: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Settings {
    pub model: Selector,
    pub effort: Option<Selector>,
    pub mode: Option<String>,
}

impl Selector {
    fn parse(option: SessionConfigOption, id: &str) -> Option<Self> {
        if option.id.0.as_ref() != id {
            return None;
        }
        let SessionConfigKind::Select(select) = option.kind else { return None };
        let SessionConfigSelectOptions::Ungrouped(entries) = select.options else { return None };
        let mut values = Vec::new();
        let mut names = HashSet::new();
        let mut seen = HashSet::new();
        for entry in entries {
            let value = entry.value.0.to_string();
            if value.trim().is_empty() || !seen.insert(entry.value)
                || entry.name.trim().is_empty() || !names.insert(entry.name) {
                return None;
            }
            values.push(value);
        }
        let current = select.current_value.0.to_string();
        seen.contains(&select.current_value).then(|| Self {
            id: id.into(), values, current,
        })
    }
}

impl Settings {
    pub fn parse(response: &Value) -> Option<Self> {
        // Decode strictly. An omitted malformed duplicate must not turn an
        // ambiguous ID into a writable one. Category alone is only a UI hint.
        let options: Vec<SessionConfigOption> =
            serde_json::from_value(response.get("configOptions")?.clone()).ok()?;
        let (mut model, mut effort) = (None, None);
        let mut ids = HashSet::new();
        for option in options {
            if option.id.0.trim().is_empty() || !ids.insert(option.id.clone()) { return None; }
            match option.category {
                Some(SessionConfigOptionCategory::Model) => {
                    model = Some(Selector::parse(option, "model")?);
                }
                Some(SessionConfigOptionCategory::ThoughtLevel) => {
                    effort = Some(Selector::parse(option, "thought_level")?);
                }
                _ => {}
            }
        }
        let mode = confirmed_mode(response, false).map(str::to_owned);
        // The native effort selector changes with the model. It is actionable
        // only alongside an independent readback of the current mode.
        Some(Self { model: model?, effort: effort.filter(|_| mode.is_some()), mode })
    }

    pub fn option(&self, id: &str) -> Option<&Selector> {
        match id {
            "model" => Some(&self.model),
            "thought_level" => self.effort.as_ref(),
            _ => None,
        }
    }
}

// Only a unique, flat mode selector authorizes a transition. Other values
// (notably accept-edits) may exist in the catalog but are never targets.
pub(super) fn mode(response: &Value) -> Option<&str> {
    confirmed_mode(response, true)
}

// Reading a fixed mode does not require permission to switch it.
pub(super) fn confirmed_mode(response: &Value, require_switch: bool) -> Option<&str> {
    let mut modes = response["configOptions"]
        .as_array()?
        .iter()
        .filter(|o| o["id"] == "mode" || o["category"] == "mode");
    let option = modes.next()?;
    if modes.next().is_some()
        || option["id"] != "mode"
        || option["type"] != "select"
        || option.get("category").is_some_and(|c| c != "mode")
    {
        return None;
    }
    let mut values = HashSet::new();
    for entry in option["options"].as_array()? {
        let value = entry["value"].as_str()?;
        if value.trim().is_empty() || !values.insert(value) {
            return None;
        }
    }
    let current = option["currentValue"].as_str()?;
    if response
        .get("modes")
        .is_some_and(|m| m["currentModeId"] != current)
    {
        return None;
    }
    if require_switch
        && !(values.contains("plan")
            && values.contains("default")
            && matches!(current, "plan" | "default" | "accept-edits" | "auto"))
    {
        return None;
    }
    values.contains(current).then_some(current)
}

pub(super) fn available_modes(response: &Value) -> Vec<String> {
    let Some(options) = response["configOptions"].as_array() else {
        return Vec::new();
    };
    let Some(mode_opt) = options
        .iter()
        .find(|o| o["id"] == "mode" && o["type"] == "select")
    else {
        return Vec::new();
    };
    let Some(opt_values) = mode_opt["options"].as_array() else {
        return Vec::new();
    };
    let Some(available) = response["modes"]["availableModes"].as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for id in ["default", "accept-edits", "plan", "auto"] {
        let in_modes = available.iter().filter(|v| v["id"] == id).count() == 1;
        let in_config = opt_values.iter().any(|v| v["value"] == id);
        if in_modes && in_config {
            out.push(id.to_owned());
        }
    }
    out
}

pub(super) fn mode_selectable(response: &Value) -> bool {
    let Some(current) = mode(response) else {
        return false;
    };
    let modes = &response["modes"];
    let Some(available) = modes["availableModes"].as_array() else {
        return false;
    };
    modes["currentModeId"] == current
        && ["default", "plan"]
            .iter()
            .all(|id| available.iter().filter(|v| v["id"] == *id).count() == 1)
}
