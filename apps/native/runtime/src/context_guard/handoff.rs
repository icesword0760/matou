use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

use serde_json::Value;

use super::rescue;

pub(crate) const CONVERSATION_BUDGET: usize = 7_000;
pub(crate) const HANDOFF_LIMIT: usize = 14_000;
const FIRST_TARGET_LIMIT: usize = 1_200;
const MESSAGE_LIMIT: usize = 1_600;
const RECENT_TURNS: usize = 6;
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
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
    pub coverage_notes: Vec<String>,
    pub redaction_count: usize,
}

#[derive(Clone, Debug, Default)]
struct Turn {
    user: String,
    assistant: Option<String>,
}

#[derive(Default)]
struct Gaps {
    unknown: usize,
    user: usize,
}

enum Event {
    Row(Value),
    Gap,
    SampleBreak,
    Boundary,
}

pub(crate) fn extract(
    provider: &str,
    provider_session_id: Option<&str>,
    path: Option<&Path>,
    secrets: &[String],
    english: bool,
    source_busy: bool,
) -> TranscriptExcerpt {
    let mut result = TranscriptExcerpt {
        transcript_path: path.map(|p| p.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let mut first = None;
    let mut recent = VecDeque::<Turn>::new();
    let mut attached = false;
    let mut earliest_only = false;
    let mut sampled = false;
    let mut uncertain_boundary = false;
    let mut old_boundary = false;
    let mut gaps = Gaps::default();
    let mut old_gaps = 0;
    let mut accept = |event| {
        let row = match event {
            Event::Row(row) => row,
            Event::Boundary => {
                uncertain_boundary = true;
                gaps.unknown += 1;
                attached = false;
                return;
            }
            Event::Gap => {
                gaps.unknown += 1;
                attached = false;
                return;
            }
            Event::SampleBreak => {
                sampled = true;
                earliest_only = first.is_none();
                attached = false;
                return;
            }
        };
        let Some(message) = visible_message(provider, &row, english) else {
            return;
        };
        if message.text.is_empty() && message.missing_text {
            gaps.user += 1;
            attached = false;
            return;
        }
        let redacted = rescue::redact(&message.text, secrets);
        result.redaction_count += redaction_delta(&message.text, &redacted);
        let mut text = truncate(&redacted, MESSAGE_LIMIT - message.image_note.len());
        text.push_str(message.image_note);
        match message.role {
            Role::User => {
                old_gaps += gaps.unknown + gaps.user;
                old_boundary |= std::mem::take(&mut uncertain_boundary);
                gaps = Gaps {
                    user: usize::from(message.missing_text),
                    unknown: 0,
                };
                attached = true;
                let turn = Turn {
                    user: text,
                    assistant: None,
                };
                if first.is_none() {
                    first = Some(turn);
                } else {
                    recent.push_back(turn);
                    if recent.len() > RECENT_TURNS {
                        recent.pop_front();
                    }
                }
                result.turn_count += 1;
            }
            Role::Assistant if attached => {
                if let Some(turn) = recent.back_mut().or(first.as_mut()) {
                    turn.assistant = Some(text);
                }
            }
            Role::Assistant => {}
        }
    };
    let read = path.and_then(|p| read_rows(p, source_busy, &mut accept).ok());
    let Some(incomplete) = read else {
        result.unavailable = true;
        result.turn_count = 0;
        result.warnings.push(
            if path.is_none() {
                if english {
                    "The provider transcript is not available yet"
                } else {
                    "原厂会话记录尚未落盘，已降级为运行时观察值"
                }
            } else if english {
                "The provider transcript could not be read"
            } else {
                "原厂会话记录暂时无法读取，已降级为运行时观察值"
            }
            .into(),
        );
        return result;
    };
    if let Some(prefix) = incomplete {
        if provider == "claude-code" && known_non_user_tail(&prefix) {
            result.coverage_notes.push(
                if english {
                    "The final non-user record was incomplete."
                } else {
                    "末尾一条非用户记录未能读全。"
                }
                .into(),
            );
        } else {
            result.warnings.push(if english {
            "The last transcript record could not be read completely; the latest instruction may be missing. Preview the brief or add the instruction in the supplement box."
        } else {
            "最后一条记录没能读全，最近的要求可能没带上。请先预览交接单，或在补充框里写下要交代的事。"
        }.into());
        }
    }
    if gaps.unknown > 0 {
        result.warnings.push(match (english, gaps.unknown) {
            (true, 1) => "Some transcript content could not be read; the brief may be missing a request. Preview the brief to check.".into(),
            (false, 1) => "有内容没能读全，可能少带了要求；请预览交接单确认。".into(),
            (true, n) => format!("{n} transcript records could not be read; the brief may be missing a request. Preview the brief to check."),
            (false, n) => format!("有 {n} 处记录没能读全，可能少带了要求；请预览交接单确认。"),
        });
    }
    if gaps.user > 0 {
        result.warnings.push(match (english, gaps.user) {
            (true, 1) => "One user request could not be included in the brief. Write that request in the supplement box.".into(),
            (false, 1) => "有一条用户要求没能放进交接单，请在补充框写下这条要求。".into(),
            (true, n) => format!("{n} user requests could not be included in the brief. Write them in the supplement box."),
            (false, n) => format!("有 {n} 条用户要求没能放进交接单，请在补充框写下这些要求。"),
        });
    }
    if uncertain_boundary {
        result.coverage_notes.push(
            if english {
                "A record at the sampling boundary could not be completed."
            } else {
                "采样边界有记录未能读全。"
            }
            .into(),
        );
    }
    if old_gaps > 0 {
        result.coverage_notes.push(if english {
            format!(
                "{old_gaps} earlier transcript {} could not be read completely.",
                if old_gaps == 1 { "record" } else { "records" }
            )
        } else {
            format!("较早的对话中有 {old_gaps} 处记录没能读全。")
        });
    }
    if old_boundary && let Some(note) = result.coverage_notes.last_mut() {
        note.push_str(if english {
            " This includes the sampling boundary."
        } else {
            "其中包含采样边界处的记录。"
        });
    }
    let lookup = provider_session_id
        .filter(|s| !s.trim().is_empty())
        .map(|id| {
            if english {
                format!(" Look up provider session ID {id} for details.")
            } else {
                format!("可按原厂会话 ID {id} 回查。")
            }
        })
        .unwrap_or_default();
    if sampled {
        let note = match (english, earliest_only) {
            (false, false) => "原会话较大，只摘录了最初目标和最近对话；中间部分未随单发送。",
            (false, true) => "原会话较大，只摘录了首尾可读的对话；中间部分未随单发送。",
            (true, _) => {
                "Only the beginning and end of the large transcript were sampled. The middle was not sent."
            }
        };
        result.coverage_notes.push(format!("{note}{lookup}"));
    }
    let Some(first) = first else {
        result.unavailable = true;
        result.coverage_notes.push(
            if english {
                "No original conversation is available."
            } else {
                "没有可用的原对话。"
            }
            .into(),
        );
        return result;
    };
    let heading = match (english, earliest_only) {
        (true, true) => "### Earliest request read",
        (false, true) => "### 读到的最早要求",
        (true, false) => "### Original goal",
        (false, false) => "### 原始目标",
    };
    let first_limit = if recent.is_empty() {
        MESSAGE_LIMIT
    } else {
        FIRST_TARGET_LIMIT
    };
    let first_text = truncate_with_image(&first.user, first_limit, english);
    let opening = format!("{heading}\n{first_text}");
    let mut remaining = CONVERSATION_BUDGET - opening.len();
    let mut sections = VecDeque::new();
    for turn in recent.iter().rev() {
        let mut section = format!(
            "{}{}",
            if english {
                "### Recent turn\nUser: "
            } else {
                "### 近期轮次\n用户："
            },
            turn.user
        );
        if section.len() + 2 > remaining {
            break;
        }
        if let Some(answer) = &turn.assistant {
            let label = if english {
                "\nAssistant: "
            } else {
                "\n助手："
            };
            let space = remaining.saturating_sub(section.len() + 2 + label.len());
            if space >= 12 {
                section.push_str(label);
                section.push_str(&truncate(answer, space));
            }
        }
        remaining -= section.len() + 2;
        sections.push_front(section);
    }
    sections.push_front(opening);
    result.included_turns = sections.len();
    result.text = sections.into_iter().collect::<Vec<_>>().join("\n\n");
    let omitted = result.turn_count - result.included_turns;
    if omitted > 0 && !sampled {
        result.coverage_notes.push(if english {
            if omitted == 1 {
                format!("1 middle conversation turn was omitted.{lookup}")
            } else {
                format!("{omitted} middle conversation turns were omitted.{lookup}")
            }
        } else {
            format!(
                "中间 {omitted} 轮对话已省略{}{lookup}",
                if lookup.is_empty() { "。" } else { "，" }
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

// Only complete envelope fields and direct content-block types identify a row.
// Message text and nested tool payloads can contain the same strings.
fn known_non_user_tail(prefix: &[u8]) -> bool {
    use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
    #[derive(Default)]
    struct Envelope {
        user: bool,
        non_user: bool,
    }
    impl<'de> Visitor<'de> for &mut Envelope {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a transcript record")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut fields: M) -> Result<(), M::Error> {
            while let Some(key) = fields.next_key::<String>()? {
                match key.as_str() {
                    "type" => {
                        self.user = fields.next_value::<String>()? == "user";
                        self.non_user = !self.user;
                    }
                    "isMeta" | "isCompactSummary" | "isSidechain" | "is_sidechain"
                    | "isApiErrorMessage" => {
                        self.non_user = fields.next_value::<bool>()?;
                    }
                    _ => {
                        fields.next_value::<IgnoredAny>()?;
                    }
                }
                if self.non_user {
                    break;
                }
            }
            Ok(())
        }
    }
    let mut envelope = Envelope::default();
    let _ = serde_json::Deserializer::from_slice(prefix).deserialize_map(&mut envelope);
    envelope.non_user || (envelope.user && tool_result_tail(prefix))
}

// Return the value at a direct object key, even if that value is unfinished.
// Serde consumes each preceding value as a unit, including nested objects and
// escaped strings. Never search their contents for field names.
fn member_prefix<'a>(object: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let mut fields = object.trim_ascii_start().strip_prefix(b"{")?;
    loop {
        let mut key = serde_json::Deserializer::from_slice(fields).into_iter::<String>();
        let key_name = key.next()?.ok()?;
        let value = fields[key.byte_offset()..]
            .trim_ascii_start()
            .strip_prefix(b":")?
            .trim_ascii_start();
        if key_name == name {
            return Some(value);
        }
        let mut skipped =
            serde_json::Deserializer::from_slice(value).into_iter::<serde::de::IgnoredAny>();
        skipped.next()?.ok()?;
        fields = value[skipped.byte_offset()..]
            .trim_ascii_start()
            .strip_prefix(b",")?;
    }
}

fn tool_result_tail(prefix: &[u8]) -> bool {
    let Some(mut block) = member_prefix(prefix, "message")
        .and_then(|message| member_prefix(message, "content"))
        .and_then(|content| content.strip_prefix(b"["))
    else {
        return false;
    };
    loop {
        let kind = member_prefix(block, "type").and_then(|value| {
            serde_json::Deserializer::from_slice(value)
                .into_iter::<String>()
                .next()?
                .ok()
        });
        if kind.as_deref() != Some("tool_result") {
            return false;
        }
        let mut skipped =
            serde_json::Deserializer::from_slice(block).into_iter::<serde::de::IgnoredAny>();
        match skipped.next() {
            Some(Ok(_)) => {
                let rest = block[skipped.byte_offset()..].trim_ascii_start();
                // A comma starts a new block: establish its type independently.
                if let Some(next) = rest.strip_prefix(b",") {
                    block = next;
                } else {
                    return rest.is_empty() || rest.starts_with(b"]");
                }
            }
            Some(Err(err)) => return err.is_eof(),
            None => return false,
        }
    }
}

// Absolute offsets refer to the length of the original open file.
fn read_rows(path: &Path, busy: bool, mut emit: impl FnMut(Event)) -> io::Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    if path.extension().and_then(|s| s.to_str()) == Some("zstd") {
        let decoder = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid zstd"))?;
        return Ok(read_lines(BufReader::new(decoder), 0, &mut emit)?.map(|(_, line)| line));
    }
    let length = file.metadata()?.len();
    read_snapshot(file, path, length, busy, emit)
}

fn bytes_at(file: &mut File, start: u64, count: usize) -> io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = vec![0; count];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

// Scan in small blocks so a normal boundary costs at most one block per direction.
fn boundary(file: &mut File, from: u64, to: u64, backwards: bool) -> io::Result<Option<u64>> {
    let mut cursor = if backwards { to } else { from };
    while if backwards {
        cursor > from
    } else {
        cursor < to
    } {
        let start = if backwards {
            cursor.saturating_sub(8192).max(from)
        } else {
            cursor
        };
        let end = if backwards {
            cursor
        } else {
            (cursor + 8192).min(to)
        };
        let bytes = bytes_at(file, start, (end - start) as usize)?;
        let lf = if backwards {
            bytes.iter().rposition(|b| *b == b'\n')
        } else {
            bytes.iter().position(|b| *b == b'\n')
        };
        if let Some(i) = lf {
            return Ok(Some(start + i as u64 + 1));
        }
        cursor = if backwards { start } else { end };
    }
    Ok(None)
}

fn read_snapshot(
    mut file: File,
    path: &Path,
    length: u64,
    busy: bool,
    mut emit: impl FnMut(Event),
) -> io::Result<Option<Vec<u8>>> {
    let mut start = 0;
    if length > (FAST_HEAD_BYTES + FAST_TAIL_BYTES) as u64 {
        let h = FAST_HEAD_BYTES as u64;
        let t = length - FAST_TAIL_BYTES as u64;
        let max = MAX_LINE_BYTES as u64;
        let head = boundary(&mut file, h - 1, (h + max).min(length), false)?;
        let tail = boundary(&mut file, t.saturating_sub(max), t, true)?;
        let head_end = match head {
            Some(end) => end,
            None => {
                let last_lf = boundary(&mut file, 0, h, true)?.unwrap_or(0);
                // A complete, unterminated final JSON record has no LF to find.
                if length <= h + max && length - last_lf <= max {
                    length
                } else {
                    last_lf
                }
            }
        };
        let tail_start = tail.unwrap_or(t);
        if head_end < tail_start {
            file.seek(SeekFrom::Start(0))?;
            read_lines(BufReader::new((&mut file).take(head_end)), 0, &mut emit)?;
            emit(Event::SampleBreak);
            if head.is_none() {
                emit(Event::Boundary);
            }
            start = tail_start;
            if tail.is_none() {
                // Both probes can fall inside the same oversized record. Count it once.
                if head.is_some() {
                    emit(Event::Boundary);
                }
                start = boundary(&mut file, t, length, false)?.unwrap_or(length);
            }
        }
    }
    file.seek(SeekFrom::Start(start))?;
    let mut input = (&mut file).take(length - start);
    let partial = read_lines(BufReader::new(&mut input), start, &mut emit)?;
    if input.limit() != 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if let Some((offset, prefix)) = partial {
        if busy && let Ok(Some(row)) = retry_last(&mut file, path, length, offset, &prefix) {
            emit(Event::Row(row));
            return Ok(None);
        }
        return Ok(Some(prefix));
    }
    Ok(None)
}

fn retry_last(
    file: &mut File,
    path: &Path,
    length: u64,
    offset: u64,
    prefix: &[u8],
) -> io::Result<Option<Value>> {
    let current = file.metadata()?.len();
    if current <= length || !same_source(path, file)? {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(offset))?;
    let limit = (current - offset).min(MAX_LINE_BYTES as u64 + 3);
    let mut bytes = Vec::new();
    BufReader::new(file.take(limit)).read_until(b'\n', &mut bytes)?;
    let line = if let Some(line) = bytes.strip_suffix(b"\n") {
        line.strip_suffix(b"\r").unwrap_or(line)
    } else if bytes.len() as u64 == current - offset {
        &bytes
    } else {
        return Ok(None);
    };
    if line.len() > MAX_LINE_BYTES || !bytes.starts_with(prefix) || !same_source(path, file)? {
        return Ok(None);
    }
    Ok(serde_json::from_slice(line).ok())
}

#[cfg(unix)]
fn same_source(path: &Path, file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let a = file.metadata()?;
    let b = path.metadata()?;
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

#[cfg(windows)]
fn same_source(path: &Path, opened: &File) -> io::Result<bool> {
    use std::{ffi::c_void, mem::size_of, os::windows::io::AsRawHandle};

    #[derive(Default, PartialEq, Eq)]
    #[repr(C)]
    struct FileIdInfo {
        volume_serial_number: u64,
        file_id: [u8; 16],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            info: *mut FileIdInfo,
            size: u32,
        ) -> i32;
    }

    fn file_id(file: &File) -> io::Result<FileIdInfo> {
        const FILE_ID_INFO: i32 = 18;
        let mut info = FileIdInfo::default();
        // The handle is live and info has the layout and size of FILE_ID_INFO.
        let status = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FILE_ID_INFO,
                &mut info,
                size_of::<FileIdInfo>() as u32,
            )
        };
        if status == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(info)
        }
    }

    Ok(file_id(opened)? == file_id(&File::open(path)?)?)
}

// Retain at most one logical line plus its possible CR. Once over limit,
// discard through LF, including when the suffix happens to look like JSON.
fn read_lines(
    mut reader: impl BufRead,
    mut offset: u64,
    emit: &mut impl FnMut(Event),
) -> io::Result<Option<(u64, Vec<u8>)>> {
    let mut line = Vec::new();
    let mut oversized = false;
    let mut start = offset;
    loop {
        let buf = reader.fill_buf()?;
        let eof = buf.is_empty();
        let lf = buf.iter().position(|b| *b == b'\n');
        let size = lf.unwrap_or(buf.len());
        if !oversized {
            oversized = line.len() + size > MAX_LINE_BYTES + 1;
            if !oversized {
                line.extend_from_slice(&buf[..size]);
            }
        }
        let consumed = size + usize::from(lf.is_some());
        reader.consume(consumed);
        offset += consumed as u64;
        if lf.is_none() && !eof {
            continue;
        }
        let data = if lf.is_some() {
            line.strip_suffix(b"\r").unwrap_or(&line)
        } else {
            &line
        };
        if oversized || data.len() > MAX_LINE_BYTES {
            emit(Event::Gap);
        } else if !data.iter().all(u8::is_ascii_whitespace) {
            match serde_json::from_slice(data) {
                Ok(row) => emit(Event::Row(row)),
                Err(e)
                    if eof
                        && e.is_eof()
                        && std::str::from_utf8(data)
                            .err()
                            .is_none_or(|e| e.error_len().is_none()) =>
                {
                    return Ok(Some((start, line)));
                }
                Err(_) => emit(Event::Gap),
            }
        }
        if eof {
            return Ok(None);
        }
        start = offset;
        line.clear();
        oversized = false;
    }
}

struct Message {
    role: Role,
    text: String,
    image_note: &'static str,
    missing_text: bool,
}

fn visible_message(provider: &str, row: &Value, english: bool) -> Option<Message> {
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
    if provider == "claude-code"
        && matches!(role, Role::User)
        && let Some(blocks) = content.as_array()
    {
        let mut texts = Vec::new();
        let mut image = false;
        let mut missing_text = false;
        for block in blocks {
            match block["type"].as_str() {
                Some("image") => image = true,
                Some("text" | "input_text" | "output_text") | None => {
                    match block["text"].as_str() {
                        Some(s) if !s.trim().is_empty() && !is_system_noise(s) => texts.push(s),
                        None if block["type"] == "text" => missing_text = true,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        let mut text = texts.join("\n").trim().to_owned();
        let mut note = "";
        if image {
            if text.is_empty() {
                text = if english {
                    "(The user sent a screenshot; it is not attached.)"
                } else {
                    "（用户发了一张截图，交接单未附图）"
                }
                .into();
            } else {
                note = image_note(english);
            }
        }
        return (!text.is_empty() || missing_text).then_some(Message {
            role,
            text,
            image_note: note,
            missing_text,
        });
    }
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
        Some(Message {
            role,
            text,
            image_note: "",
            missing_text: false,
        })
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

fn image_note(english: bool) -> &'static str {
    if english {
        "\n(Original message included a screenshot; only text is included.)"
    } else {
        "\n（原消息含截图，交接单仅含文字）"
    }
}

fn truncate_with_image(text: &str, limit: usize, english: bool) -> String {
    let note = image_note(english);
    if let Some(body) = text.strip_suffix(note) {
        return truncate(body, limit - note.len()) + note;
    }
    truncate(text, limit)
}

fn truncate(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.into();
    }
    let marker = "\n…\n";
    let budget = limit - marker.len();
    let head = text.floor_char_boundary(budget * 2 / 3);
    let tail = text.ceil_char_boundary(text.len() - (budget - head));
    format!("{}{marker}{}", &text[..head], &text[tail..])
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
        let excerpt = extract(
            "claude-code",
            Some("provider-1"),
            Some(&path),
            &[],
            false,
            false,
        );
        assert_eq!(excerpt.turn_count, 9);
        assert!(excerpt.text.contains("goal 0"));
        assert!(excerpt.text.contains("goal 8"));
        assert!(
            excerpt
                .coverage_notes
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
            false,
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
            let excerpt = extract(
                provider,
                Some("provider-session"),
                Some(&path),
                &[],
                false,
                false,
            );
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
        let excerpt = extract("claude-code", None, Some(&path), &[], false, false);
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
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let excerpt = extract("claude-code", None, Some(&path), &[], false, false);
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
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
        let excerpt = extract("antigravity", None, Some(&path), &[], false, false);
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

        let excerpt = extract("claude-code", Some("large"), Some(&path), &[], false, false);
        assert!(!excerpt.unavailable);
        assert_eq!(excerpt.turn_count, 9);
        assert!(excerpt.text.contains("original goal"));
        assert!(excerpt.text.contains("recent goal 7"));
        assert!(
            excerpt
                .coverage_notes
                .iter()
                .any(|warning| warning.contains("中间部分未随单发送"))
        );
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

        let excerpt = extract(
            "claude-code",
            Some("active"),
            Some(&path),
            &[],
            false,
            false,
        );
        assert!(!excerpt.unavailable);
        assert_eq!(excerpt.turn_count, 1);
        assert!(excerpt.text.contains("stable goal"));
        assert!(
            excerpt
                .warnings
                .iter()
                .any(|warning| warning.starts_with("最后一条记录没能读全"))
        );
    }

    fn user(content: Value) -> String {
        serde_json::json!({"type":"user","message":{"role":"user","content":content}}).to_string()
    }

    #[test]
    fn screenshot_blocks_survive_filtering_without_image_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shots.jsonl");
        let photo =
            |data: &str| serde_json::json!({"type":"image","source":{"type":"base64","data":data}});
        let make = |data: &str| {
            user(serde_json::json!([
                {"type":"text","text":"<system-reminder>internal"}, photo(data),
                {"type":"text","text":"这啥意思 话也没说完"},photo(data), {"type":"text","text":"补一句"}
            ]))
        };
        let padding = 630_763 - make("").len();
        let row = make(&"A".repeat(padding / 2)) + &" ".repeat(padding % 2);
        assert_eq!(row.len(), 630_763);
        let mut rows = vec![
            row,
            user(serde_json::json!([photo("AAAA")])),
            user(serde_json::json!([{"type":"tool_result","content":[photo("AAAA")]}])),
        ];
        for flag in [
            "isMeta",
            "isCompactSummary",
            "isSidechain",
            "is_sidechain",
            "isApiErrorMessage",
        ] {
            let mut hidden: Value = serde_json::from_str(&rows[1]).unwrap();
            hidden[flag] = true.into();
            rows.push(hidden.to_string());
        }
        rows.push(
            serde_json::json!({"type":"api-request-blob","content":[photo("AAAA")]}).to_string(),
        );
        fs::write(&path, rows.join("\r\n")).unwrap();
        let e = extract("claude-code", None, Some(&path), &[], false, false);
        assert_eq!(e.included_turns, 2);
        assert!(
            e.text
                .contains("这啥意思 话也没说完\n补一句\n（原消息含截图，交接单仅含文字）")
        );
        assert!(e.text.contains("（用户发了一张截图，交接单未附图）"));
        assert_eq!(e.text.matches("原消息含截图").count(), 1);
        assert!(e.warnings.is_empty() && e.coverage_notes.is_empty());
        assert!(!format!("{e:?}").contains("AAAA"));
    }

    #[test]
    fn logical_line_limit_is_independent_of_buffer_splits_and_crlf() {
        let mut row = user("中文🙂".into());
        row.push_str(&" ".repeat(MAX_LINE_BYTES - row.len()));
        let data = format!(
            "{row}\r\n{row}x{}\r\n{}",
            user("suffix".into()),
            user("last".into())
        );
        for capacity in [4093, 8192, 65537] {
            let mut values = Vec::new();
            let partial = read_lines(
                BufReader::with_capacity(capacity, data.as_bytes()),
                0,
                &mut |event| match event {
                    Event::Row(v) => {
                        values.push(v["message"]["content"].as_str().unwrap().to_owned())
                    }
                    Event::Gap => values.push("gap".into()),
                    _ => panic!(),
                },
            )
            .unwrap();
            assert!(partial.is_none());
            assert_eq!(values, ["中文🙂", "gap", "last"]);
        }
        let mut utf8 = Vec::new();
        read_lines(
            BufReader::with_capacity(1, user("中文🙂".into()).as_bytes()),
            0,
            &mut |e| {
                if let Event::Row(v) = e {
                    utf8.push(v);
                }
            },
        )
        .unwrap();
        assert_eq!(utf8[0]["message"]["content"], "中文🙂");
    }

    #[test]
    fn whole_file_at_thresholds_and_overlapping_adjusted_windows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("windows.jsonl");
        for size in [
            FAST_TAIL_BYTES,
            FAST_HEAD_BYTES + FAST_TAIL_BYTES,
            FAST_HEAD_BYTES + FAST_TAIL_BYTES + 1,
        ] {
            let row = user("only once".into());
            fs::write(&path, format!("{}{}", row, " ".repeat(size - row.len()))).unwrap();
            let e = extract("claude-code", None, Some(&path), &[], false, false);
            assert_eq!(e.turn_count, 1);
            assert!(e.coverage_notes.is_empty() && e.warnings.is_empty());
        }
    }

    #[test]
    fn adjacent_or_overlapping_lf_ranges_do_not_duplicate_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("overlap.jsonl");
        let first = user("first".into());
        let last = user("last".into());
        for overlaps in [false, true] {
            let mut data = first.clone();
            data.push_str(
                &" ".repeat(FAST_HEAD_BYTES - first.len() - 1 + usize::from(overlaps) * 32),
            );
            data.push('\n');
            data.push_str(&last);
            data.push_str(&" ".repeat(FAST_HEAD_BYTES + FAST_TAIL_BYTES + 1 - data.len()));
            fs::write(&path, data).unwrap();
            let e = extract("claude-code", None, Some(&path), &[], false, false);
            assert_eq!((e.turn_count, e.included_turns), (2, 2));
            assert!(e.coverage_notes.is_empty() && e.warnings.is_empty());
        }
    }

    #[test]
    fn tool_only_transcript_has_a_neutral_explanation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tools.jsonl");
        fs::write(&path,user(serde_json::json!([{"type":"tool_result","content":[{"type":"image","source":{"data":"AAAA"}}]}]))).unwrap();
        let e = extract("claude-code", None, Some(&path), &[], false, false);
        assert!(e.unavailable && e.warnings.is_empty() && e.text.is_empty());
        assert_eq!(e.coverage_notes, ["没有可用的原对话。"]);
    }

    #[test]
    fn oversize_record_across_both_windows_is_one_gap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("giant.jsonl");
        let large = format!(
            "{}{}",
            "x".repeat(17 * 1024 * 1024),
            user("fake suffix".into())
        );
        let goal = user("goal".into());
        fs::write(&path, format!("{goal}\n{large}\n")).unwrap();
        let e = extract("claude-code", None, Some(&path), &[], false, false);
        assert_eq!(e.turn_count, 1);
        assert_eq!(e.warnings.len(), 1);
        assert!(e.warnings[0].starts_with("有内容没能读全"));
        assert!(!e.text.contains("fake"));
        fs::write(&path, format!("{large}\n{}", user("latest".into()))).unwrap();
        let e = extract("claude-code", None, Some(&path), &[], false, false);
        assert!(e.warnings.is_empty());
        assert!(e.coverage_notes.iter().any(|s| s.contains("1 处")));
        assert!(e.text.contains("读到的最早要求"));
    }

    #[test]
    fn gaps_break_assistant_association_and_only_recent_gaps_warn() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gaps.jsonl");
        let rows=[user("first".into()),user("second".into()),"!".into(),
            serde_json::json!({"type":"assistant","message":{"role":"assistant","content":"orphan"}}).to_string(),
            user("latest".into()),"bad".into(),"bad".into(),user(serde_json::json!([{"type":"text"}]))];
        fs::write(&path, rows.join("\n")).unwrap();
        let e = extract("claude-code", None, Some(&path), &[], false, false);
        assert!(!e.text.contains("orphan"));
        assert_eq!(e.warnings.len(), 2);
        assert!(e.warnings.iter().any(|s| s.contains("2 处")));
        assert!(e.warnings.iter().any(|s| s.contains("一条用户要求")));
        assert!(e.coverage_notes.iter().any(|s| s.contains("1 处")));
    }

    #[test]
    fn only_busy_growing_snapshots_retry_the_last_record() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("active.jsonl");
        let rows = format!("{}\n{}", user("stable".into()), user("latest".into()));
        let end = rows.len() - 3;
        for busy in [false, true] {
            for grows in [false, true] {
                fs::write(&path, &rows[..end]).unwrap();
                let file = File::open(&path).unwrap();
                if grows {
                    fs::OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .unwrap()
                        .write_all(rows[end..].as_bytes())
                        .unwrap();
                }
                let mut seen = Vec::new();
                let partial = read_snapshot(file, &path, end as u64, busy, |event| {
                    if let Event::Row(v) = event {
                        seen.push(v);
                    }
                })
                .unwrap();
                assert_eq!(partial.is_some(), !(busy && grows));
                assert_eq!(seen.len(), if partial.is_some() { 1 } else { 2 });
            }
        }
        let file = File::open(&path).unwrap();
        fs::rename(&path, dir.path().join("old")).unwrap();
        fs::write(&path, &rows).unwrap();
        assert!(
            read_snapshot(file, &path, end as u64, true, |_| {})
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn partial_internal_envelope_is_not_a_missing_request() {
        for (prefix, internal) in [
            (r#"{"type":"assistant","message":"unfinished"#, true),
            (
                r#"{"type":"user","isMeta":true,"message":"unfinished"#,
                true,
            ),
            (
                r#"{"message":{"type":"assistant"},"type":"user","content":"unfinished"#,
                false,
            ),
            (r#"{"type":"use"#, false),
        ] {
            assert_eq!(known_non_user_tail(prefix.as_bytes()), internal);
        }
    }

    #[test]
    fn incomplete_claude_blocks_warn_only_when_a_request_may_be_missing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tail.jsonl");
        let goal = user(serde_json::json!([{"type":"text","text":"real goal"}]));
        let warning = "最后一条记录没能读全，最近的要求可能没带上。请先预览交接单，或在补充框里写下要交代的事。";
        let coverage = "末尾一条非用户记录未能读全。";
        for (tail, expected_warning, expected_note) in [
            (
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"x"#,
                None,
                Some(coverage),
            ),
            (
                r#"{"type":"user","message":{"role":"user","content":[{"type":"text","text":"tool_result"#,
                Some(warning),
                None,
            ),
            (
                r#"{"type":"assistant","message":{"role":"assistant","content":"x"#,
                None,
                Some(coverage),
            ),
            (
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_res"#,
                Some(warning),
                None,
            ),
            (
                r#"{"type":"user","message":{"role":"user","content":[{"meta":{"type":"tool_result"},"text":"x"#,
                Some(warning),
                None,
            ),
            (
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"done"},{"type":"text","text":"x"#,
                Some(warning),
                None,
            ),
            (
                r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"done"}]}}"#,
                None,
                None,
            ),
        ] {
            fs::write(&path, format!("{goal}\n{tail}")).unwrap();
            let excerpt = extract("claude-code", None, Some(&path), &[], false, false);
            assert_eq!(
                excerpt.warnings,
                expected_warning.into_iter().collect::<Vec<_>>(),
                "{tail}"
            );
            assert_eq!(
                excerpt.coverage_notes,
                expected_note.into_iter().collect::<Vec<_>>(),
                "{tail}"
            );
            assert_eq!((excerpt.turn_count, excerpt.included_turns), (1, 1));
            assert_eq!(excerpt.text, "### 原始目标\nreal goal");
        }
    }

    #[test]
    fn compressed_size_does_not_trigger_sampling() {
        use ruzstd::encoding::{CompressionLevel, compress_to_vec};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("chat.zstd");
        let data = format!(
            "{}\n{}\n{}",
            user("first".into()),
            "x".repeat(MAX_LINE_BYTES + 1),
            user("latest".into())
        );
        fs::write(
            &path,
            compress_to_vec(data.as_bytes(), CompressionLevel::Uncompressed),
        )
        .unwrap();
        let e = extract("claude-code", None, Some(&path), &[], true, true);
        assert_eq!(e.turn_count, 2);
        assert!(e.warnings.is_empty());
        assert_eq!(
            e.coverage_notes,
            ["1 earlier transcript record could not be read completely."]
        );
        fs::write(&path, b"invalid").unwrap();
        let e = extract("claude-code", None, Some(&path), &[], true, true);
        assert!(e.unavailable && e.warnings[0].contains("could not be read"));
    }

    #[test]
    #[ignore = "read-only replay with MATOU_HANDOFF_REPLAY pointing to the reported static transcript"]
    fn reported_static_transcript_replay() {
        let name = std::env::var_os("MATOU_HANDOFF_REPLAY").unwrap();
        let path = Path::new(&name);
        assert_eq!(path.metadata().unwrap().len(), 13_746_214);
        let e = extract("claude-code", None, Some(path), &[], false, false);
        assert_eq!((e.turn_count, e.included_turns), (2, 2));
        assert!(
            e.text.contains("为什么没法恢复")
                && e.text.contains("提交到main 用main打个包 更新本机app")
        );
        assert!(e.warnings.is_empty());
        assert_eq!(e.coverage_notes.len(), 1);
        assert!(e.coverage_notes[0].contains("中间部分未随单发送"));
    }
}
