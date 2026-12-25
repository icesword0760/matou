//! A read-only projection of the verified thread/resume reply. Never retain
//! native objects, tool arguments, paths, credentials or external URLs.
use super::{HistoryGapKind as Gap, HistoryItemKind as Kind, HistoryRow, replay::ROW_BYTES};
use super::projection::{
    MAX_DIALOGUE_ROWS, MAX_PROJECTION_BYTES, MAX_TOTAL_ROWS, Photos, Projection, clip, internal,
};
use serde_json::{Value, json};

/// Only the exact final item of a completed native turn is eligible. An
/// earlier answer must never stand in for an interrupted or clipped reply.
fn final_reply(turns: &[Value], rows: &[HistoryRow]) -> Option<String> {
    let turn = turns.last()?;
    let items = turn["items"].as_array()?;
    let item = items.last()?;
    let row = rows.last()?;
    let text = item["text"].as_str()?;
    (turn["status"] == "completed" && matches!(item["type"].as_str(), Some("agentMessage" | "plan"))
        && matches!(item["phase"].as_str(), None | Some("final_answer"))
        && row.kind == Kind::Assistant && row.payload == text && !text.trim().is_empty()
        && row.id == format!("resume:{}:{}", turns.len() - 1, items.len() - 1))
        .then(|| row.id.clone())
}

pub(super) fn project(turns: &Value) -> Projection {
    let Some(turns) = turns.as_array() else {
        return Projection { checkpoints: Default::default(), rows: vec![], gap: Some(Gap::MissingTranscript), final_reply: None, images: vec![] };
    };
    let mut checkpoints = std::collections::HashMap::new();
    let mut photos = Photos::new();
    let mut rows = Vec::new();
    let mut dialogue_rows = 0usize;
    let mut gap = None;
    let mut bytes = 0;
    let mut remaining = 32_768usize;
    // Prefer the newest rows even when a large thread exceeds the cache.
    'turns: for (turn_index, turn) in turns.iter().enumerate().rev() {
        if remaining == 0 {
            gap = Some(Gap::TruncatedBackfill);
            break;
        }
        remaining -= 1;
        let Some(items) = turn["items"].as_array().filter(|items| !items.is_empty()) else {
            gap = Some(Gap::TruncatedBackfill);
            continue;
        };
        if !matches!(
            turn["status"].as_str(),
            Some("completed" | "failed" | "interrupted")
        ) {
            gap = Some(Gap::TruncatedBackfill);
            continue;
        }
        // Review boundaries are status markers. The native assistant text
        // after an interrupted review is a retry instruction, not a report.
        let mut final_message = false;
        for (index, item) in items.iter().enumerate().rev() {
            if remaining == 0 || dialogue_rows >= MAX_DIALOGUE_ROWS || rows.len() >= MAX_TOTAL_ROWS {
                gap = Some(Gap::TruncatedBackfill);
                break 'turns;
            }
            remaining -= 1;
            // Private reasoning is never a conversation row. Count it against
            // the scan budget, but not as a missing user-visible message.
            if item["type"] == "reasoning" || item["type"] == "enteredReviewMode" {
                continue;
            }
            let stopped_review = turn["status"] != "completed";
            if item["type"] == "agentMessage" && stopped_review && index > 0
                && items[index - 1]["type"] == "exitedReviewMode" {
                continue;
            }
            let is_commentary =
                item["type"] == "agentMessage" && item["phase"] == "commentary";
            let id = if is_commentary {
                format!("resume:{turn_index}:{index}:commentary")
            } else {
                format!("resume:{turn_index}:{index}")
            };
            let record = if item["type"] == "contextCompaction" {
                if turn["status"] != "completed" { continue; }
                Some((Kind::Compaction, json!("对话已压缩")))
            } else if item["type"] == "exitedReviewMode" {
                if stopped_review {
                    let status = if turn["status"] == "interrupted" { "Cancelled" } else { "Failed" };
                    Some((Kind::ToolResult, json!({"name":"review","status":status})))
                } else if final_message {
                    continue;
                } else {
                    item["review"].as_str().filter(|s| super::visible_text(s))
                        .map(|s| (Kind::Assistant, Value::String(clip(s, ROW_BYTES, &mut gap).to_owned())))
                }
            } else {
                visible(item, &mut gap, &id, &mut photos)
            };
            let Some((kind, mut payload)) = record else {
                gap.get_or_insert(Gap::TruncatedBackfill);
                continue;
            };
            if !final_message
                && !is_commentary
                && kind == Kind::Assistant
                && turn["status"] == "completed"
                && let Some(native) = turn["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256)
            {
                checkpoints.insert(id.clone(), native.to_owned());
            }
            final_message |= kind == Kind::Assistant && !is_commentary;
            if kind == Kind::ToolResult && item["type"] != "exitedReviewMode" {
                payload["turnIndex"] = json!(turn_index);
            }
            let row = HistoryRow {
                // The turn clock is in seconds. Do not use it for later
                // steering messages or for an assistant's response.
                timestamp_ms: if index == 0 && kind == Kind::User {
                    turn["startedAt"].as_u64().filter(|s| (1_000_000_000..253_402_300_800).contains(s))
                        .map(|seconds| seconds * 1000)
                } else { None },
                id,
                kind,
                payload,
            };
            bytes += serde_json::to_vec(&row).map_or(MAX_PROJECTION_BYTES + 1, |data| data.len());
            if bytes > MAX_PROJECTION_BYTES {
                gap = Some(Gap::TruncatedBackfill);
                break 'turns;
            }
            if !matches!(row.kind, Kind::ToolUse | Kind::ToolResult) {
                dialogue_rows += 1;
            }
            rows.push(row);
        }
    }
    rows.reverse();
    if gap.is_some() {
        for row in &mut rows {
            if matches!(row.kind, Kind::ToolUse | Kind::ToolResult) && row.payload.is_object() {
                row.payload["seamChecked"] = Value::Bool(true);
            }
        }
    }
    let final_reply = final_reply(turns, &rows);
    Projection { rows, gap, images: photos.items, final_reply, checkpoints }
}

fn visible(item: &Value, gap: &mut Option<Gap>, row: &str, photos: &mut Photos) -> Option<(Kind, Value)> {
    match item["type"].as_str()? {
        "userMessage" => {
            let parts = item["content"].as_array()?;
            let inline = parts.iter().take(128).any(super::super::codex::is_image);
            let mut text = String::new();
            for (i, part) in parts.iter().take(128).enumerate() {
                let value = if super::super::codex::is_image(part) {
                    if text.len() + "[图片]".len() <= ROW_BYTES && part["type"] == "image"
                        && let Some((mime, data)) = part["url"].as_str()
                            .and_then(|s| s.strip_prefix("data:"))
                            .and_then(|s| s.split_once(";base64,"))
                    {
                        photos.capture(mime, data, row, text.len());
                    }
                    "[图片]"
                } else if let Some(s) = part["text"].as_str().filter(|_| part["type"] == "text") {
                    s
                } else {
                    gap.get_or_insert(Gap::TruncatedBackfill);
                    continue;
                };
                let value = clip(value, ROW_BYTES, gap);
                if !(super::visible_text(value) || (inline && value.trim().is_empty())) || internal(value) {
                    gap.get_or_insert(Gap::TruncatedBackfill);
                    continue;
                }
                if !inline && !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(clip(value, ROW_BYTES - text.len(), gap));
                if text.len() == ROW_BYTES {
                    if i + 1 < parts.len() {
                        gap.get_or_insert(Gap::TruncatedBackfill);
                    }
                    break;
                }
            }
            if parts.len() > 128 {
                gap.get_or_insert(Gap::TruncatedBackfill);
            }
            if let Some(pairs) = super::super::codex::async_questions::history_reply(&text)
                && pairs.iter().all(|pair| std::iter::once(pair.prompt.as_str())
                    .chain(pair.answer.as_deref()).all(|s| super::visible_text(s) && !internal(s)))
            {
                return Some((Kind::User, json!({"questionReply": pairs})));
            }
            (!text.is_empty()).then_some((Kind::User, Value::String(text)))
        }
        "agentMessage" | "plan" => {
            let text = clip(item["text"].as_str()?, ROW_BYTES, gap);
            super::visible_text(text).then(|| (Kind::Assistant, Value::String(text.to_owned())))
        }
        name @ ("commandExecution" | "fileChange" | "mcpToolCall" | "dynamicToolCall") => {
            // Only explicit terminal evidence. Raw output can include file bodies.
            let exit = (name == "commandExecution")
                .then(|| item["exitCode"].as_i64())
                .flatten();
            let (status, label) = match item["status"].as_str() {
                Some("declined" | "interrupted" | "cancelled") => ("Cancelled", "已取消"),
                Some("failed") => ("Failed", "失败"),
                Some("completed") if exit.is_some_and(|code| code != 0) => ("Failed", "失败"),
                Some("completed") => ("Succeeded", "成功"),
                _ => return None,
            };
            let content = exit.map_or_else(
                || label.to_owned(),
                |code| format!("{label}，退出码 {code}"),
            );
            Some((
                Kind::ToolResult,
                json!({"name":name,"status":status,"content":content,"exitCode":exit}),
            ))
        }
        _ => None,
    }
}
