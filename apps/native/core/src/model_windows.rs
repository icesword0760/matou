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
///
/// The Kimi model list documents 1M for K3 and K3.1 Pro. The Claude Code
/// guide configures K3 as `kimi-k3[1m]`.
/// https://platform.kimi.com/docs/models
/// https://platform.kimi.com/docs/guide/claude-code-kimi
/// GLM's model overview documents 1M for 5.3 and 5.3-Flash. Coding Plan's
/// model-switch guide documents 1M for 5.4 and the `[1m]` switch. Its earlier
/// Claude Code example used `glm-5.2[1m]` with a 1,000,000-token compaction window.
/// https://docs.bigmodel.cn/cn/guide/start/model-overview
/// https://docs.bigmodel.cn/cn/coding-plan/latest-model
/// https://docs.bigmodel.cn/cn/guide/develop/claude
/// The K2.7 Code limit is a conservative third-party value. Kimi's model
/// list doesn't specify a window for this legacy model.
/// https://pi.dev/models/moonshotai-cn/kimi-k2-7-code
pub fn known_context_window(model: &str) -> Option<u64> {
    let model = model.trim();
    let base = without_context_suffix(model);
    let starts_with = |prefix: &str| {
        base.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    if starts_with("MiniMax-M4") || starts_with("MiniMax-M3") {
        return Some(1_000_000);
    }
    if starts_with("MiniMax-M2") {
        return Some(204_800);
    }
    if starts_with("kimi-k2.7-code") {
        return Some(262_144);
    }
    (base != model
        && ["kimi-k3", "glm-5.4", "glm-5.3", "glm-5.2"]
            .into_iter()
            .any(starts_with))
    .then_some(1_000_000)
}

/// Keep exact catalog IDs authoritative, including an explicitly listed suffix.
pub fn catalog_model_metadata<'a>(models: &'a [Value], model: &str) -> Option<&'a Value> {
    let find = |id| models.iter().find(|item| item["id"].as_str() == Some(id));
    find(model).or_else(|| {
        let base = without_context_suffix(model);
        (base != model && known_context_window(model).is_some())
            .then(|| find(base))
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::{catalog_model_metadata, known_context_window};
    use serde_json::json;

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

    #[test]
    fn kimi_and_glm_long_windows_require_the_context_suffix() {
        for model in [
            "kimi-k3[1M]",
            "kimi-k3.1-pro[1m]",
            "glm-5.4[1M]",
            "glm-5.3[1m]",
            "glm-5.2[1M]",
            "glm-5.3-flash[1M]",
        ] {
            assert_eq!(known_context_window(model), Some(1_000_000), "{model}");
        }
        for model in ["kimi-k2.7-code", "kimi-k2.7-code-highspeed[1M]"] {
            assert_eq!(known_context_window(model), Some(262_144), "{model}");
        }
        for model in [
            "kimi-k3",
            "kimi-k3.1-pro",
            "glm-5.4",
            "glm-5.3-flash",
            "glm-5.2",
            "glm-5.1",
            "glm-5.1[1M]",
            "glm-4.7",
            "kimi-k2.6",
        ] {
            assert_eq!(known_context_window(model), None, "{model}");
        }
    }

    #[test]
    fn kimi_and_glm_catalog_matches_prioritize_exact_rows_and_only_fall_back_to_base() {
        let rows = [
            json!({"id": "kimi-k3", "contextWindow": 900_000}),
            json!({"id": "kimi-k3[1m]", "contextWindow": 975_000}),
            json!({"id": "glm-5.4[1m]"}),
        ];
        assert_eq!(catalog_model_metadata(&rows, "kimi-k3[1m]"), Some(&rows[1]));
        assert_eq!(
            catalog_model_metadata(&rows[..1], "kimi-k3[1M]"),
            Some(&rows[0]),
        );
        assert_eq!(catalog_model_metadata(&rows, "glm-5.4"), None);
    }
}
