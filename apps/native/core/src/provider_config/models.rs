use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{copy_present, copy_strings, copy_truthy, trim};
use crate::model_windows::known_context_window;

const MAX_MODELS: usize = 1500;
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const TOKEN_FIELDS: [&str; 3] = ["contextWindow", "maxContextWindow", "maxOutputTokens"];

pub(super) fn normalize_metadata(value: &Value) -> Option<Value> {
    let mut by_id = HashMap::<&str, Map<String, Value>>::new();
    for raw in value.as_array()? {
        // Filter before reducing metadata to the public whitelist, which drops type.
        if !super::is_chat_model(raw) {
            continue;
        }
        let Some(id) = model_text(&raw["id"]) else {
            continue;
        };
        let mut model = Map::new();
        model.insert("id".into(), json!(id));
        if let Some(name) = model_text(&raw["displayName"]) {
            model.insert("displayName".into(), json!(name));
        }
        if let Some(search) = raw["webSearch"].as_bool() {
            model.insert("webSearch".into(), json!(search));
        }
        for field in TOKEN_FIELDS {
            if let Some(count) = raw[field]
                .as_f64()
                .filter(|count| *count > 0.0 && *count <= MAX_SAFE_INTEGER && count.fract() == 0.0)
            {
                model.insert(field.into(), json!(count as u64));
            }
        }
        if let Some(efforts) = super::declared_efforts(raw) {
            model.insert("supportedEfforts".into(), json!(efforts));
        }
        if let Some(types) = super::thinking_types(raw) {
            model.insert("thinkingTypes".into(), json!(types));
        }
        let existing = by_id.entry(id).or_default();
        if existing.len() > 1 {
            for field in ["supportedEfforts", "thinkingTypes"] {
                if let Some(value) = model.remove(field) {
                    existing.entry(field).or_insert(value);
                }
            }
        }
        if existing.is_empty() || (existing.len() == 1 && model.len() > 1) {
            *existing = model;
        } else if known_context_window(id).is_some()
            && !existing.contains_key("contextWindow")
            && let Some(window) = model.remove("contextWindow")
        {
            existing.insert("contextWindow".into(), window);
        }
    }
    let mut models: Vec<_> = by_id.into_iter().collect();
    models.sort_by(|(left, _), (right, _)| left.encode_utf16().cmp(right.encode_utf16()));
    Some(Value::Array(
        models
            .into_iter()
            .take(MAX_MODELS)
            .map(|(id, mut model)| {
                if !model.contains_key("contextWindow")
                    && let Some(window) = known_context_window(id)
                {
                    model.insert("contextWindow".into(), json!(window));
                }
                Value::Object(model)
            })
            .collect(),
    ))
}

fn model_text(value: &Value) -> Option<&str> {
    let text = value.as_str()?;
    (!trim(text).is_empty()
        && text.encode_utf16().count() <= 240
        && !text.chars().any(char::is_control))
    .then_some(text)
}

pub(super) fn subscription_model(input: &Value) -> Value {
    let mut model = Map::new();
    copy_present(&mut model, input, &["id"]);
    copy_truthy(
        &mut model,
        input,
        &[
            "displayName",
            "ownedBy",
            "contextWindow",
            "maxContextWindow",
            "supportedEfforts",
            "maxOutputTokens",
        ],
    );
    Value::Object(model)
}

pub(super) fn public_subscription_model(input: &Value) -> Value {
    let mut model = Map::new();
    copy_strings(
        &mut model,
        input,
        &["id", "displayName", "ownedBy", "resolvedModel"],
    );
    for field in TOKEN_FIELDS {
        if input[field].is_number() {
            model.insert(field.into(), input[field].clone());
        }
    }
    if let Some(efforts) = input["supportedEfforts"].as_array() {
        model.insert(
            "supportedEfforts".into(),
            json!(efforts.iter().filter_map(Value::as_str).collect::<Vec<_>>()),
        );
    }
    Value::Object(model)
}
