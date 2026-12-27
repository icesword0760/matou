//! Display only the most recent visible messages from the verified Claude
//! transcript. The full read-only panel keeps its native file cursors.
use super::{
    AnsweredQuestion, HistoryGapKind as Gap, HistoryItemKind as Kind, HistoryRow, journal_time_ms,
    projection::{
        MAX_DIALOGUE_ROWS, MAX_PROJECTION_BYTES, MAX_TOTAL_ROWS, Photos, Projection, clip,
        internal, read_tail, recent_records,
    },
    replay::ROW_BYTES,
    visible_text,
};
use crate::provider_catalog::{HistoryText, HistoryTextSource, history_text};
use serde_json::{Value, json};
use std::{collections::HashMap, path::Path};

pub(super) fn project(root: Option<&Path>, cwd: &Path, session: &str) -> Result<Projection, Gap> {
    let (file, _) =
        crate::provider_catalog::resume_file(root.ok_or(Gap::MissingTranscript)?, cwd, session)
            .ok_or(Gap::MissingTranscript)?;
    let (bytes, start) = read_tail(file)?;
    Ok(project_tail(&bytes, start, session, cwd))
}

fn record_cwd_within_workspace(record_cwd: Option<&str>, workspace_cwd: &Path) -> bool {
    let Some(raw) = record_cwd.map(Path::new) else {
        return false;
    };
    if raw.starts_with(workspace_cwd) {
        return true;
    }
    match (raw.canonicalize(), workspace_cwd.canonicalize()) {
        (Ok(actual), Ok(base)) => actual.starts_with(&base),
        _ => false,
    }
}

// The next native record holds the file or server expansion. Only its
// correlated short command belongs in the bubble, never the supplied body.
fn skill_command(wrapper: &str, file: bool) -> Option<String> {
    let (name, rest) = wrapper.strip_prefix("<command-message>")?.split_once("</command-message>\n")?;
    if file {
        if !crate::conversation::skill_file::valid_name(name)
            && crate::conversation::skill_file::plugin_skill(name).is_none() { return None; }
    } else {
        crate::protocol::claude_mcp_prompt(name)?;
    }
    let rest = rest.strip_prefix(&format!("<command-name>/{name}</command-name>"))?;
    if rest.is_empty() { return Some(format!("/{name}")); }
    let args = rest.strip_prefix("\n<command-args>")?.strip_suffix("</command-args>")?;
    if args.contains(['<', '>', '\r', '\n', '\0']) { return None; }
    Some(format!("/{name} {args}").trim_end().to_owned())
}

// Claude CLI journals native /goal submissions as a <command-name>/goal</command-name>
// wrapper whose <command-args> contains the user's actual goal objective.
fn goal_command(wrapper: &str) -> Option<String> {
    let rest = wrapper
        .trim()
        .strip_prefix("<command-name>/goal</command-name>")?
        .trim_start();
    let rest = rest
        .strip_prefix("<command-message>goal</command-message>")?
        .trim_start();
    let args = rest
        .strip_prefix("<command-args>")?
        .strip_suffix("</command-args>")?
        .trim();
    if args.is_empty()
        || args.contains('\0')
        || matches!(
            args.to_ascii_lowercase().as_str(),
            "clear" | "pause" | "resume" | "status" | "stop" | "cancel"
        )
    {
        return None;
    }
    Some(args.to_owned())
}

// AskUserQuestion writes its human reply alongside the tool output. Only
// accept the structured answers of the adjacent, verified request. Never
// parse the generated result string, which may also contain instructions.
fn question_reply(request: &Value, part: &Value, reply: &Value) -> Option<Value> {
    let parent = request["uuid"].as_str().filter(|id| !id.is_empty())?;
    let call = part["id"].as_str().filter(|id| !id.is_empty())?;
    let result = &reply["message"]["content"][0];
    let decision = &reply["permissionDecision"];
    let form = &reply["toolUseResult"];
    if part["name"] != "AskUserQuestion"
        || reply["parentUuid"] != parent
        || reply["sourceToolAssistantUUID"] != parent
        || result["type"] != "tool_result"
        || result["tool_use_id"] != call
        || result["is_error"] == true
        || reply["toolResultScreened"] != false
        || decision["decision"] != "accept"
        || decision["source"] != "user_temporary"
        || decision["grantScope"] != "once"
        || part["input"]["questions"] != form["questions"]
    {
        return None;
    }
    let questions = form["questions"].as_array()?;
    let answers = form["answers"].as_object()?;
    if questions.is_empty() || questions.len() != answers.len() || questions.len() > 128 {
        return None;
    }
    let mut pairs = Vec::<AnsweredQuestion>::new();
    for item in questions {
        let prompt = item["question"].as_str()?;
        let answer = answers.get(prompt)?.as_str()?;
        if pairs.iter().any(|previous| previous.prompt == prompt) {
            return None;
        }
        let header = item["header"].as_str().filter(|s| !s.trim().is_empty() && *s != prompt);
        for text in [prompt, answer].into_iter().chain(header) {
            if text.len() > ROW_BYTES || !visible_text(text) || internal(text)
                || !matches!(history_text(text, HistoryTextSource::User), HistoryText::Plain(clean) if clean == text)
            {
                return None;
            }
        }
        pairs.push(AnsweredQuestion {
            header: header.map(str::to_owned),
            prompt: prompt.to_owned(),
            answer: Some(answer.to_owned()),
        });
    }
    Some(json!({"questionReply": pairs}))
}

fn project_tail(bytes: &[u8], start: u64, session: &str, cwd: &Path) -> Projection {
    let mut gap = (start != 0).then_some(Gap::TruncatedBackfill);
    let mut checkpoints = HashMap::new();
    let mut rows = Vec::<HistoryRow>::new();
    let mut dialogue_rows = 0usize;
    let mut photos = Photos::new();
    let mut calls = HashMap::<String, usize>::new();
    let mut size = 0;
    let mut final_reply = None;
    let mut latest = true;
    let mut skill_parent = None;
    let mut pending_answer = None;
    let mut pending_gap = false;
    enum ChainState {
        Unseeded,
        Expecting(String),
        ReachedRoot,
    }
    let mut chain = ChainState::Unseeded;
    let mut claimed_parents = std::collections::HashSet::<String>::new();
    'records: for record in recent_records(bytes, start) {
        let answer = pending_answer.take();
        let (at, record) = match record {
            Ok(record) => record,
            Err(error) => {
                gap.get_or_insert(error);
                pending_gap = true;
                latest = false;
                continue;
            }
        };
        let boundary = record["type"] == "system" && record["subtype"] == "compact_boundary";
        if record["type"] == "last-prompt" {
            if matches!(chain, ChainState::Unseeded)
                && record["sessionId"] == session
                && let Some(leaf) = record["leafUuid"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 128)
            {
                chain = ChainState::Expecting(leaf.to_owned());
            }
            continue;
        }
        let rec_uuid = record["uuid"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128);
        let rec_parent = record["parentUuid"]
            .as_str()
            .or_else(|| record["logicalParentUuid"].as_str())
            .filter(|s| !s.is_empty() && s.len() <= 128);
        match &chain {
            ChainState::ReachedRoot => {
                if rec_uuid.is_some() {
                    continue;
                }
            }
            ChainState::Expecting(exp) => {
                if let Some(uid) = rec_uuid {
                    if uid != exp.as_str() {
                        // Record belongs to an abandoned sibling branch (including its
                        // assistant replies and tool calls) not on the active ancestor chain.
                        continue;
                    }
                    chain = match rec_parent {
                        Some(parent) => ChainState::Expecting(parent.to_owned()),
                        None => ChainState::ReachedRoot,
                    };
                }
            }
            ChainState::Unseeded => {
                let mainline = boundary || matches!(record["type"].as_str(), Some("user" | "assistant"));
                if mainline
                    && record["isSidechain"] != true
                    && record["sessionId"] == session
                    && record["isMeta"] != true
                    && record["isApiErrorMessage"] != true
                    && record["isSynthetic"] != true
                    && record["message"]["model"] != "<synthetic>"
                    && rec_uuid.is_some()
                    && let Some(parent) = rec_parent
                {
                    chain = ChainState::Expecting(parent.to_owned());
                }
            }
        }
        let paired = skill_parent.take().filter(|(id, _): &(String, bool)| record["uuid"] == *id);
        if record["type"] == "user" && record["isMeta"] == true
            && record["sessionId"] == session
            && record_cwd_within_workspace(record["cwd"].as_str(), cwd)
            && record["isSidechain"] != true && record["isSynthetic"] != true
            && record["message"]["content"][0]["type"] == "text"
            && let Some(body) = record["message"]["content"][0]["text"].as_str().filter(|s| !s.is_empty())
        {
            skill_parent = record["parentUuid"].as_str().filter(|id| !id.is_empty() && id.len() <= 128)
                .map(|id| (id.to_owned(), body.starts_with("Base directory for this skill: ")));
        }
        if !boundary && !matches!(record["type"].as_str(), Some("user" | "assistant")) {
            continue;
        }
        if record["isMeta"] == true
            || record["isSidechain"] == true
            || record["isCompactSummary"] == true
            || record["isApiErrorMessage"] == true
            || record["isSynthetic"] == true
            || record["message"]["model"] == "<synthetic>"
            || record.get("local_command_source").is_some()
        {
            continue;
        }
        if record["sessionId"] != session
            || !record_cwd_within_workspace(record["cwd"].as_str(), cwd)
        {
            gap.get_or_insert(Gap::InvalidCursor);
            pending_gap = true;
            latest = false;
            continue;
        }

        let id = format!("history:{at}");
        let content = &record["message"]["content"];
        let user = record["type"] == "user";
        let mut text = String::new();
        let mut clipped = None;
        let mut has_tool = false;
        if !boundary {
            let parts = content
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(content));
            let has_tool_part = parts
                .iter()
                .take(128)
                .any(|p| matches!(p["type"].as_str(), Some("tool_result" | "tool_use")));
            if rec_uuid.is_none()
                && let Some(parent) = rec_parent
            {
                if user && !has_tool_part {
                    if !claimed_parents.insert(parent.to_owned()) {
                        continue;
                    }
                } else if !user {
                    claimed_parents.insert(parent.to_owned());
                }
            }
            let has_image_block =
                user && parts.iter().take(128).any(|p| p["type"] == "image");
            let paste_ids = record["imagePasteIds"].as_array().map(Vec::as_slice);
            if parts.len() > 128 {
                clipped = Some(Gap::TruncatedBackfill);
            }
            for (n, part) in parts.iter().take(128).enumerate() {
                let fragment = match part["type"].as_str() {
                    Some("text") => part["text"].as_str(),
                    Some("image") if user => {
                        let source = &part["source"];
                        if text.len() + "[图片]".len() <= ROW_BYTES
                            && source["type"] == "base64"
                            && let (Some(mime), Some(data)) =
                                (source["media_type"].as_str(), source["data"].as_str())
                        {
                            photos.capture(mime, data, &id, text.len());
                        }
                        Some("[图片]")
                    }
                    Some("tool_result") if user => {
                        has_tool = true;
                        let Some(call) = part["tool_use_id"].as_str().filter(|s| s.len() <= 256)
                        else {
                            continue;
                        };
                        if rows.len() >= MAX_TOTAL_ROWS || size + 256 > MAX_PROJECTION_BYTES {
                            gap = Some(Gap::TruncatedBackfill);
                            break 'records;
                        }
                        let (kind, mut payload) = tool_outcome(&record, part, parts.len());
                        if pending_gap {
                            if let Some(newer) = rows.last_mut().filter(|r| {
                                matches!(r.kind, Kind::ToolUse | Kind::ToolResult)
                                    && r.payload.is_object()
                            }) {
                                newer.payload["gapBefore"] = Value::Bool(true);
                            }
                            if matches!(kind, Kind::ToolUse | Kind::ToolResult)
                                && payload.is_object()
                            {
                                payload["gapAfter"] = Value::Bool(true);
                            }
                            pending_gap = false;
                        }
                        calls.insert(call.to_owned(), rows.len());
                        rows.push(HistoryRow {
                            timestamp_ms: journal_time_ms(&record["timestamp"]),
                            id: format!("{id}:{n}"),
                            kind,
                            payload,
                        });
                        size += 256;
                        continue;
                    }
                    Some("tool_use") if !user => {
                        has_tool = true;
                        if let Some(index) = part["id"].as_str().and_then(|s| calls.remove(s))
                            && let Some(name) = part["name"].as_str().filter(|s| s.len() <= 128)
                        {
                            if let Some(reply) = answer.as_ref()
                                && let Some(payload) = question_reply(&record, part, reply)
                            {
                                let bytes = serde_json::to_vec(&payload).map_or(ROW_BYTES + 1, |v| v.len());
                                if bytes <= ROW_BYTES
                                    && size + bytes <= MAX_PROJECTION_BYTES
                                    && dialogue_rows < MAX_DIALOGUE_ROWS
                                {
                                    rows[index].kind = Kind::User;
                                    rows[index].timestamp_ms = journal_time_ms(&reply["timestamp"]);
                                    rows[index].payload = payload;
                                    size += bytes;
                                    dialogue_rows += 1;
                                    continue;
                                }
                                gap = Some(Gap::TruncatedBackfill);
                            }
                            rows[index].payload["name"] = Value::String(name.into());
                            // This result was paired with its native call. Keep
                            // the evidence and at most a short redacted summary,
                            // never the call ID, raw input or output.
                            rows[index].payload["matchedCall"] = Value::Bool(true);
                            if rows[index].kind == Kind::ToolResult
                                && let Some(summary) = safe_tool_summary(name, &part["input"])
                            {
                                rows[index].payload["summary"] = Value::String(summary);
                            }
                        }
                        continue;
                    }
                    None => part.as_str(),
                    _ => continue,
                };
                let Some(fragment) = fragment else { continue };
                // The CLI also journals interruptions and command wrappers as
                // user messages. Interpret them just like the history panel.
                if user && fragment.trim_start().starts_with("<command-") {
                    if let Some((_, file)) = &paired && content.is_string() && let Some(label) = skill_command(fragment, *file) {
                        text.push_str(clip(&label, ROW_BYTES, &mut clipped));
                    } else if content.is_string()
                        && let Some(objective) = goal_command(fragment)
                        && visible_text(&objective)
                        && !internal(&objective)
                    {
                        text.push_str(clip(&objective, ROW_BYTES, &mut clipped));
                    }
                    continue;
                }
                let source = if user {
                    HistoryTextSource::User
                } else {
                    HistoryTextSource::Assistant
                };
                let HistoryText::Plain(plain) = history_text(fragment, source) else {
                    continue;
                };
                let cleaned = if has_image_block {
                    std::borrow::Cow::Owned(strip_pasted_image_markers(&plain, paste_ids))
                } else {
                    plain
                };
                if visible_text(&cleaned) && !internal(&cleaned) {
                    text.push_str(clip(&cleaned, ROW_BYTES - text.len(), &mut clipped));
                }
            }
        }
        if text.is_empty() && !boundary {
            if has_tool {
                latest = false;
                if user && content.as_array().is_some_and(|parts| parts.len() == 1)
                    && record["toolUseResult"]["answers"].is_object()
                {
                    pending_answer = Some(record);
                }
            }
            continue;
        }
        if clipped.is_some() {
            gap = clipped;
        }
        let is_end_turn = !user
            && !boundary
            && !has_tool
            && record["message"]["stop_reason"] == "end_turn";
        let verified_reply = latest && is_end_turn && clipped.is_none();
        let kind = if boundary {
            Kind::Compaction
        } else if user {
            Kind::User
        } else {
            Kind::Assistant
        };
        let row_id = if is_end_turn {
            format!("{id}:end")
        } else {
            id
        };
        let row = HistoryRow {
            timestamp_ms: journal_time_ms(&record["timestamp"]),
            id: row_id,
            kind,
            payload: Value::String(text),
        };
        size += serde_json::to_vec(&row).map_or(MAX_PROJECTION_BYTES + 1, |v| v.len());
        if size > MAX_PROJECTION_BYTES
            || dialogue_rows >= MAX_DIALOGUE_ROWS
            || rows.len() >= MAX_TOTAL_ROWS
        {
            gap = Some(Gap::TruncatedBackfill);
            break;
        }
        dialogue_rows += 1;
        if is_end_turn && clipped.is_none()
            && let Some(uuid) = record["uuid"].as_str().filter(|s| uuid::Uuid::parse_str(s).is_ok())
        {
            checkpoints.insert(row.id.clone(), uuid.to_owned());
            // Streaming text can have a message id before Claude assigns a
            // journal UUID. Both address this exact verified assistant frame.
            if let Some(message) = record["message"]["id"].as_str() {
                checkpoints.insert(format!("message:{message}"), uuid.to_owned());
            }
        }
        if verified_reply {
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
        latest = false;
    }
    rows.reverse();
    if gap.is_some() {
        for row in &mut rows {
            if matches!(row.kind, Kind::ToolUse | Kind::ToolResult) && row.payload.is_object() {
                row.payload["seamChecked"] = Value::Bool(true);
            }
        }
    }
    photos
        .items
        .retain(|image| rows.iter().any(|r| r.id == image.row));
    Projection {
        rows,
        checkpoints,
        gap,
        final_reply,
        images: photos.items,
    }
}

fn strip_pasted_image_markers(text: &str, paste_ids: Option<&[Value]>) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'['
            && bytes.get(i..i + 8).is_some_and(|p| p.eq_ignore_ascii_case(b"[image #"))
        {
            let digits_start = i + 8;
            let mut digits_end = digits_start;
            while digits_end < bytes.len() && bytes[digits_end].is_ascii_digit() {
                digits_end += 1;
            }
            if digits_end > digits_start
                && bytes.get(digits_end) == Some(&b']')
                && let Ok(num) = text[digits_start..digits_end].parse::<u64>()
                && paste_ids
                    .filter(|ids| !ids.is_empty())
                    .is_none_or(|ids| ids.iter().any(|v| v.as_u64() == Some(num)))
            {
                let mut next = digits_end + 1;
                if bytes.get(next) == Some(&b' ') {
                    next += 1;
                }
                i = next;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    if out.ends_with(' ') && !text.ends_with(' ') {
        out.pop();
    }
    out
}

fn tool_outcome(record: &Value, part: &Value, part_count: usize) -> (Kind, Value) {
    if part["is_error"] != true {
        return (Kind::ToolResult, json!({"status":"Succeeded"}));
    }
    // A decision belongs to the record, not to each of its blocks. Never
    // infer a user's decision from a tool's error message or a policy denial.
    let decision = &record["permissionDecision"];
    if part_count == 1
        && record["toolDenialKind"] == "permission-rule"
        && decision["decision"] == "reject"
        && decision["source"] == "user_reject"
    {
        let action = if part["content"] == crate::conversation::claude::CANCELLED_REQUEST {
            "cancel"
        } else {
            "deny"
        };
        return (Kind::Approval, json!({"decision":action}));
    }
    (Kind::ToolResult, json!({"status":"Failed"}))
}

fn safe_tool_summary(name: &str, input: &Value) -> Option<String> {
    let args = input.as_object()?;
    let str_field = |key: &str| args.get(key).and_then(Value::as_str);
    match name {
        "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
            let path = str_field("file_path").or_else(|| str_field("notebook_path"))?;
            let leaf = path
                .trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()?;
            if matches!(leaf, "" | "." | "..") {
                return None;
            }
            clean_summary(leaf, 64)
        }
        "Bash" | "Monitor" => {
            if let Some(desc) = str_field("description").and_then(|s| clean_summary(s, 64)) {
                return Some(desc);
            }
            let cmd = str_field("command")?;
            let first_line = cmd
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with('#'))?;
            if looks_like_multiline_heredoc(first_line) {
                return None;
            }
            let trimmed = strip_leading_cd(first_line);
            clean_summary(trimmed, 56)
        }
        "Grep" | "Glob" => str_field("pattern").and_then(|s| clean_summary(s, 56)),
        "WebFetch" => str_field("url").and_then(safe_url_host),
        "WebSearch" => str_field("query").and_then(|s| clean_summary(s, 56)),
        "Agent" | "Task" => str_field("description").and_then(|s| clean_summary(s, 64)),
        "Skill" => str_field("skill").and_then(|s| clean_summary(s, 48)),
        _ => None,
    }
}

fn looks_like_multiline_heredoc(line: &str) -> bool {
    line.contains("<<")
}

fn strip_leading_cd(line: &str) -> &str {
    let Some(rest) = line.strip_prefix("cd ") else {
        return line;
    };
    rest.split_once("&&")
        .map(|(_, after)| after.trim_start())
        .filter(|after| !after.is_empty())
        .unwrap_or(line)
}

fn safe_url_host(url: &str) -> Option<String> {
    let trimmed = url.trim();
    let after_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))?;
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    clean_summary(authority, 64)
}

fn clean_summary(raw: &str, max_chars: usize) -> Option<String> {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        if ch.is_control() {
            if matches!(ch, '\n' | '\r' | '\t') {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
                continue;
            }
            return None;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    let text = out.trim();
    if text.is_empty() || !visible_text(text) || internal(text) || contains_sensitive_marker(text) {
        return None;
    }
    if text.chars().count() <= max_chars {
        return Some(text.to_owned());
    }
    let keep = max_chars.saturating_sub(1);
    let prefix: String = text.chars().take(keep).collect();
    Some(format!("{}…", prefix.trim_end()))
}

fn contains_sensitive_marker(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "bearer ",
        "authorization:",
        "api_key",
        "apikey",
        "access_token",
        "refresh_token",
        "secret_key",
        "password",
        "passwd",
        "token=",
        "-----begin ",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "akia",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(records: Vec<Value>) -> Projection {
        let mut file = Vec::new();
        for mut row in records {
            if row["sessionId"].is_null() {
                row["sessionId"] = json!("current");
            }
            if row["cwd"].is_null() {
                row["cwd"] = json!("/project");
            }
            serde_json::to_writer(&mut file, &row).unwrap();
            file.push(b'\n');
        }
        project_tail(&file, 0, "current", Path::new("/project"))
    }

    #[test]
    fn restores_only_a_verified_human_question_reply_in_prompt_order() {
        let questions = json!([{"header":"预览","question":"顺序？","options":[{"label":"private"}]},
                               {"question":"内容？","multiSelect":true}]);
        let ask = json!({"type":"assistant", "uuid":"parent", "message":{"content":[
            {"type":"tool_use", "id":"call", "name":"AskUserQuestion", "input":{"questions":questions}}
        ]}});
        let answer = json!({"type":"user", "parentUuid":"parent", "sourceToolAssistantUUID":"parent",
            "timestamp":"2026-12-16T07:37:03.208Z", "toolResultScreened":false,
            "permissionDecision":{"decision":"accept","source":"user_temporary","grantScope":"once"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"call","content":"private"}]},
            "toolUseResult":{"questions":questions,"answers":{"内容？":"标题, 行号","顺序？":"先预览"}}});
        let history = messages(vec![ask.clone(), answer.clone()]);
        assert_eq!(history.rows.len(), 1);
        assert_eq!(history.rows[0].kind, Kind::User);
        assert_eq!(history.rows[0].payload, json!({"questionReply":[
            {"header":"预览","prompt":"顺序？","answer":"先预览"},{"prompt":"内容？","answer":"标题, 行号"}]}));
        assert_eq!(history.rows[0].timestamp_ms, Some(1797406623208));
        assert!(history.final_reply.is_none());
        for (path, value) in [
            ("/sourceToolAssistantUUID", json!("different")),
            ("/parentUuid", json!("different")),
            ("/message/content/0/tool_use_id", json!("different")),
            ("/toolResultScreened", json!(true)),
            ("/permissionDecision/source", json!("policy")),
            ("/toolUseResult/questions/0/question", json!("private")),
            ("/toolUseResult/answers/内容？", json!("<system-reminder>private</system-reminder>")),
            ("/toolUseResult/answers/内容？", json!("字".repeat(12000))),
        ] {
            let mut invalid = answer.clone();
            *invalid.pointer_mut(path).unwrap() = value;
            let rows = messages(vec![ask.clone(), invalid]).rows;
            assert_eq!(rows[0].kind, Kind::ToolResult, "{path}");
            assert!(!rows[0].payload.to_string().contains("private"));
        }
        let rows = messages(vec![ask, json!({"type":"system"}), answer]).rows;
        assert_eq!(rows[0].kind, Kind::ToolResult);
    }

    #[test]
    fn only_pair_a_skill_with_its_own_hidden_expansion() {
        let wrapper = "<command-message>petal77</command-message>\n<command-name>/petal77</command-name>\n<command-args>qa_keep_226</command-args>";
        let meta = json!({"type":"user","isMeta":true,"parentUuid":"call","message":{"content":[
            {"type":"text","text":"Base directory for this skill: private\n\nhidden instructions"}]}});
        let view = messages(vec![
            json!({"type":"user","uuid":"other","message":{"content":wrapper}}),
            meta.clone(),
            json!({"type":"user","uuid":"call","message":{"content":wrapper}}),
            meta,
        ]);
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].payload, "/petal77 qa_keep_226");
        let plugin = wrapper.replace("petal77", "bed98:petal77");
        assert_eq!(skill_command(&plugin, true).as_deref(), Some("/bed98:petal77 qa_keep_226"));
        assert!(skill_command(&plugin.replace("bed98:", "../bed98:"), true).is_none());
        let prompt = wrapper.replace("petal77", "mcp__plants__petal77");
        let view = messages(vec![
            json!({"type":"user","uuid":"orphan","message":{"content":prompt}}),
            json!({"type":"user","uuid":"request","message":{"content":prompt}}),
            json!({"type":"user","isMeta":true,"parentUuid":"request","message":{"content":[
                {"type":"text","text":"Private prompt content from server"}]}}),
        ]);
        assert_eq!(view.rows.len(), 1);
        assert_eq!(view.rows[0].payload, "/mcp__plants__petal77 qa_keep_226");
    }

    #[test]
    fn claude_resume_omits_commands_internal_blocks_and_compaction_inputs() {
        let view = messages(vec![
            json!({"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}),
            json!({"type":"user","message":{"content":[{"type":"text","text":"<system-reminder>private</system-reminder>问"},
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AQID"}},
                {"type":"image","source":{"type":"url","url":"private"}}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"private"},
                {"type":"tool_use","id":"a","name":"Read","input":{"path":"private"}}]}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a","content":"private"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"答"}],"stop_reason":"end_turn"}}),
            json!({"type":"system","subtype":"compact_boundary","compactMetadata":{"trigger":"manual"}}),
            json!({"type":"user","isCompactSummary":true,"message":{"content":"private"}}),
            json!({"type":"user","message":{"content":"<command-name>/compact</command-name>private"}}),
            json!({"type":"user","message":{"content":"<local-command-stdout>private"}}),
            json!({"type":"api-request-blob","message":{"content":"private"}}),
        ]);
        assert_eq!(view.gap, None);
        assert_eq!(view.rows.len(), 4);
        assert_eq!(view.rows[0].payload, "问[图片][图片]");
        assert_eq!(view.images.len(), 1);
        assert_eq!(view.images[0].offset, "问".len());
        assert_eq!(view.rows[1].payload["name"], "Read");
        assert_eq!(view.rows[1].payload["matchedCall"], true);
        assert_eq!(view.rows[2].payload, "答");
        assert_eq!(view.rows[3].kind, Kind::Compaction);
        assert!(
            !serde_json::to_string(&view.rows)
                .unwrap()
                .contains("private")
        );
        assert!(view.final_reply.is_none());
    }

    #[test]
    fn claude_resume_distinguishes_a_user_decision_from_tool_or_policy_errors() {
        let call = json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":"private","name":"Write","input":{"value":"private"}}
        ]}});
        let mut result = json!({
            "type":"user","toolDenialKind":"permission-rule",
            "permissionDecision":{"decision":"reject","source":"user_reject"},
            "message":{"content":[{"type":"tool_result","tool_use_id":"private",
                "is_error":true,"content":"private"}]}
        });
        let project = |outcome: &Value| messages(vec![call.clone(), outcome.clone()]).rows.remove(0);
        let denied = project(&result);
        assert_eq!(denied.kind, Kind::Approval);
        assert_eq!(denied.payload, json!({"decision":"deny","name":"Write","matchedCall":true}));
        result["message"]["content"][0]["content"] = json!("User cancelled the request");
        assert_eq!(project(&result).payload["decision"], "cancel");
        result["permissionDecision"]["source"] = json!("policy");
        assert_eq!(project(&result).payload["status"], "Failed");
        result["permissionDecision"] = Value::Null;
        assert_eq!(project(&result).kind, Kind::ToolResult);
    }

    #[test]
    fn claude_resume_is_scoped_and_only_copies_a_complete_answer() {
        let reply = json!({"type":"assistant","message":{"content":"ok","stop_reason":"end_turn"}});
        let visible = messages(vec![reply.clone()]);
        assert_eq!(visible.final_reply.as_ref(), Some(&visible.rows[0].id));
        let view = messages(vec![
            reply,
            json!({"type":"user","cwd":"/other","message":{"content":"private"}}),
            json!({"type":"user","sessionId":"other","message":{"content":"private"}}),
            json!({"type":"assistant","isSidechain":true,"message":{"content":"private"}}),
            json!({"type":"assistant","message":{"content":"partial","stop_reason":"max_tokens"}}),
        ]);
        assert_eq!(view.rows.len(), 2);
        assert_eq!(view.gap, Some(Gap::InvalidCursor));
        assert!(view.final_reply.is_none());
    }

    #[test]
    fn claude_resume_attaches_safe_redacted_tool_summaries_without_leaking_secrets() {
        let pair = |id: &str, name: &str, input: Value| {
            [
                json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":input}]}}),
                json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":id,"content":"raw-secret-output"}]}}),
            ]
        };
        let mut recs = Vec::new();
        recs.extend(pair("t1", "Read", json!({"file_path":"/Users/alice/secret-repo/src/replay.rs"})));
        recs.extend(pair("t2", "Edit", json!({"file_path":"/Users/alice/secret-repo/src/claude.rs","old_string":"private-old","new_string":"private-new"})));
        recs.extend(pair("t3", "Bash", json!({"description":"Run desktop tests","command":"export API_KEY=sk-secret && cargo test"})));
        recs.extend(pair("t4", "Bash", json!({"command":"cd /Users/alice/secret-repo && cargo test --lib"})));
        recs.extend(pair("t5", "Bash", json!({"command":"curl -H 'Authorization: Bearer sk-12345' https://example.com"})));
        recs.extend(pair("t6", "WebFetch", json!({"url":"https://github.com/org/private-repo?token=secret-tok"})));
        recs.extend(pair("t7", "Grep", json!({"pattern":"TruncatedBackfill"})));
        recs.extend(pair("t8", "mcp__custom__tool", json!({"file_path":"private.txt","command":"private"})));

        let view = messages(recs);
        assert_eq!(view.rows.len(), 8);
        assert_eq!(view.rows[0].payload["summary"], "replay.rs");
        assert_eq!(view.rows[1].payload["summary"], "claude.rs");
        assert_eq!(view.rows[2].payload["summary"], "Run desktop tests");
        assert_eq!(view.rows[3].payload["summary"], "cargo test --lib");
        assert!(view.rows[4].payload.get("summary").is_none());
        assert_eq!(view.rows[5].payload["summary"], "github.com");
        assert_eq!(view.rows[6].payload["summary"], "TruncatedBackfill");
        assert!(view.rows[7].payload.get("summary").is_none());

        let serialized = serde_json::to_string(&view.rows).unwrap();
        for forbidden in ["secret-repo", "/Users/alice", "private", "sk-secret", "sk-12345", "secret-tok", "raw-secret-output"] {
            assert!(!serialized.contains(forbidden), "leaked {forbidden} in {serialized}");
        }
    }

    #[test]
    fn claude_resume_accepts_workspace_subdirectories_and_keeps_hidden_wakeups_in_user_turn() {
        let view = messages(vec![
            json!({"type":"user","message":{"content":"先看配置"}}),
            json!({"type":"assistant","uuid":"11111111-1111-4111-8111-111111111111",
                   "message":{"content":"第一阶段结论：实际窗口 872K","stop_reason":"end_turn"}}),
            json!({"type":"user","message":{"content":"<task-notification>\n<task-id>t1</task-id>\n</task-notification>"}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"description":"主目录检查"}}],"stop_reason":"tool_use"}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"ok"}]}}),
            json!({"type":"assistant","cwd":"/project/apps/native",
                   "message":{"content":[{"type":"text","text":"中间说明：子目录复跑测试"},{"type":"tool_use","id":"c2","name":"Bash","input":{"description":"子目录测试"}}],"stop_reason":"tool_use"}}),
            json!({"type":"user","cwd":"/project/apps/native",
                   "message":{"content":[{"type":"tool_result","tool_use_id":"c2","content":"ok"}]}}),
            json!({"type":"assistant","uuid":"22222222-2222-4222-8222-222222222222",
                   "message":{"content":"最终验收结论","stop_reason":"end_turn"}}),
        ]);
        assert_eq!(view.gap, None, "subdirectory cwd inside workspace must not punch a fake InvalidCursor gap");
        assert_eq!(view.rows.len(), 6);
        assert!(view.rows[1].id.ends_with(":end"), "end_turn reply carries turn-end marker");
        assert!(view.rows[2].payload.get("turnStart").is_none(), "hidden <task-notification> must not split user turn");
        assert!(!view.rows[3].id.ends_with(":end"), "mid-turn tool_use commentary must not carry turn-end marker");
        assert!(view.rows[5].id.ends_with(":end"), "closing end_turn reply carries turn-end marker");
        assert!(view.checkpoints.contains_key(&view.rows[1].id));
        assert!(view.checkpoints.contains_key(&view.rows[5].id));
    }

    #[test]
    fn claude_resume_filters_abandoned_sibling_prompts_and_strips_pasted_image_markers() {
        let tiny_png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        let view = messages(vec![
            // Abandoned earlier retry from the exact same parentUuid ("root-leaf"):
            json!({
                "type": "user",
                "uuid": "dead-branch-prompt",
                "parentUuid": "root-leaf",
                "imagePasteIds": [1],
                "message": {"content": [
                    {"type": "text", "text": "[Image #1] 设置里改了 6.3 为什么还是 6.2"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": tiny_png}}
                ]}
            }),
            // Active main-branch prompt sharing parentUuid "root-leaf":
            json!({
                "type": "user",
                "uuid": "active-prompt-1",
                "parentUuid": "root-leaf",
                "imagePasteIds": [1],
                "message": {"content": [
                    {"type": "text", "text": "[Image #1] 设置里改了 6.3 为什么还是 6.2"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": tiny_png}}
                ]}
            }),
            json!({
                "type": "assistant",
                "uuid": "reply-1",
                "parentUuid": "active-prompt-1",
                "message": {"content": "排查结论一", "stop_reason": "end_turn"}
            }),
            // Mid-sentence pasted image marker `[Image #2] ` stripped cleanly:
            json!({
                "type": "user",
                "uuid": "active-prompt-2",
                "parentUuid": "reply-1",
                "imagePasteIds": [2],
                "message": {"content": [
                    {"type": "text", "text": "先改本机配置，发现[Image #2] 设置和切换模型名对不上"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": tiny_png}}
                ]}
            }),
            // Text-only literal `[Image #1]` without an image block stays untouched:
            json!({
                "type": "user",
                "uuid": "text-only-literal",
                "parentUuid": "active-prompt-2",
                "message": {"content": "日志里的字面量 [Image #1] 要保留"}
            }),
        ]);

        assert_eq!(view.rows.len(), 4, "abandoned sibling prompt must be dropped");
        assert_eq!(view.images.len(), 2, "abandoned prompt must not consume image slots");
        assert_eq!(view.rows[0].payload, json!("设置里改了 6.3 为什么还是 6.2[图片]"));
        assert_eq!(view.images[1].row, view.rows[0].id);
        assert_eq!(view.images[1].offset, "设置里改了 6.3 为什么还是 6.2".len());
        assert_eq!(view.rows[2].payload, json!("先改本机配置，发现设置和切换模型名对不上[图片]"));
        assert_eq!(view.images[0].row, view.rows[2].id);
        assert_eq!(view.images[0].offset, "先改本机配置，发现设置和切换模型名对不上".len());
        assert_eq!(view.rows[3].payload, json!("日志里的字面量 [Image #1] 要保留"));
    }

    #[test]
    fn claude_resume_drops_entire_abandoned_sibling_branch_including_assistant_replies() {
        let view = messages(vec![
            json!({
                "type": "user",
                "uuid": "u3",
                "parentUuid": null,
                "message": {"content": "确认正式规则 4500/18000"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a3",
                "parentUuid": "u3",
                "message": {"content": "正式规则已确认：4500/18000", "stop_reason": "end_turn"}
            }),
            // Abandoned sibling branch with BOTH user prompt, tool call, AND assistant reply!
            json!({
                "type": "user",
                "uuid": "dead-u4",
                "parentUuid": "a3",
                "message": {"content": "废弃草稿：临时改成 999999"}
            }),
            json!({
                "type": "assistant",
                "uuid": "dead-a4",
                "parentUuid": "dead-u4",
                "message": {"content": "废弃分支响应：999999（不应出现在当前主线）", "stop_reason": "end_turn"}
            }),
            // Active mainline branch continuing from a3, including a real-style
            // compact_boundary with parentUuid: null and logicalParentUuid: "active-u4":
            json!({
                "type": "user",
                "uuid": "active-u4",
                "parentUuid": "a3",
                "message": {"content": "继续按正式规则扫描"}
            }),
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "uuid": "cb-4",
                "parentUuid": null,
                "logicalParentUuid": "active-u4",
                "content": "Conversation compacted"
            }),
            json!({
                "type": "user",
                "uuid": "cs-4",
                "parentUuid": "cb-4",
                "isCompactSummary": true,
                "message": {"content": "隐藏压缩摘要"}
            }),
            json!({
                "type": "assistant",
                "uuid": "active-a4",
                "parentUuid": "cs-4",
                "message": {"content": "已按 4500/18000 扫描完成", "stop_reason": "end_turn"}
            }),
            json!({
                "type": "last-prompt",
                "leafUuid": "active-a4",
                "lastPrompt": "继续按正式规则扫描"
            }),
        ]);
        let serialized = serde_json::to_string(&view.rows).unwrap();
        assert!(
            !serialized.contains("999999"),
            "abandoned sibling branch assistant reply leaked into mainline: {serialized}"
        );
        assert_eq!(view.rows.len(), 5);
        assert_eq!(view.rows[0].payload, json!("确认正式规则 4500/18000"));
        assert_eq!(view.rows[1].payload, json!("正式规则已确认：4500/18000"));
        assert_eq!(view.rows[2].payload, json!("继续按正式规则扫描"));
        assert_eq!(view.rows[3].kind, Kind::Compaction);
        assert_eq!(view.rows[4].payload, json!("已按 4500/18000 扫描完成"));
    }

    #[test]
    fn goal_command_restored_and_synthetic_model_assistant_skipped() {
        let view = messages(vec![
            json!({
                "type": "assistant",
                "uuid": "plan-reply",
                "parentUuid": null,
                "message": {"model": "deepseek-flash", "content": "只读评估完毕。", "stop_reason": "end_turn"}
            }),
            json!({
                "type": "assistant",
                "uuid": "syn-no-resp",
                "parentUuid": "plan-reply",
                "message": {
                    "model": "<synthetic>",
                    "content": [{"type": "text", "text": "No response requested."}],
                    "stop_reason": "stop_sequence"
                }
            }),
            json!({
                "type": "attachment",
                "uuid": "att-goal",
                "parentUuid": "syn-no-resp"
            }),
            json!({
                "type": "user",
                "uuid": "goal-u1",
                "parentUuid": "att-goal",
                "message": {
                    "role": "user",
                    "content": "<command-name>/goal</command-name>\n            <command-message>goal</command-message>\n            <command-args>继续原开工目标。仅改 src/engine.js 边界开关（>= 4500）。</command-args>"
                }
            }),
            json!({
                "type": "system",
                "subtype": "local_command",
                "uuid": "sys-goal",
                "parentUuid": "goal-u1"
            }),
            json!({
                "type": "user",
                "isMeta": true,
                "uuid": "meta-goal",
                "parentUuid": "sys-goal",
                "message": {"role": "user", "content": "A session-scoped Stop hook is now active"}
            }),
            json!({
                "type": "assistant",
                "uuid": "a-work",
                "parentUuid": "meta-goal",
                "message": {
                    "model": "deepseek-flash",
                    "content": [{"type": "text", "text": "已开始核对状态并修改边界开关。"}],
                    "stop_reason": "end_turn"
                }
            }),
            json!({
                "type": "user",
                "uuid": "goal-clear",
                "parentUuid": "a-work",
                "message": {
                    "role": "user",
                    "content": "<command-name>/goal</command-name>\n            <command-message>goal</command-message>\n            <command-args>clear</command-args>"
                }
            }),
            json!({
                "type": "last-prompt",
                "leafUuid": "goal-clear"
            }),
        ]);
        let serialized = serde_json::to_string(&view.rows).unwrap();
        assert!(
            !serialized.contains("No response requested."),
            "synthetic assistant placeholder must not leak into timeline: {serialized}"
        );
        assert!(
            !serialized.contains("\"clear\""),
            "control subcommand /goal clear must not replay as a user chat bubble: {serialized}"
        );
        assert_eq!(view.rows.len(), 3, "expected plan reply + goal user prompt + assistant reply: {serialized}");
        assert_eq!(view.rows[0].kind, Kind::Assistant);
        assert_eq!(view.rows[0].payload, json!("只读评估完毕。"));
        assert_eq!(view.rows[1].kind, Kind::User);
        assert_eq!(view.rows[1].payload, json!("继续原开工目标。仅改 src/engine.js 边界开关（>= 4500）。"));
        assert_eq!(view.rows[2].kind, Kind::Assistant);
        assert_eq!(view.rows[2].payload, json!("已开始核对状态并修改边界开关。"));
    }
}
