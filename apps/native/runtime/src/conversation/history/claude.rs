//! Display only the most recent visible messages from the verified Claude
//! transcript. The full read-only panel keeps its native file cursors.
use super::{
    AnsweredQuestion, HistoryGapKind as Gap, HistoryItemKind as Kind, HistoryRow, journal_time_ms,
    projection::{Photos, Projection, clip, internal, read_tail, recent_records},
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
    let mut photos = Photos::new();
    let mut calls = HashMap::<String, usize>::new();
    let mut size = 0;
    let mut final_reply = None;
    let mut latest = true;
    let mut skill_parent = None;
    let mut pending_answer = None;
    let mut pending_gap = false;
    let mut pending_turn_break = false;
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
        let boundary = record["type"] == "system" && record["subtype"] == "compact_boundary";
        if !boundary && !matches!(record["type"].as_str(), Some("user" | "assistant")) {
            continue;
        }
        if record["isMeta"] == true
            || record["isSidechain"] == true
            || record["isCompactSummary"] == true
            || record["isApiErrorMessage"] == true
            || record["isSynthetic"] == true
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
                        if rows.len() >= 500 {
                            gap = Some(Gap::TruncatedBackfill);
                            break 'records;
                        }
                        let (kind, mut payload) = tool_outcome(&record, part, parts.len());
                        if pending_turn_break {
                            if let Some(newer) = rows.last_mut().filter(|r| {
                                matches!(r.kind, Kind::ToolUse | Kind::ToolResult)
                                    && r.payload.is_object()
                            }) {
                                newer.payload["turnStart"] = Value::Bool(true);
                            }
                            pending_turn_break = false;
                        }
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
                                if bytes <= ROW_BYTES && size + bytes <= 1024 * 1024 {
                                    rows[index].kind = Kind::User;
                                    rows[index].timestamp_ms = journal_time_ms(&reply["timestamp"]);
                                    rows[index].payload = payload;
                                    size += bytes;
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
                if visible_text(&plain) && !internal(&plain) {
                    text.push_str(clip(&plain, ROW_BYTES - text.len(), &mut clipped));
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
            } else if user {
                // Hidden turn wakeups (<task-notification>, [Request interrupted by user],
                // local slash wrappers) start a distinct turn without rendering a user bubble.
                pending_turn_break = true;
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
        size += serde_json::to_vec(&row).map_or(1024 * 1024 + 1, |v| v.len());
        if size > 1024 * 1024 || rows.len() >= 500 {
            gap = Some(Gap::TruncatedBackfill);
            break;
        }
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
        if pending_turn_break {
            if let Some(newer) = rows.last_mut().filter(|r| {
                matches!(r.kind, Kind::ToolUse | Kind::ToolResult) && r.payload.is_object()
            }) {
                newer.payload["turnStart"] = Value::Bool(true);
            }
            pending_turn_break = false;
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
    fn claude_resume_accepts_workspace_subdirectories_and_marks_background_wakeup_turn_boundaries() {
        let view = messages(vec![
            json!({"type":"user","message":{"content":"先看配置"}}),
            json!({"type":"assistant","uuid":"11111111-1111-4111-8111-111111111111",
                   "message":{"content":"第一轮结论：实际窗口 872K","stop_reason":"end_turn"}}),
            json!({"type":"user","message":{"content":"<task-notification>\n<task-id>t1</task-id>\n</task-notification>"}}),
            json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"c1","name":"Bash","input":{"description":"主目录检查"}}],"stop_reason":"tool_use"}}),
            json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"ok"}]}}),
            json!({"type":"assistant","cwd":"/project/apps/native",
                   "message":{"content":[{"type":"text","text":"中间说明：子目录复跑测试"},{"type":"tool_use","id":"c2","name":"Bash","input":{"description":"子目录测试"}}],"stop_reason":"tool_use"}}),
            json!({"type":"user","cwd":"/project/apps/native",
                   "message":{"content":[{"type":"tool_result","tool_use_id":"c2","content":"ok"}]}}),
            json!({"type":"assistant","uuid":"22222222-2222-4222-8222-222222222222",
                   "message":{"content":"第二轮最终验收结论","stop_reason":"end_turn"}}),
        ]);
        assert_eq!(view.gap, None, "subdirectory cwd inside workspace must not punch a fake InvalidCursor gap");
        assert_eq!(view.rows.len(), 6);
        assert!(view.rows[1].id.ends_with(":end"), "end_turn reply carries turn-end marker");
        assert_eq!(view.rows[2].payload["turnStart"], true, "first tool after hidden <task-notification> marks new turn start");
        assert!(!view.rows[3].id.ends_with(":end"), "mid-turn tool_use commentary must not carry turn-end marker");
        assert!(view.rows[5].id.ends_with(":end"), "closing end_turn reply carries turn-end marker");
        assert!(view.checkpoints.contains_key(&view.rows[1].id));
        assert!(view.checkpoints.contains_key(&view.rows[5].id));
    }
}
