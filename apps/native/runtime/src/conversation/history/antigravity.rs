//! ACP session/resume does not send the earlier messages. Restore only
//! displayable records from the same catalog used by the full history panel.
use super::{
    HistoryGapKind as Gap, HistoryItemKind as Kind, HistoryRow,
    projection::{
        MAX_DIALOGUE_ROWS, MAX_PROJECTION_BYTES, MAX_TOTAL_ROWS, Photos, Projection, ReplayImage,
        clip, internal, read_tail, recent_records,
    },
    replay::ROW_BYTES,
    visible_text,
};
use crate::antigravity_catalog::{Catalog, uploaded_image, user_request};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{borrow::Cow, path::Path};

pub(super) fn project(root: &Path, cwd: &Path, session: &str) -> Result<Projection, Gap> {
    let file = Catalog::new(root)
        .resume_file(cwd, session)
        .ok_or_else(|| {
            if unwritten(root, session) { Gap::MissingTranscript } else { Gap::UnreadableTranscript }
        })?;
    let (bytes, start) = read_tail(file)?;
    let uploads = root.join("brain").join(session).join(".user_uploaded");
    Ok(project_tail(&bytes, start, &uploads))
}

// A newly allocated session has its own directory before it has a
// .system_generated journal. Unreadable or redirected paths are not empty.
fn unwritten(root: &Path, session: &str) -> bool {
    if !crate::antigravity_launch::valid_conversation_id(session) { return false; }
    let Ok(root) = root.canonicalize() else { return false };
    let directory = root.join("brain").join(session);
    directory.is_dir() && directory.canonicalize().is_ok_and(|p| p == directory)
        && std::fs::symlink_metadata(directory.join(".system_generated"))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

// The CLI flattens user text and reference blocks into a single request.
// Only strip complete path literals written by composer. Keep all other
// context filters in force, including for the remaining text.
fn user_text(content: &str) -> Option<Cow<'_, str>> {
    const TAG: &str = "仅引用路径：";
    let mut rest = user_request(content)?;
    if !rest.contains(TAG) {
        return Some(Cow::Borrowed(rest));
    }
    let mut text = String::new();
    while let Some((before, literal)) = rest.split_once(TAG) {
        if !literal.starts_with('"') {
            return None;
        }
        let mut values = serde_json::Deserializer::from_str(literal).into_iter::<String>();
        let path = values.next()?.ok()?;
        rest = &literal[values.byte_offset()..];
        if !Path::new(&path).is_absolute()
            || path.chars().any(char::is_control)
            || !(rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with(TAG))
        {
            return None;
        }
        text.push_str(before);
        text.push_str("[路径引用]");
    }
    text.push_str(rest);
    Some(Cow::Owned(text))
}

fn project_tail(bytes: &[u8], start: u64, uploads: &Path) -> Projection {
    let mut gap = (start != 0).then_some(Gap::TruncatedBackfill);
    let mut rows = Vec::new();
    let mut dialogue_rows = 0usize;
    let mut size = 0;
    let mut final_reply = None;
    let mut latest = true;
    let mut photos = Photos::new();
    let mut attempts = 0;
    // Journals are read newest first. Only consume the command adjacent
    // to this checkpoint, allowing native resume metadata in between.
    let mut before_checkpoint = None;
    let mut planner_index = None;
    let mut answered = false;
    // Neither system metadata nor a failed API attempt answers a prompt.
    // Never attach a later turn's reply to this input, even
    // if the user explicitly retries the exact same text.
    let mut no_reply = true;
    let mut pending_gap = false;
    'records: for record in recent_records(bytes, start) {
        let (at, record) = match record {
            Ok(record) => record,
            Err(error) => {
                no_reply = false;
                before_checkpoint = None;
                planner_index = None;
                gap.get_or_insert(error);
                pending_gap = true;
                latest = false;
                continue;
            }
        };
        let is_latest = std::mem::take(&mut latest);
        let index = record["step_index"].as_u64();
        let preceding = before_checkpoint.take().is_some_and(|i| Some(i) == index);
        let newer_planner = planner_index.take();
        if record["type"] == "PLANNER_RESPONSE" && record["source"] == "MODEL" && record["status"] == "DONE" {
            planner_index = index;
        }
        if record["source"] == "SYSTEM" && record["status"] == "DONE" {
            if record["type"] == "CHECKPOINT" {
                no_reply = false;
                if dialogue_rows >= MAX_DIALOGUE_ROWS
                    || rows.len() >= MAX_TOTAL_ROWS
                    || size + 128 > MAX_PROJECTION_BYTES
                {
                    gap = Some(Gap::TruncatedBackfill);
                    break;
                }
                dialogue_rows += 1;
                before_checkpoint = index.and_then(|i| i.checked_sub(1));
                answered = newer_planner.is_some_and(|i| i.checked_sub(1) == index);
                rows.push(HistoryRow {
                    timestamp_ms: None,
                    id: format!("history:{at}"),
                    kind: Kind::Compaction,
                    payload: json!("对话已压缩"),
                });
                size += 128;
                continue;
            }
            if preceding && record["type"] == "SYSTEM_MESSAGE" {
                before_checkpoint = index.and_then(|i| i.checked_sub(1));
                continue;
            }
        }
        let user = match (record["type"].as_str(), record["source"].as_str()) {
            (Some("USER_INPUT"), Some("USER_EXPLICIT")) => true,
            (Some("PLANNER_RESPONSE"), Some("MODEL")) => false,
            (Some("SYSTEM_MESSAGE"), Some("SYSTEM")) => continue,
            (Some("ERROR_MESSAGE"), Some("SYSTEM")) if record["status"] == "DONE" => continue,
            _ => {
                no_reply = false;
                continue;
            }
        };
        let missing_reply = user && no_reply && !preceding && index.is_some()
            && record["status"] == "DONE";
        no_reply = user;
        let tools = record["tool_calls"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        // For model calls the journal's DONE applies to the model step, not
        // the result of the tool. Never turn it into a green success badge.
        if !user {
            for (n, call) in tools.iter().enumerate().rev() {
                let Some(name) = call["name"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128)
                else {
                    continue;
                };
                if rows.len() >= MAX_TOTAL_ROWS || size + 1024 > MAX_PROJECTION_BYTES {
                    gap = Some(Gap::TruncatedBackfill);
                    break 'records;
                }
                let mut payload = json!({"name":name});
                if pending_gap {
                    if let Some(newer) = rows.last_mut().filter(|r| {
                        matches!(r.kind, Kind::ToolUse | Kind::ToolResult) && r.payload.is_object()
                    }) {
                        newer.payload["gapBefore"] = Value::Bool(true);
                    }
                    payload["gapAfter"] = Value::Bool(true);
                    pending_gap = false;
                }
                rows.push(HistoryRow {
                    timestamp_ms: super::journal_time_ms(&record["created_at"])
                        .or_else(|| super::journal_time_ms(&record["timestamp"])),
                    id: format!("history:{at}:{n}"),
                    kind: Kind::ToolUse,
                    payload,
                });
                size += 1024;
            }
        }
        let media = record["media"].as_array().filter(|_| user);
        let content = record["content"].as_str().unwrap_or_default();
        let mut text = if user {
            user_text(content).unwrap_or_default()
        } else {
            Cow::Borrowed(content)
        };
        let id = format!("history:{at}");
        if let Some(media) = media {
            // The CLI flattens attachments into a separate list. Do not infer
            // offsets from paths or literal image markers in the user's text.
            for item in media.iter().take(crate::protocol::DesktopImage::MAX_COUNT) {
                let (Some(mime), Some(uri)) = (item["mime_type"].as_str(), item["uri"].as_str()) else {
                    continue;
                };
                if !mime.starts_with("image/") { continue; }
                let offset = text.len();
                text.to_mut().push_str("[图片]");
                if attempts < ReplayImage::MAX_COUNT && offset + "[图片]".len() <= ROW_BYTES {
                    attempts += 1;
                    if let Some(bytes) = uploaded_image(uploads, uri, mime) {
                        photos.capture(mime, &STANDARD.encode(bytes), &id, offset);
                    }
                }
            }
        }
        let mut text = text.as_ref();
        let mut follow_up = false;
        if preceding && user && media.is_none() && record["status"] == "DONE" {
            if text == "/compact" { continue; }
            if let Some(task) = text.strip_prefix("/compact ").filter(|s| crate::protocol::valid_compact_task(s)) {
                if !answered {
                    // The checkpoint itself contains the task, even when
                    // the provider rejected it. Do not export a sent bubble.
                    if let Some(marker) = rows.last_mut() {
                        marker.payload = json!({"unconfirmedTask":true});
                    }
                    continue;
                }
                text = task;
                follow_up = true;
            }
        }
        if !visible_text(text) || internal(text) {
            continue;
        }
        let mut clipped = None;
        let text = clip(text, ROW_BYTES, &mut clipped);
        if clipped.is_some() {
            gap = clipped;
        }
        let row_id = if !user && (!tools.is_empty() || record["status"] != "DONE") {
            format!("{id}:mid")
        } else {
            id
        };
        let row = HistoryRow {
            timestamp_ms: super::journal_time_ms(&record["created_at"])
                .or_else(|| super::journal_time_ms(&record["timestamp"])),
            id: row_id,
            kind: if user { Kind::User } else { Kind::Assistant },
            payload: if missing_reply && content.starts_with("<USER_REQUEST>") {
                json!({"content": text, "noRecordedReply": true})
            } else {
                Value::String(text.to_owned())
            },
        };
        size += serde_json::to_vec(&row).map_or(MAX_PROJECTION_BYTES + 1, |v| v.len());
        if dialogue_rows >= MAX_DIALOGUE_ROWS
            || rows.len() >= MAX_TOTAL_ROWS
            || size > MAX_PROJECTION_BYTES
        {
            gap = Some(Gap::TruncatedBackfill);
            break;
        }
        dialogue_rows += 1;
        if is_latest && !user && tools.is_empty() && clipped.is_none() && record["status"] == "DONE"
        {
            final_reply = Some(row.id.clone());
        }
        if pending_gap {
            if let Some(newer) = rows.last_mut().filter(|r| {
                matches!(r.kind, Kind::ToolUse | Kind::ToolResult) && r.payload.is_object()
            }) {
                newer.payload["gapBefore"] = Value::Bool(true);
            }
            pending_gap = false;
        }
        rows.push(row);
        if follow_up {
            // Preserve the visible order: checkpoint, new task, answer.
            let n = rows.len();
            rows.swap(n - 2, n - 1);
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
    Projection {
        rows,
        checkpoints: Default::default(),
        gap,
        final_reply,
        images: photos.items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_existing_unwritten_session_is_eligible_for_an_empty_replay() {
        let root = tempfile::tempdir().unwrap();
        let id = "b5737b26-43a0-4aa5-8cea-60fb3e77a990";
        assert!(!unwritten(root.path(), id));
        let directory = root.path().join("brain").join(id);
        std::fs::create_dir_all(&directory).unwrap();
        assert!(unwritten(root.path(), id));
        std::fs::create_dir(directory.join(".system_generated")).unwrap();
        assert!(!unwritten(root.path(), id));
    }

    #[test]
    fn replay_distinguishes_an_unanswered_input_from_an_identical_retry() {
        let mut bytes = Vec::new();
        let input = "<USER_REQUEST>\nhello\n</USER_REQUEST>";
        for (index, kind, source, content) in [
            (5, "USER_INPUT", "USER_EXPLICIT", input),
            (6, "SYSTEM_MESSAGE", "SYSTEM", "private"),
            (7, "ERROR_MESSAGE", "SYSTEM", "private failure"),
            (8, "USER_INPUT", "USER_EXPLICIT", input),
            (9, "ERROR_MESSAGE", "SYSTEM", "private transient error"),
            (10, "PLANNER_RESPONSE", "MODEL", "OK"),
        ] {
            let record = json!({"step_index": index, "type": kind, "source": source,
                "status": "DONE", "content": content});
            bytes.extend_from_slice(record.to_string().as_bytes());
            bytes.push(b'\n');
            if matches!(index, 6 | 7) {
                let page = project_tail(&bytes, 0, Path::new(""));
                assert_eq!(page.rows[0].payload, json!({"content":"hello","noRecordedReply":true}));
                assert!(page.final_reply.is_none());
            }
        }
        let page = project_tail(&bytes, 0, Path::new(""));
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.rows[0].payload["noRecordedReply"], true);
        assert_eq!(page.rows[1].payload, "hello");
        assert_eq!(page.final_reply.as_ref(), Some(&page.rows[2].id));
    }

    #[test]
    fn replay_keeps_literal_commands_and_splits_only_verified_compaction() {
        let mut bytes = Vec::new();
        for (index, (kind, source, content)) in [
            ("USER_INPUT", "USER_EXPLICIT", "/compact"),
            ("PLANNER_RESPONSE", "MODEL", "literal"),
            ("USER_INPUT", "USER_EXPLICIT", "/compact"),
            ("SYSTEM_MESSAGE", "SYSTEM", "private metadata"),
            ("CHECKPOINT", "SYSTEM", "private summary"),
            ("USER_INPUT", "USER_EXPLICIT", "/compact 下一项"),
            ("CHECKPOINT", "SYSTEM", "private summary"),
            ("PLANNER_RESPONSE", "MODEL", "done"),
        ].into_iter().enumerate() {
            serde_json::to_writer(&mut bytes, &json!({"step_index": index, "type":kind, "source":source,
                "status":"DONE","content":content})).unwrap();
            bytes.push(b'\n');
        }
        let view = project_tail(&bytes, 0, Path::new(""));
        assert_eq!(view.rows.iter().map(|r| r.payload.as_str().unwrap()).collect::<Vec<_>>(),
            ["/compact", "literal", "对话已压缩", "对话已压缩", "下一项", "done"]);
        assert_eq!(view.rows[3].kind, Kind::Compaction);
        assert_eq!(view.rows[4].kind, Kind::User);
        assert_eq!(view.final_reply.as_ref(), Some(&view.rows[5].id));
        let pos = bytes[..bytes.len() - 1].iter().rposition(|&b| b == b'\n').unwrap();
        let interrupted = project_tail(&bytes[..=pos], 0, Path::new(""));
        assert_eq!(interrupted.rows.last().unwrap().payload, json!({"unconfirmedTask": true}));
        assert!(interrupted.final_reply.is_none());
        assert!(!interrupted.rows.iter().any(|r| r.payload == "下一项"));
    }

    #[test]
    fn only_explicit_same_session_uploads_are_shown_and_plain_markers_survive() {
        let temp = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        let root = temp.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = temp.path();
        let uploads = root.join("brain/current/.user_uploaded");
        let other = root.join("brain/other/.user_uploaded");
        let name = "uploaded_media_1797398600747.png";
        for dir in [&uploads, &other] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join(name), STANDARD.decode(
                "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
            ).unwrap()).unwrap();
        }
        let media = |dir: &Path| json!([{
            "mime_type":"image/png", "uri":dir.join(name).to_str().unwrap().replace('\\', "/")
        }]);
        let mut bytes = Vec::new();
        for row in [
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"原文[图片]", "media":media(&uploads)}),
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"", "media":media(&other)}),
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","content":"OK", "media":media(&uploads)}),
        ] {
            serde_json::to_writer(&mut bytes, &row).unwrap();
            bytes.push(b'\n');
        }
        let view = project_tail(&bytes, 0, &uploads);
        assert_eq!(view.rows[0].payload, "原文[图片][图片]");
        assert_eq!(view.rows[1].payload, "[图片]");
        assert_eq!(view.rows[2].payload, "OK");
        assert_eq!(view.images.len(), 1);
        assert_eq!(view.images[0].offset, "原文[图片]".len());
        assert_eq!(view.images[0].row, view.rows[0].id);
        assert!(view.images[0].preview().is_some());
        std::fs::remove_file(uploads.join(name)).unwrap();
        assert!(project_tail(&bytes, 0, &uploads).images.is_empty());
        std::fs::hard_link(other.join(name), uploads.join(name)).unwrap();
        assert!(project_tail(&bytes, 0, &uploads).images.is_empty());
    }

    #[test]
    fn flattened_user_references_keep_the_question_without_replaying_paths_or_context() {
        let path = std::env::temp_dir().join("private 甲.txt");
        let reference = format!("仅引用路径：{}", json!(path));
        let mut bytes = Vec::new();
        for body in [
            format!("看这里{reference}\n和\n{reference} 结论？"),
            format!("<system-reminder>private\n{reference}"),
            format!("文件选段：private\n{reference}"),
            format!("{reference}private"),
            "仅引用路径：\"private".into(),
            "仅引用路径：\"relative\"".into(),
        ] {
            let content = format!("<USER_REQUEST>\n{body}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>private");
            let row = json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":content});
            serde_json::to_writer(&mut bytes, &row).unwrap();
            bytes.push(b'\n');
        }
        let view = project_tail(&bytes, 0, Path::new(""));
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].payload, "看这里[路径引用]\n和\n[路径引用] 结论？");
    }

    #[test]
    fn journal_omits_injected_context_and_does_not_infer_tool_success() {
        let mut bytes = Vec::new();
        for record in [
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"<USER_REQUEST>\n问 </USER_REQUEST> 题\n</USER_REQUEST>\n<ADDITIONAL_METADATA>private</ADDITIONAL_METADATA>\n<USER_SETTINGS_CHANGE>private</USER_SETTINGS_CHANGE>"}),
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","tool_calls":[{"name":"Read","arguments":"private"}]}),
            json!({"type":"USER_INPUT","source":"USER_EXPLICIT","content":"<USER_REQUEST>private"}),
            json!({"type":"PLANNER_RESPONSE","source":"MODEL","status":"DONE","content":"答"}),
        ] {
            serde_json::to_writer(&mut bytes, &record).unwrap();
            bytes.push(b'\n');
        }
        let view = project_tail(&bytes, 0, Path::new(""));
        assert_eq!(view.rows.len(), 3);
        assert_eq!(view.rows[0].payload, "问 </USER_REQUEST> 题");
        assert_eq!(view.rows[1].kind, Kind::ToolUse);
        assert_eq!(view.rows[1].payload, json!({"name":"Read"}));
        assert_eq!(view.final_reply.as_ref(), Some(&view.rows[2].id));
        bytes.extend_from_slice(b"{\"type\":");
        let view = project_tail(&bytes, 0, Path::new(""));
        assert_eq!(view.gap, Some(Gap::CorruptRecord));
        assert!(view.final_reply.is_none());
    }
}
