use super::*;
use crate::codex_launch::STABLE_PROVIDER as PROVIDER;

fn event(payload: Value) -> Value {
    json!({"type":"event_msg","payload":payload})
}
fn settings(model: &str) -> Value {
    event(
        json!({"type":"thread_settings_applied","thread_id":"thread","thread_settings":{"model":model,"model_provider_id":PROVIDER}}),
    )
}
fn failed() -> Vec<Value> {
    vec![
        json!({"type":"session_meta","payload":{"id":"thread","model_provider":PROVIDER,"cli_version":"0.169.1","base_instructions":{"text":"base"}}}),
        event(json!({"type":"task_started","turn_id":"t"})),
        json!({"type":"turn_context","payload":{"turn_id":"t","model":"model"}}),
        settings("model"),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"request"}]}}),
        event(
            json!({"type":"item_completed","thread_id":"thread","turn_id":"t","item":{"type":"UserMessage","content":[{"type":"text","text":"request"}]}}),
        ),
        event(
            json!({"type":"task_complete","turn_id":"t","last_agent_message":null,"error":{"message":"limit","codex_error_info":"usage_limit_exceeded"}}),
        ),
    ]
}
fn log(rows: &[Value]) -> String {
    rows.iter()
        .cloned()
        .enumerate()
        .map(|(n, mut r)| {
            r["ordinal"] = json!(n);
            format!("{r}\n")
        })
        .collect()
}
fn check(rows: &[Value]) -> Option<u64> {
    verified_usage(
        log(rows).as_bytes(),
        false,
        "thread",
        "model",
        PROVIDER,
        false,
    )
}

#[test]
fn failed_first_turn_uses_full_text_and_allows_silent_resume() {
    let mut rows = failed();
    assert!(check(&rows).unwrap() >= log(&rows).len() as u64);
    rows.push(settings("next"));
    assert_eq!(check(&rows), None);
    assert!(
        verified_usage(
            log(&rows).as_bytes(),
            false,
            "thread",
            "next",
            PROVIDER,
            false
        )
        .is_some()
    );
}
#[test]
fn failed_replayed_count_is_not_current_usage() {
    let mut rows = failed();
    let count =
        event(json!({"type":"token_count","info":{"last_token_usage":{"total_tokens":54321}}}));
    let mut prior = failed();
    prior.pop();
    for row in &mut prior {
        if row["payload"]["turn_id"] == "t" {
            row["payload"]["turn_id"] = json!("prev");
        }
    }
    prior.push(json!({"type":"token_usage_record","payload":{"turn_id":"prev","thread_id":"thread","usage":{"total_tokens":54321}}}));
    prior.push(count.clone());
    prior.push(event(
        json!({"type":"task_complete","turn_id":"prev","last_agent_message":"answer"}),
    ));
    rows.remove(0);
    prior.extend(rows);
    prior.insert(prior.len() - 1, count);
    assert!(check(&prior).unwrap() >= 54321 + log(&prior).len() as u64);
    prior.last_mut().unwrap()["payload"]["error"] = Value::Null;
    assert_eq!(check(&prior), None);
}
#[test]
fn failed_incomplete_or_unpriced_history_never_reuses_counts() {
    let mut rows = failed();
    rows.insert(
        6,
        event(json!({"type":"token_count","info":{"last_token_usage":{"total_tokens":85}}})),
    );
    let text = log(&rows);
    assert_eq!(
        verified_usage(text.as_bytes(), true, "thread", "model", PROVIDER, false),
        None
    );
    assert_eq!(
        verified_usage(
            text.trim_end().as_bytes(),
            false,
            "thread",
            "model",
            PROVIDER,
            false
        ),
        None
    );
    for index in [0, 1, 2, 3, 4, 5, 7] {
        let mut bad = rows.clone();
        bad.remove(index);
        assert_eq!(check(&bad), None, "{index}");
    }
    for extra in [
        event(json!({"type":"context_compacted"})),
        event(json!({"type":"exec_approval_request"})),
        event(json!({"type":"turn_aborted"})),
        json!({"type":"compacted"}),
        json!({"type":"response_item","payload":{"type":"function_call"}}),
        json!({"type":"unknown"}),
    ] {
        for index in [2, 7, 8] {
            let mut bad = rows.clone();
            bad.insert(index, extra.clone());
            assert_eq!(check(&bad), None, "{extra}");
        }
    }
    for (path, value) in [
        ("/0/payload/id", "other"),
        ("/0/payload/model_provider", "other"),
        ("/2/payload/model", "other"),
        ("/4/payload/content/0/type", "input_image"),
        ("/5/payload/item/content/0/type", "image"),
        ("/7/payload/turn_id", "other"),
        (
            "/7/payload/error/codex_error_info",
            "context_window_exceeded",
        ),
    ] {
        let mut tree = Value::Array(rows.clone());
        *tree.pointer_mut(path).unwrap() = json!(value);
        assert_eq!(check(tree.as_array().unwrap()), None, "{path}");
    }
}

#[test]
fn failed_budget_rejects_gaps_and_no_longer_fits_long_history() {
    let mut rows = failed();
    let gap = log(&rows).replace("\"ordinal\":3", "\"ordinal\":8");
    assert_eq!(
        verified_usage(gap.as_bytes(), false, "thread", "model", PROVIDER, true),
        None
    );
    rows[0]["payload"]["base_instructions"]["text"] = json!("长".repeat(70_000));
    assert!(check(&rows).unwrap() > 258_400 * 4 / 5);
    rows.insert(
        6,
        event(json!({"type":"token_count","info":{"last_token_usage":{"total_tokens":u64::MAX}}})),
    );
    assert_eq!(check(&rows), None);
}

#[test]
fn failed_status_requires_evidence_even_when_a_normal_count_exists() {
    let mut rows = failed();
    rows[6]["payload"]["error"]["codex_error_info"] =
        json!({"response_too_many_failed_attempts":{"http_status_code":429}});
    let verify_error = |rows: &[Value]| {
        verified_usage(
            log(rows).as_bytes(),
            false,
            "thread",
            "model",
            PROVIDER,
            true,
        )
    };
    assert!(verify_error(&rows).is_some());
    rows[6] = event(json!({"type":"task_complete","turn_id":"t","last_agent_message":"answer"}));
    rows.insert(
        6,
        event(json!({"type":"token_count","info":{"last_token_usage":{"total_tokens":85}}})),
    );
    assert_eq!(verify_error(&rows), None);
    assert_eq!(check(&rows), Some(85));
}
