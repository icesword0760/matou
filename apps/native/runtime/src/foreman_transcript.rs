//! Read-only dialogue extractor for `mt-foreman transcript <task>`.
//!
//! Strips multi-MB tool outputs, thinking blocks, and system noise from the
//! issuing session's transcript so workers (and supervisors) can verify the
//! user's original utterances, pasted image paths, and key main-session replies.

use super::Store;
use crate::handoff::{canonical_text, fit_text, git_context};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;

// Claude keeps pasted screenshots inline, so one user turn can run to tens of megabytes.
const MAX_LINE_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_RECENT_TURNS: usize = 12;
const DEFAULT_INLINE_LIMIT: usize = 15;
const USER_CHAR_CAP: usize = 8_000;
const ASSISTANT_CHAR_CAP: usize = 2_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    User,
    Assistant,
}

#[derive(Debug, Default)]
struct DialogueTurn {
    index: usize,
    user_parts: Vec<String>,
    assistant_parts: Vec<String>,
}

enum Selection {
    Default,
    Last(usize),
    All,
}

pub(super) fn run(store: &Store, task: &str, options: &[&str]) -> Result<i32> {
    let selection = match options {
        [] => Selection::Default,
        ["--all"] => Selection::All,
        ["--last", count] => {
            let count: usize = count.parse().context("无效的 --last 轮数")?;
            ensure!(count > 0, "--last 必须大于 0");
            Selection::Last(count)
        }
        _ => bail!(
            "Usage: mt-foreman transcript <任务名> [--last N | --all]\n{}",
            super::USAGE
        ),
    };
    let state = store.load(task)?;
    let path_str = state["ownerSession"]["transcriptPath"]
        .as_str()
        .or_else(|| state["transcriptPath"].as_str())
        .filter(|path| !path.is_empty())
        .with_context(|| format!("任务 {task} 没有关联的主会话记录路径"))?;
    let path = Path::new(path_str);
    ensure!(
        path.is_file(),
        "无法读取主会话记录文件（不存在或不可读）：{}",
        path.display()
    );
    let (turns, skipped) = extract_dialogue(path)?;
    let output = render_dialogue(task, path, &turns, skipped, &selection);
    let mut out = io::stdout().lock();
    out.write_all(output.as_bytes())?;
    out.flush()?;
    Ok(0)
}

/// Dialogue turns plus the number of records too large or malformed to read.
fn extract_dialogue(path: &Path) -> Result<(Vec<DialogueTurn>, usize)> {
    let file = File::open(path).with_context(|| format!("无法打开 {}", path.display()))?;
    if path.extension().and_then(|ext| ext.to_str()) == Some("zstd") {
        let decoder = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file))
            .map_err(|_| anyhow::anyhow!("无法解压 zstd 会话记录：{}", path.display()))?;
        read_stream(BufReader::new(decoder))
    } else {
        read_stream(BufReader::new(file))
    }
}

fn read_stream(mut reader: impl BufRead) -> Result<(Vec<DialogueTurn>, usize)> {
    let mut turns: Vec<DialogueTurn> = Vec::new();
    let mut skipped = 0;
    let mut line = Vec::new();
    let mut oversized = false;
    loop {
        let buf = reader.fill_buf()?;
        let eof = buf.is_empty();
        let lf = buf.iter().position(|&b| b == b'\n');
        let size = lf.unwrap_or(buf.len());
        if !oversized {
            oversized = line.len() + size > MAX_LINE_BYTES;
            if !oversized {
                line.extend_from_slice(&buf[..size]);
            }
        }
        let consumed = size + usize::from(lf.is_some());
        reader.consume(consumed);
        if lf.is_none() && !eof {
            continue;
        }
        if oversized {
            skipped += 1;
        } else if !line.is_empty() {
            let trimmed = line.strip_suffix(b"\r").unwrap_or(&line);
            match serde_json::from_slice::<Value>(trimmed) {
                Ok(row) => {
                    if let Some((role, text)) = parse_row(&row) {
                        append_message(&mut turns, role, text);
                    }
                }
                // A provider still writing its last line leaves a partial record at the end.
                Err(_) if !eof => skipped += 1,
                Err(_) => {}
            }
        }
        line.clear();
        oversized = false;
        if eof {
            break;
        }
    }
    Ok((turns, skipped))
}

fn append_message(turns: &mut Vec<DialogueTurn>, role: Role, text: String) {
    let text = canonical_text(&text);
    let text = git_context::redact(&text, &[]);
    let text = text.trim().to_owned();
    if text.is_empty() {
        return;
    }
    match role {
        Role::User => {
            if let Some(last) = turns.last_mut()
                && last.assistant_parts.is_empty()
            {
                if last.user_parts.last().map(String::as_str) != Some(text.as_str()) {
                    last.user_parts.push(text);
                }
                return;
            }
            let index = turns.len() + 1;
            turns.push(DialogueTurn {
                index,
                user_parts: vec![text],
                assistant_parts: Vec::new(),
            });
        }
        Role::Assistant => {
            if let Some(last) = turns.last_mut() {
                if last.assistant_parts.last().map(String::as_str) != Some(text.as_str()) {
                    last.assistant_parts.push(text);
                }
            }
        }
    }
}

fn parse_row(row: &Value) -> Option<(Role, String)> {
    let (role, content) = if matches!(row["type"].as_str(), Some("user" | "assistant"))
        && row["message"].is_object()
    {
        if is_claude_auxiliary(row) {
            return None;
        }
        let role = match (row["type"].as_str(), row["message"]["role"].as_str()) {
            (Some("user"), Some("user")) => Role::User,
            (Some("assistant"), Some("assistant")) => Role::Assistant,
            _ => return None,
        };
        (role, &row["message"]["content"])
    } else if row["type"] == "response_item" && row["payload"]["type"] == "message" {
        let role = match row["payload"]["role"].as_str()? {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            _ => return None,
        };
        (role, &row["payload"]["content"])
    } else if matches!(
        row["type"].as_str(),
        Some("user/message" | "assistant/message")
    ) {
        let role = if row["type"] == "user/message" {
            Role::User
        } else {
            Role::Assistant
        };
        (role, &row["data"]["content"])
    } else if row["type"] == "USER_INPUT" || row["source"] == "USER_EXPLICIT" {
        (Role::User, &row["content"])
    } else if row["type"] == "PLANNER_RESPONSE" || row["source"] == "MODEL" {
        (Role::Assistant, &row["content"])
    } else {
        return None;
    };

    let text = extract_content(content)?;
    Some((role, text))
}

fn is_claude_auxiliary(row: &Value) -> bool {
    [
        "isMeta",
        "isCompactSummary",
        "isSidechain",
        "is_sidechain",
        "isApiErrorMessage",
    ]
    .iter()
    .any(|key| row[*key] == true)
}

fn extract_content(content: &Value) -> Option<String> {
    if let Some(text) = content.as_str() {
        let trimmed = text.trim();
        return (!trimmed.is_empty() && !is_system_noise(trimmed)).then(|| trimmed.to_owned());
    }
    let blocks = content.as_array()?;
    let mut parts = Vec::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("image" | "input_image") => {
                if let Some(path) = image_block_path(block) {
                    parts.push(format!("[附图: {path}]"));
                } else {
                    parts.push("[附图（内联图片）]".to_owned());
                }
            }
            Some("text" | "input_text" | "output_text") | None => {
                if let Some(text) = block["text"].as_str() {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() && !is_system_noise(trimmed) {
                        parts.push(trimmed.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn image_block_path(block: &Value) -> Option<&str> {
    [
        &block["source"]["path"],
        &block["source"]["file_path"],
        &block["path"],
        &block["file_path"],
        &block["image_url"]["url"],
        &block["image_url"],
    ]
    .into_iter()
    .find_map(Value::as_str)
    .map(str::trim)
    .filter(|value| {
        !value.is_empty()
            && !value.starts_with("data:")
            && (value.starts_with('/') || value.starts_with("file://") || value.contains(":\\"))
    })
}

fn is_system_noise(text: &str) -> bool {
    [
        "<task-notification>",
        "<system-reminder>",
        "<SYSTEM_MESSAGE>",
        "<command-name>",
        "<local-command-stdout>",
        "<local-command-caveat>",
        "<bash-stdout>",
        "<bash-stderr>",
        "<environment_context>",
        "# AGENTS.md instructions",
        "<permissions instructions>",
        "[SYSTEM NOTIFICATION - NOT USER INPUT]",
    ]
    .iter()
    .any(|prefix| text.trim_start().starts_with(prefix))
}

fn render_dialogue(
    task: &str,
    path: &Path,
    turns: &[DialogueTurn],
    skipped: usize,
    selection: &Selection,
) -> String {
    let total = turns.len();
    let mut out = String::new();
    out.push_str(&format!("# 主会话原始对话脉络（任务：{task}）\n"));
    out.push_str(&format!("- 来源记录：{}\n", path.display()));
    if skipped > 0 {
        out.push_str(&format!(
            "- 注意：有 {skipped} 条记录过大或无法解析，已跳过，其中可能有用户原话（例如带多张截图的那一轮）。拿不准时用 ask 向发起方核对。\n"
        ));
    }
    if total == 0 {
        out.push_str("- 未在记录中解析到用户对话轮次（可能为空会话或暂不支持的格式）。\n");
        return out;
    }

    let (indices, omitted, scope_label): (Vec<usize>, Option<(usize, usize)>, String) =
        match selection {
            Selection::All => ((0..total).collect(), None, format!("全部 {total} 轮")),
            Selection::Last(n) => {
                let start = total.saturating_sub(*n);
                let label = if start == 0 {
                    format!("全部 {total} 轮")
                } else {
                    format!("最近 {} 轮（共 {total} 轮）", total - start)
                };
                ((start..total).collect(), None, label)
            }
            Selection::Default => {
                if total <= DEFAULT_INLINE_LIMIT {
                    ((0..total).collect(), None, format!("全部 {total} 轮"))
                } else {
                    let tail_start = total - DEFAULT_RECENT_TURNS;
                    let mut indices = vec![0];
                    indices.extend(tail_start..total);
                    (
                        indices,
                        Some((2, tail_start)),
                        format!(
                            "第 1 轮 + 最近 {DEFAULT_RECENT_TURNS} 轮（共 {total} 轮，查看全部请加 --all）"
                        ),
                    )
                }
            }
        };

    out.push_str(&format!("- 展示范围：{scope_label}\n"));
    out.push_str(
        "- 说明：已自动过滤工具调用输出与系统提示噪音；前期被用户否决或改口的想法以用户后续确认为准。如发现交代书遗漏或压缩了用户原意，请直接用 `mt-foreman ask` 与发起方核对。\n\n",
    );

    for (pos, &idx) in indices.iter().enumerate() {
        if pos == 1
            && let Some((from, to)) = omitted
            && from <= to
        {
            let skipped = to - from + 1;
            out.push_str(&format!(
                "……（已省略第 {from}–{to} 轮，共 {skipped} 轮；运行 `mt-foreman transcript {task} --all` 可查看完整脉络）……\n\n"
            ));
        }
        let turn = &turns[idx];
        out.push_str(&format!("### 第 {} 轮 · 用户原话\n", turn.index));
        let user_text = turn.user_parts.join("\n\n");
        out.push_str(&fit_text(&user_text, USER_CHAR_CAP, true, "…", "…"));
        out.push('\n');
        if !turn.assistant_parts.is_empty() {
            out.push_str("\n**主会话回复：**\n");
            let assistant_text = compact_assistant(&turn.assistant_parts);
            out.push_str(&fit_text(
                &assistant_text,
                ASSISTANT_CHAR_CAP,
                true,
                "…",
                "…",
            ));
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

fn compact_assistant(parts: &[String]) -> String {
    if parts.len() <= 2 {
        return parts.join("\n\n");
    }
    let first = &parts[0];
    let last = &parts[parts.len() - 1];
    format!(
        "{first}\n\n（中间省略 {} 段过程播报）\n\n{last}",
        parts.len() - 2
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_user_intent_images_and_strips_tool_noise_across_providers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude.jsonl");
        let rows = [
            json!({"type":"user","message":{"role":"user","content":[
                {"type":"text","text":"<system-reminder>ignore me</system-reminder>"},
                {"type":"image","source":{"type":"file","path":"/tmp/mock.png"}},
                {"type":"text","text":"请严格按照这个 mockup 来做，不要擅自砍功能"}
            ]}}),
            json!({"type":"assistant","message":{"role":"assistant","content":[
                {"type":"thinking","thinking":"internal thought"},
                {"type":"tool_use","id":"t1","name":"Read","input":{"file_path":"a.rs"}},
                {"type":"text","text":"收到，我会先看 mockup 再派活。"}
            ]}}),
            json!({"type":"user","message":{"role":"user","content":[
                {"type":"tool_result","tool_use_id":"t1","content":"huge 5MB file dump"}
            ]}}),
            json!({"type":"user","isMeta":true,"message":{"role":"user","content":"meta noise"}}),
            json!({"type":"user","message":{"role":"user","content":"用 api_key=super-secret-123 测试"}}),
            json!({"type":"assistant","message":{"role":"assistant","content":"好的，已确认方案。"}}),
        ];
        std::fs::write(
            &path,
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let (turns, skipped) = extract_dialogue(&path).unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(skipped, 0);
        let rendered = render_dialogue("demo", &path, &turns, skipped, &Selection::Default);
        assert!(rendered.contains("[附图: /tmp/mock.png]"));
        assert!(rendered.contains("请严格按照这个 mockup 来做，不要擅自砍功能"));
        assert!(rendered.contains("收到，我会先看 mockup 再派活。"));
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains("super-secret-123"));
        assert!(!rendered.contains("huge 5MB file dump"));
        assert!(!rendered.contains("internal thought"));
        assert!(!rendered.contains("ignore me"));
        assert!(!rendered.contains("meta noise"));
    }

    #[test]
    fn default_selection_keeps_first_goal_and_latest_twelve_turns() {
        let turns: Vec<DialogueTurn> = (1..=20)
            .map(|i| DialogueTurn {
                index: i,
                user_parts: vec![format!("用户诉求 {i}")],
                assistant_parts: vec![format!("回复 {i}")],
            })
            .collect();
        let rendered = render_dialogue(
            "long-task",
            Path::new("/tmp/x.jsonl"),
            &turns,
            0,
            &Selection::Default,
        );
        assert!(rendered.contains("### 第 1 轮 · 用户原话"));
        assert!(rendered.contains("已省略第 2–8 轮，共 7 轮"));
        assert!(rendered.contains("### 第 9 轮 · 用户原话"));
        assert!(rendered.contains("### 第 20 轮 · 用户原话"));
        assert!(!rendered.contains("### 第 5 轮 · 用户原话"));

        let last_two = render_dialogue(
            "long-task",
            Path::new("/tmp/x.jsonl"),
            &turns,
            0,
            &Selection::Last(2),
        );
        assert!(!last_two.contains("### 第 1 轮 · 用户原话"));
        assert!(last_two.contains("### 第 19 轮 · 用户原话"));
        assert!(last_two.contains("### 第 20 轮 · 用户原话"));
        assert!(!last_two.contains("已跳过"));
    }

    #[test]
    fn unreadable_records_are_reported_instead_of_silently_dropped() {
        let user = |text: &str| {
            json!({"type":"user","message":{"role":"user","content":text}}).to_string()
        };
        // A broken record in the middle is reported; a partial last line is a write in progress.
        let text = format!(
            "{}\n{{\"type\":\"user\",\"mess\n{}\n{{\"type\":",
            user("第一轮"),
            user("第二轮")
        );
        let (turns, skipped) = read_stream(text.as_bytes()).unwrap();
        assert_eq!(turns.len(), 1, "consecutive user rows merge into one turn");
        assert_eq!(skipped, 1);
        let rendered = render_dialogue(
            "demo",
            Path::new("/tmp/x.jsonl"),
            &turns,
            skipped,
            &Selection::Default,
        );
        assert!(rendered.contains("有 1 条记录过大或无法解析"));
    }
}
