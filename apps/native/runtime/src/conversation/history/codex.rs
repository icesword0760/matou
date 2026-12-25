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
    let base = format!("resume:{}:{}", turns.len() - 1, items.len() - 1);
    (turn["status"] == "completed" && matches!(item["type"].as_str(), Some("agentMessage" | "plan"))
        && matches!(item["phase"].as_str(), None | Some("final_answer"))
        && item["delivery"] != "async"
        && row.kind == Kind::Assistant && row.payload == text && !text.trim().is_empty()
        && (row.id == base || row.id == format!("{base}:final")))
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
        let valid_sec = |v: &Value| {
            v.as_u64()
                .filter(|s| (1_000_000_000..253_402_300_800).contains(s))
                .map(|seconds| seconds * 1000)
        };
        let turn_start_ms = valid_sec(&turn["startedAt"]);
        let turn_end_ms = turn_start_ms
            .and_then(|start| {
                turn["durationMs"]
                    .as_u64()
                    .filter(|&d| d <= 12 * 3600 * 1_000)
                    .and_then(|d| start.checked_add(d))
                    .or_else(|| valid_sec(&turn["completedAt"]).filter(|&end| end >= start))
            })
            .or_else(|| valid_sec(&turn["completedAt"]));
        let turn_interrupted = turn["status"] == "interrupted";
        let mut stamped_turn_end = false;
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
            let is_async = item["type"] == "agentMessage" && item["delivery"] == "async";
            let is_commentary =
                item["type"] == "agentMessage" && item["phase"] == "commentary";
            let is_final_phase =
                item["type"] == "agentMessage" && item["phase"] == "final_answer";
            let id = if is_async {
                format!("resume:{turn_index}:{index}:async")
            } else if is_commentary {
                format!("resume:{turn_index}:{index}:commentary")
            } else if is_final_phase {
                format!("resume:{turn_index}:{index}:final")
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
                && !is_async
                && kind == Kind::Assistant
                && turn["status"] == "completed"
                && let Some(native) = turn["id"].as_str().filter(|s| !s.is_empty() && s.len() <= 256)
            {
                checkpoints.insert(id.clone(), native.to_owned());
            }
            final_message |= kind == Kind::Assistant && !is_commentary && !is_async;
            if kind == Kind::ToolResult && item["type"] != "exitedReviewMode" {
                payload["turnIndex"] = json!(turn_index);
                if turn_interrupted {
                    payload["turnInterrupted"] = Value::Bool(true);
                }
            }
            let timestamp_ms = if index == 0 && kind == Kind::User {
                turn_start_ms
            } else if !stamped_turn_end && kind != Kind::User {
                stamped_turn_end = true;
                turn_end_ms
            } else {
                None
            };
            let row = HistoryRow {
                timestamp_ms,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_projection_stamps_turn_duration_and_assistant_phases() {
        let turns = json!([
            {
                "id": "turn-review",
                "status": "completed",
                "startedAt": 1_797_406_201u64,
                "completedAt": 1_797_406_523u64,
                "durationMs": 322_434u64,
                "items": [
                    {
                        "type": "userMessage",
                        "content": [{"type": "text", "text": "请独立复核当前结论"}]
                    },
                    {
                        "type": "agentMessage",
                        "phase": "commentary",
                        "text": "我会先独立复核源码和公开资料，只做审阅，不改代码。"
                    },
                    {
                        "type": "commandExecution",
                        "status": "completed",
                        "exitCode": 0
                    },
                    {
                        "type": "agentMessage",
                        "delivery": "async",
                        "text": "后台任务完成回调摘要"
                    },
                    {
                        "type": "agentMessage",
                        "phase": "final_answer",
                        "text": "已经完成独立复核：\n\n| 模块 | 结果 |\n| --- | --- |\n| 控制通道 | 通过 |"
                    }
                ]
            }
        ]);

        let projected = project(&turns);
        assert!(projected.gap.is_none());
        assert_eq!(projected.rows.len(), 5);
        assert_eq!(projected.rows[0].id, "resume:0:0");
        assert_eq!(projected.rows[0].timestamp_ms, Some(1_797_406_201_000));
        assert_eq!(projected.rows[1].id, "resume:0:1:commentary");
        assert_eq!(projected.rows[2].id, "resume:0:2");
        assert_eq!(projected.rows[3].id, "resume:0:3:async");
        assert_eq!(projected.rows[4].id, "resume:0:4:final");
        assert_eq!(
            projected.rows[4].timestamp_ms,
            Some(1_797_406_201_000 + 322_434)
        );
        assert_eq!(projected.final_reply.as_deref(), Some("resume:0:4:final"));
        assert_eq!(
            projected.checkpoints.get("resume:0:4:final").map(String::as_str),
            Some("turn-review")
        );
        assert!(!projected.checkpoints.contains_key("resume:0:1:commentary"));
        assert!(!projected.checkpoints.contains_key("resume:0:3:async"));
    }
}
