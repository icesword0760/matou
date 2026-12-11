use std::{
    fs::File,
    collections::VecDeque,
    io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom},
    path::Path,
};

use serde_json::Value;

use super::rescue;

pub(crate) const CONVERSATION_BUDGET: usize = 7_000;
pub(crate) const HANDOFF_LIMIT: usize = 14_000;
const FIRST_TARGET_LIMIT: usize = 1_200;
const MESSAGE_LIMIT: usize = 1_600;
const RECENT_TURNS: usize = 6;
const MAX_LINE_BYTES: usize = 512 * 1024;
const FAST_SAMPLE_THRESHOLD: u64 = 4 * 1024 * 1024;
const FAST_HEAD_BYTES: usize = 2 * 1024 * 1024;
const FAST_TAIL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TranscriptExcerpt {
    pub transcript_path: Option<String>,
    pub turn_count: usize,
    pub included_turns: usize,
    pub text: String,
    pub unavailable: bool,
    pub warnings: Vec<String>,
    pub redaction_count: usize,
}

#[derive(Clone, Debug, Default)]
struct Turn {
    user: String,
    assistant: Option<String>,
}

pub(crate) fn extract(
    provider: &str,
    provider_session_id: Option<&str>,
    path: Option<&Path>,
    secrets: &[String],
    english: bool,
) -> TranscriptExcerpt {
    let mut result = TranscriptExcerpt::default();
    // The caller owns path redaction and its count. Keeping this raw here
    // avoids counting the same path once in the extractor and again in the
    // final Markdown assembly.
    result.transcript_path = path.map(|path| path.to_string_lossy().into_owned());
    let Some(path) = path else {
        result.unavailable = true;
        result.warnings.push(if english {
            "The provider transcript is not available yet".into()
        } else {
            "原厂会话记录尚未落盘，已降级为运行时观察值".into()
        });
        return result;
    };

    let file = match File::open(path) {
        Ok(file) => file,
        Err(_) => {
            result.unavailable = true;
            result.warnings.push(if english {
                "The provider transcript could not be read".into()
            } else {
                "原厂会话记录暂时无法读取，已降级为运行时观察值".into()
            });
            return result;
        }
    };
    let fast_sampled = path
        .metadata()
        .map(|metadata| metadata.len() > FAST_SAMPLE_THRESHOLD)
        .unwrap_or(false);
    let mut first: Option<Turn> = None;
    let mut recent = VecDeque::with_capacity(RECENT_TURNS);
    let mut turn_count = 0;
    let read = match read_rows(path, file, |row| {
        let Some((role, text)) = visible_message(provider, &row) else {
            return;
        };
        let redacted = rescue::redact(&text, secrets);
        result.redaction_count += redaction_delta(&text, &redacted);
        if redacted.trim().is_empty() {
            return;
        }
        match role {
            Role::User => {
                let turn = Turn {
                    user: truncate(&redacted, MESSAGE_LIMIT),
                    assistant: None,
                };
                if first.is_none() {
                    first = Some(turn);
                } else {
                    recent.push_back(turn);
                    while recent.len() > RECENT_TURNS {
                        recent.pop_front();
                    }
                }
                turn_count += 1;
            }
            Role::Assistant => {
                if let Some(turn) = recent.back_mut() {
                    turn.assistant = Some(truncate(&redacted, MESSAGE_LIMIT));
                } else if let Some(first) = first.as_mut() {
                    first.assistant = Some(truncate(&redacted, MESSAGE_LIMIT));
                }
            }
        }
    }) {
        Ok(read) => read,
        Err(_) => {
            result.unavailable = true;
            result.warnings.push(if english {
                "The provider transcript could not be read".into()
            } else {
                "原厂会话记录暂时无法读取，已降级为运行时观察值".into()
            });
            return result;
        }
    };
    if read.trailing_incomplete {
        result.warnings.push(if english {
            "Incomplete trailing transcript data was skipped; truncated to the last stable turn."
                .into()
        } else {
            "原厂记录末尾有未写完数据，已截取至上一稳定轮次".into()
        });
    }
    if read.skipped_lines || read.oversized_lines {
        result.warnings.push(if english {
            "Unreadable transcript rows were skipped while preserving stable turns.".into()
        } else {
            "原厂记录中有无法读取的行，已跳过并保留稳定轮次".into()
        });
    }
    if fast_sampled {
        result.warnings.push(if english {
            format!(
                "Large transcript fast-sampled from head and tail; middle turns were omitted. Read the source session by provider id {}.",
                provider_session_id.unwrap_or("unavailable")
            )
        } else {
            format!(
                "会话记录较大，已快速采样首尾轮次，中间轮次已省略，可按原厂会话 ID {} 只读回查。",
                provider_session_id.unwrap_or("不可用")
            )
        });
    }

    result.turn_count = turn_count;
    let Some(first) = first else {
        result.unavailable = true;
        result.warnings.push(if english {
            "No readable user or assistant turns were found".into()
        } else {
            "原厂记录中没有可读的用户或助手轮次".into()
        });
        return result;
    };
    let omitted = turn_count.saturating_sub(1 + recent.len());
    let mut used = 0;
    let mut sections = Vec::new();
    let selected = std::iter::once(&first).chain(recent.iter());
    for (position, turn) in selected.enumerate() {
        let mut section = String::new();
        if position == 0 {
            section.push_str(if english {
                "### Original goal\n"
            } else {
                "### 原始目标\n"
            });
            section.push_str(&truncate(&turn.user, FIRST_TARGET_LIMIT));
        } else {
            section.push_str(&format!(
                "### {}\n",
                if english {
                    "Recent turn"
                } else {
                    "近期轮次"
                }
            ));
            section.push_str(if english { "User: " } else { "用户：" });
            section.push_str(&truncate(&turn.user, MESSAGE_LIMIT));
            if let Some(answer) = &turn.assistant {
                section.push('\n');
                section.push_str(if english { "Assistant: " } else { "助手：" });
                section.push_str(&truncate(answer, MESSAGE_LIMIT));
            }
        }
        let remaining = CONVERSATION_BUDGET.saturating_sub(used);
        if remaining == 0 {
            break;
        }
        section.truncate(section.floor_char_boundary(section.len().min(remaining)));
        used += section.len();
        sections.push(section);
    }
    result.included_turns = sections.len();
    result.text = sections.join("\n\n");
    if omitted > 0 && !fast_sampled {
        result.warnings.push(if english {
            format!(
                "{} middle conversation turns were omitted. Read the source session by provider id {}.",
                omitted,
                provider_session_id.unwrap_or("unavailable")
            )
        } else {
            format!(
                "中间 {} 轮对话已省略，可按原厂会话 ID {} 只读回查。",
                omitted,
                provider_session_id.unwrap_or("不可用")
            )
        });
    }
    result
}

#[derive(Clone, Copy)]
enum Role {
    User,
    Assistant,
}

struct ReadRows {
    skipped_lines: bool,
    oversized_lines: bool,
    trailing_incomplete: bool,
}

fn read_rows(
    path: &Path,
    file: File,
    on_row: impl FnMut(Value),
) -> io::Result<ReadRows> {
    if path.extension().and_then(|ext| ext.to_str()) == Some("zstd") {
        use ruzstd::decoding::StreamingDecoder;
        let source = BufReader::new(file);
        let decoder = StreamingDecoder::new(source)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid zstd"))?;
        read_json_lines(BufReader::new(decoder), on_row)
    } else if file.metadata()?.len() > FAST_SAMPLE_THRESHOLD {
        read_large_sample(file, on_row)
    } else {
        read_json_lines(BufReader::new(file), on_row)
    }
}

fn read_large_sample(mut file: File, mut on_row: impl FnMut(Value)) -> io::Result<ReadRows> {
    let length = file.metadata()?.len();
    let head_len = (length as usize).min(FAST_HEAD_BYTES);
    let mut head = vec![0; head_len];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut head)?;
    let mut head_result = read_json_lines(BufReader::new(Cursor::new(head)), &mut on_row)?;

    let tail_len = (length as usize).min(FAST_TAIL_BYTES);
    file.seek(SeekFrom::End(-(tail_len as i64)))?;
    let mut tail = vec![0; tail_len];
    file.read_exact(&mut tail)?;
    if length > tail_len as u64 {
        if let Some(newline) = tail.iter().position(|byte| *byte == b'\n') {
            tail.drain(..=newline);
        } else {
            tail.clear();
        }
    }
    let tail_result = read_json_lines(BufReader::new(Cursor::new(tail)), &mut on_row)?;
    head_result.skipped_lines |= tail_result.skipped_lines;
    head_result.oversized_lines |= tail_result.oversized_lines;
    head_result.trailing_incomplete |= tail_result.trailing_incomplete;
    Ok(head_result)
}

fn read_json_lines<R: BufRead>(
    mut reader: R,
    mut on_row: impl FnMut(Value),
) -> io::Result<ReadRows> {
    let mut line = Vec::with_capacity(8 * 1024);
    let mut skipped_lines = false;
    let mut oversized_lines = false;
    let mut trailing_incomplete = false;

    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            if !line.is_empty() {
                process_json_line(
                    &line,
                    false,
                    &mut on_row,
                    &mut skipped_lines,
                    &mut oversized_lines,
                    &mut trailing_incomplete,
                );
            }
            break;
        }
        let newline = buffer.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(buffer.len(), |index| index + 1);
        if line.len() <= MAX_LINE_BYTES {
            let remaining = MAX_LINE_BYTES + 1 - line.len();
            line.extend_from_slice(&buffer[..consumed.min(remaining)]);
            if consumed > remaining {
                oversized_lines = true;
                line.clear();
                line.push(b'\n');
            }
        }
        reader.consume(consumed);
        if newline.is_some() {
            let oversized = line.len() > MAX_LINE_BYTES;
            process_json_line(
                &line,
                true,
                &mut on_row,
                &mut skipped_lines,
                &mut oversized_lines,
                &mut trailing_incomplete,
            );
            if oversized {
                oversized_lines = true;
            }
            line.clear();
        }
    }

    Ok(ReadRows {
        skipped_lines,
        oversized_lines,
        trailing_incomplete,
    })
}

fn process_json_line(
    line: &[u8],
    terminated: bool,
    on_row: &mut impl FnMut(Value),
    skipped_lines: &mut bool,
    oversized_lines: &mut bool,
    trailing_incomplete: &mut bool,
) {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.iter().all(u8::is_ascii_whitespace) {
        return;
    }
    if line.len() > MAX_LINE_BYTES {
        *oversized_lines = true;
        if !terminated {
            *trailing_incomplete = true;
        }
        return;
    }
    match serde_json::from_slice(line) {
        Ok(row) => on_row(row),
        Err(_) if !terminated => *trailing_incomplete = true,
        Err(_) => *skipped_lines = true,
    }
}

fn visible_message(provider: &str, row: &Value) -> Option<(Role, String)> {
    let (role, content) = match provider {
        "antigravity" => {
            if row["type"] == "USER_INPUT" || row["source"] == "USER_EXPLICIT" {
                (Role::User, &row["content"])
            } else if row["type"] == "PLANNER_RESPONSE" || row["source"] == "MODEL" {
                (Role::Assistant, &row["content"])
            } else {
                return None;
            }
        }
        "dsh" => {
            let role = match row["type"].as_str()? {
                "user/message" => Role::User,
                "assistant/message" => Role::Assistant,
                _ => return None,
            };
            (role, &row["data"]["content"])
        }
        "codex" => {
            let payload = &row["payload"];
            if row["type"] != "response_item" || payload["type"] != "message" {
                return None;
            }
            let role = match payload["role"].as_str()? {
                "user" => Role::User,
                "assistant" => Role::Assistant,
                _ => return None,
            };
            (role, &payload["content"])
        }
        _ => {
            let role = match row["type"].as_str()? {
                "user" if row["message"]["role"] == "user" => Role::User,
                "assistant" if row["message"]["role"] == "assistant" => Role::Assistant,
                _ => return None,
            };
            if row["isMeta"] == true
                || row["isCompactSummary"] == true
                || row["isSidechain"] == true
                || row["is_sidechain"] == true
                || row["isApiErrorMessage"] == true
            {
                return None;
            }
            (role, &row["message"]["content"])
        }
    };
    let text = content.as_str().map(str::to_owned).or_else(|| {
        content.as_array().map(|blocks| {
            blocks
                .iter()
                .filter(|block| {
                    matches!(
                        block["type"].as_str(),
                        Some("text" | "input_text" | "output_text")
                    ) || block.get("type").is_none()
                })
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n")
        })
    })?;
    let text = text.trim().to_owned();
    if text.is_empty() || is_system_noise(&text) {
        None
    } else {
        Some((role, text))
    }
}

fn is_system_noise(text: &str) -> bool {
    [
        "<task-notification>",
        "<system-reminder>",
        "<SYSTEM_MESSAGE>",
        "<command-name>",
        "<local-command-stdout>",
        "<local-command-caveat>",
        "<environment_context>",
        "# AGENTS.md instructions",
        "<permissions instructions>",
        "[SYSTEM NOTIFICATION - NOT USER INPUT]",
    ]
    .iter()
    .any(|prefix| text.trim_start().starts_with(prefix))
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let head = limit * 2 / 3;
    let tail = limit.saturating_sub(head);
    let start: String = text.chars().take(head).collect();
    let end: String = text
        .chars()
        .rev()
        .take(tail)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    format!("{start}\n…\n{end}")
}

fn redaction_delta(original: &str, redacted: &str) -> usize {
    redacted
        .matches("[REDACTED]")
        .count()
        .saturating_sub(original.matches("[REDACTED]").count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write};

    #[test]
    fn extracts_first_goal_recent_turns_and_omission_warning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let mut rows = Vec::new();
        for index in 0..9 {
            rows.push(serde_json::json!({"type":"user","message":{"role":"user","content":format!("goal {index}")}}));
            rows.push(serde_json::json!({"type":"assistant","message":{"role":"assistant","content":format!("answer {index}")}}));
        }
        fs::write(
            &path,
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let excerpt = extract("claude-code", Some("provider-1"), Some(&path), &[], false);
        assert_eq!(excerpt.turn_count, 9);
        assert!(excerpt.text.contains("goal 0"));
        assert!(excerpt.text.contains("goal 8"));
        assert!(
            excerpt
                .warnings
                .iter()
                .any(|warning| warning.contains("中间"))
        );
    }

    #[test]
    fn unreadable_transcript_is_a_degraded_result() {
        let excerpt = extract(
            "codex",
            None,
            Some(Path::new("/missing/session.jsonl")),
            &[],
            true,
        );
        assert!(excerpt.unavailable);
        assert!(!excerpt.warnings.is_empty());
    }

    #[test]
    fn all_four_provider_shapes_are_read_without_writing_the_source() {
        let dir = tempfile::tempdir().unwrap();
        let fixtures = [
            (
                "claude-code",
                "claude.jsonl",
                vec![
                    serde_json::json!({"type":"user","message":{"role":"user","content":"Claude goal"}}),
                    serde_json::json!({"type":"assistant","message":{"role":"assistant","content":"Claude conclusion"}}),
                ],
            ),
            (
                "codex",
                "codex.jsonl",
                vec![
                    serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":"Codex goal"}}),
                    serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"text":"Codex conclusion"}]}}),
                ],
            ),
            (
                "antigravity",
                "antigravity.jsonl",
                vec![
                    serde_json::json!({"type":"USER_INPUT","content":"Antigravity goal"}),
                    serde_json::json!({"type":"PLANNER_RESPONSE","content":"Antigravity conclusion"}),
                ],
            ),
            (
                "dsh",
                "dsh.jsonl",
                vec![
                    serde_json::json!({"type":"user/message","data":{"content":[{"text":"DSH goal"}]}}),
                    serde_json::json!({"type":"assistant/message","data":{"content":[{"text":"DSH conclusion"}]}}),
                ],
            ),
        ];
        for (provider, filename, rows) in fixtures {
            let path = dir.path().join(filename);
            fs::write(
                &path,
                rows.iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
            .unwrap();
            let before = fs::read(&path).unwrap();
            let excerpt = extract(provider, Some("provider-session"), Some(&path), &[], false);
            assert!(!excerpt.unavailable, "{provider}");
            assert!(excerpt.text.contains("goal"), "{provider}");
            assert_eq!(fs::read(&path).unwrap(), before, "{provider}");
        }
    }

    #[test]
    fn transcript_credentials_are_redacted_and_counted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(
            &path,
            serde_json::json!({"type":"user","message":{"role":"user","content":"use api_key=secret-value"}}).to_string(),
        )
        .unwrap();
        let excerpt = extract("claude-code", None, Some(&path), &[], false);
        assert!(excerpt.text.contains("[REDACTED]"));
        assert_eq!(excerpt.redaction_count, 1);
    }

    #[test]
    fn filters_provider_system_rows_and_non_text_blocks_from_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("claude-mixed.jsonl");
        let rows = [
            serde_json::json!({"type":"user","message":{"role":"user","content":"real goal"}}),
            serde_json::json!({"type":"user","message":{"role":"user","content":"<task-notification>background result</task-notification>"}}),
            serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"hidden"}]}}),
            serde_json::json!({"type":"user","message":{"role":"user","content":"<system-reminder>hidden</system-reminder>"}}),
            serde_json::json!({"type":"assistant","message":{"role":"assistant","content":"real answer"}}),
            serde_json::json!({"type":"developer","payload":{"role":"developer","content":"hidden"}}),
        ];
        fs::write(
            &path,
            rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let excerpt = extract("claude-code", None, Some(&path), &[], false);
        assert_eq!(excerpt.turn_count, 1);
        assert!(excerpt.text.contains("real goal"));
        assert!(!excerpt.text.contains("background result"));
        assert!(!excerpt.text.contains("system-reminder"));
    }

    #[test]
    fn filters_antigravity_system_message_and_codex_developer_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.jsonl");
        let rows = [
            serde_json::json!({"type":"USER_INPUT","content":"real goal"}),
            serde_json::json!({"type":"SYSTEM_MESSAGE","content":"hidden"}),
            serde_json::json!({"type":"GENERIC","content":"hidden"}),
            serde_json::json!({"type":"PLANNER_RESPONSE","content":"answer"}),
        ];
        fs::write(
            &path,
            rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n"),
        )
        .unwrap();
        let excerpt = extract("antigravity", None, Some(&path), &[], false);
        assert_eq!(excerpt.turn_count, 1);
        assert!(excerpt.text.contains("real goal"));
        assert!(!excerpt.text.contains("hidden"));
    }

    #[test]
    fn streams_transcripts_larger_than_eight_megabytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large-session.jsonl");
        let mut file = fs::File::create(&path).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": "original goal"}
            })
        )
        .unwrap();
        let noise = "x".repeat(1_024);
        for index in 0..10_000 {
            writeln!(
                file,
                "{}",
                serde_json::json!({"type": "metadata", "index": index, "payload": noise})
            )
            .unwrap();
        }
        for index in 0..8 {
            writeln!(
                file,
                "{}",
                serde_json::json!({
                    "type": "user",
                    "message": {"role": "user", "content": format!("recent goal {index}")}
                })
            )
            .unwrap();
            writeln!(
                file,
                "{}",
                serde_json::json!({
                    "type": "assistant",
                    "message": {"role": "assistant", "content": format!("recent answer {index}")}
                })
            )
            .unwrap();
        }

        let excerpt = extract("claude-code", Some("large"), Some(&path), &[], false);
        assert!(!excerpt.unavailable);
        assert_eq!(excerpt.turn_count, 9);
        assert!(excerpt.text.contains("original goal"));
        assert!(excerpt.text.contains("recent goal 7"));
        assert!(excerpt
            .warnings
            .iter()
            .any(|warning| warning.contains("快速采样")));
    }

    #[test]
    fn skips_an_incomplete_trailing_jsonl_row() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("active-session.jsonl");
        let mut file = fs::File::create(&path).unwrap();
        writeln!(
            file,
            "{}",
            serde_json::json!({
                "type": "user",
                "message": {"role": "user", "content": "stable goal"}
            })
        )
        .unwrap();
        write!(
            file,
            "{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"still writing"
        )
        .unwrap();

        let excerpt = extract("claude-code", Some("active"), Some(&path), &[], false);
        assert!(!excerpt.unavailable);
        assert_eq!(excerpt.turn_count, 1);
        assert!(excerpt.text.contains("stable goal"));
        assert!(excerpt
            .warnings
            .iter()
            .any(|warning| warning == "原厂记录末尾有未写完数据，已截取至上一稳定轮次"));
    }
}
