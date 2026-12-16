//! Conservative admission for an unanswered managed Codex turn. This is a
//! switch budget, not a token meter, and never authorizes sending a prompt.
use serde_json::Value;
use std::collections::HashSet;

fn text(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.trim().is_empty())
}

fn text_parts(parts: &Value, kind: &str) -> Option<String> {
    let mut body = String::new();
    for part in parts.as_array()? {
        if part["type"] != kind {
            return None;
        }
        body.push_str(part["text"].as_str()?);
    }
    (!body.is_empty()).then_some(body)
}

fn provider_failure(error: &Value) -> bool {
    let info = &error["codex_error_info"];
    text(&error["message"]).is_some()
        && (matches!(
            info.as_str(),
            Some(
                "usage_limit_exceeded"
                    | "internal_server_error"
                    | "server_overloaded"
                    | "unauthorized"
            )
        ) || matches!(
            info["response_too_many_failed_attempts"]["http_status_code"].as_u64(),
            Some(401 | 403 | 429 | 500..=599)
        ))
}

#[derive(Default)]
struct Turn {
    id: String,
    model: Option<String>,
    prompt: Option<String>,
    submitted: bool,
    answered: bool,
}

pub(super) fn budget(log: &[u8], id: &str, model: &str, provider: &str) -> Option<u64> {
    let mut active = None;
    let mut seen = HashSet::new();
    let mut setting = None;
    let mut failed = false;
    let mut peak = 0;
    for (index, line) in log.strip_suffix(b"\n")?.split(|b| *b == b'\n').enumerate() {
        let row: Value = serde_json::from_slice(line).ok()?;
        if row["ordinal"].as_u64()? != index as u64 {
            return None;
        }
        let p = &row["payload"];
        if p.get("thread_id").is_some_and(|t| t != id)
            || p.get("root_turn_id")
                .is_some_and(|root| *root != p["turn_id"])
        {
            return None;
        }
        let kind = (
            row["type"].as_str()?,
            p["type"].as_str().unwrap_or_default(),
        );
        if index == 0 {
            if kind != ("session_meta", "")
                || p["id"] != id
                || !super::compatible_version(p["cli_version"].as_str()?)
                || p["model_provider"] != provider
                || text(&p["base_instructions"]["text"]).is_none()
            {
                return None;
            }
            continue;
        }
        match kind {
            // A silent resume appends settings, not a new priced turn.
            ("event_msg", "thread_settings_applied") => {
                if p["thread_id"] != id || p["thread_settings"]["model_provider_id"] != provider {
                    return None;
                }
                setting = Some(text(&p["thread_settings"]["model"])?.to_owned());
                continue;
            }
            ("event_msg", "task_started") => {
                let turn_id = text(&p["turn_id"])?;
                if active.is_some() || !seen.insert(turn_id.to_owned()) {
                    return None;
                }
                active = Some(Turn {
                    id: turn_id.to_owned(),
                    ..Turn::default()
                });
                continue;
            }
            _ => {}
        }
        let turn = active.as_mut()?;
        if p.get("turn_id").is_some_and(|t| t != &turn.id)
            || p["internal_chat_message_metadata_passthrough"]
                .get("turn_id")
                .is_some_and(|t| t != &turn.id)
        {
            return None;
        }
        match kind {
            ("world_state", "") if p["state"].is_object() => (),
            ("turn_context", "") if p["turn_id"] == turn.id && turn.model.is_none() => {
                turn.model = Some(text(&p["model"])?.to_owned())
            }
            // Definitions only, never invocations or tool output.
            ("response_item", "additional_tools")
                if p["role"] == "developer" && !turn.submitted =>
            {
                for ns in p["tools"].as_array()? {
                    if ns["type"] != "namespace"
                        || !ns["tools"].as_array()?.iter().all(|tool| {
                            matches!(tool["type"].as_str(), Some("function" | "custom"))
                        })
                    {
                        return None;
                    }
                }
            }
            ("response_item", "message") => match p["role"].as_str()? {
                "developer" | "user" if !turn.submitted => {
                    let body = text_parts(&p["content"], "input_text")?;
                    if p["role"] == "user" {
                        turn.prompt = Some(body);
                    }
                }
                "assistant" if turn.submitted => {
                    text_parts(&p["content"], "output_text")?;
                    turn.answered = true;
                }
                _ => return None,
            },
            ("event_msg", "item_completed") if p["thread_id"] == id && p["turn_id"] == turn.id => {
                let item = &p["item"];
                match item["type"].as_str()? {
                    "UserMessage" if !turn.submitted && turn.model.is_some() => {
                        if turn.prompt.take()? != text_parts(&item["content"], "text")? {
                            return None;
                        }
                        turn.submitted = true;
                    }
                    "AgentMessage" if turn.submitted => {
                        text_parts(&item["content"], "Text")?;
                        turn.answered = true;
                    }
                    _ => return None,
                }
            }
            ("token_usage_record", "") if p["thread_id"] == id && p["turn_id"] == turn.id => {
                peak = peak.max(p["usage"]["total_tokens"].as_u64()?);
                turn.answered = true;
            }
            ("event_msg", "token_count") if !p["info"].is_null() => {
                peak = peak.max(p["info"]["last_token_usage"]["total_tokens"].as_u64()?)
            }
            ("event_msg", "token_count") if p.get("info") == Some(&Value::Null) => (),
            ("event_msg", "task_complete")
                if p["turn_id"] == turn.id && turn.submitted && turn.model == setting =>
            {
                failed = !p["error"].is_null();
                if failed
                    && (turn.answered
                        || p.get("last_agent_message") != Some(&Value::Null)
                        || !provider_failure(&p["error"]))
                {
                    return None;
                }
                if !failed && (!turn.answered || text(&p["last_agent_message"]).is_none()) {
                    return None;
                }
                active = None;
            }
            // Includes compaction, rollback, aborts, tool/approval events and unknown content.
            _ => return None,
        }
    }
    if active.is_some() || !failed || setting.as_deref() != Some(model) {
        return None;
    }
    // Charge a full unit per UTF-8 byte (including JSON framing, duplicate
    // messages and instructions), plus the largest observed context. Stock
    // 0.169.1 loopback resume added up to 23,568 request bytes over the log
    // for schemas and model changes; reserve at least 32 KiB for that delta.
    // The host still applies its independent 80% cap at both ends.
    (log.len() as u64).checked_add(peak.max(32 * 1024))
}
