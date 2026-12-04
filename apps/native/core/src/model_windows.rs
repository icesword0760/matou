use serde_json::Value;

pub fn without_context_suffix(model: &str) -> &str {
    model
        .split_at_checked(model.len().saturating_sub(4))
        .filter(|(_, suffix)| suffix.eq_ignore_ascii_case("[1m]"))
        .map_or(model, |(base, _)| base)
}

/// MiniMax's Anthropic-compatible docs list 1M for M4, M3.1-Flash, and M3.
/// https://platform.minimax.io/docs/api-reference/text-anthropic-api
/// The official M2.7 model configuration lists 204,800 positions.
/// https://huggingface.co/MiniMaxAI/MiniMax-M2.7/blob/main/config.json
pub fn known_context_window(model: &str) -> Option<u64> {
    let prefix = without_context_suffix(model.trim()).get(..10)?;
    if prefix.eq_ignore_ascii_case("MiniMax-M4") || prefix.eq_ignore_ascii_case("MiniMax-M3") {
        Some(1_000_000)
    } else if prefix.eq_ignore_ascii_case("MiniMax-M2") {
        Some(204_800)
    } else {
        None
    }
}

/// Keep exact catalog IDs authoritative, including an explicitly listed suffix.
pub fn catalog_model_metadata<'a>(models: &'a [Value], model: &str) -> Option<&'a Value> {
    let find = |id| models.iter().find(|item| item["id"].as_str() == Some(id));
    find(model).or_else(|| {
        let base = without_context_suffix(model);
        (base != model && known_context_window(base).is_some())
            .then(|| find(base))
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::known_context_window;

    #[test]
    fn recognizes_minimax_model_families_and_context_suffixes() {
        for (model, expected) in [
            ("MiniMax-M4[1M]", Some(1_000_000)),
            ("MiniMax-M3", Some(1_000_000)),
            ("minimax-m3[1m]", Some(1_000_000)),
            ("MiniMax-M3.1-Flash[1M]", Some(1_000_000)),
            ("MiniMax-M2.7", Some(204_800)),
            ("MiniMax-M2.5-highspeed", Some(204_800)),
            ("MiniMax-M2", Some(204_800)),
            ("MiniMax-Text-01", None),
            ("deepseek-flash", None),
        ] {
            assert_eq!(known_context_window(model), expected, "{model}");
        }
    }
}
