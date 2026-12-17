use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

use serde_json::Value;

use super::{TranscriptSnapshot, TurnPosition, git_context};

pub(crate) const HANDOFF_LIMIT: usize = 14_000;
const RECENT_TURNS: usize = 6;
const CANDIDATE_BYTES: usize = 3_200;
const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
const FAST_HEAD_BYTES: usize = 2 * 1024 * 1024;
const FAST_TAIL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug)]
pub(crate) struct TurnText {
    pub position: TurnPosition,
    pub text: String,
    pub image_note: &'static str,
    pub end: u64,
}

#[derive(Debug)]
pub(crate) struct TurnSpan {
    pub index: usize,
    pub user: TurnText,
    pub assistant: Option<TurnText>,
    pub end: u64,
}

#[derive(Debug)]
pub(crate) enum StopPoint {
    Assistant {
        turn: usize,
        message: TurnText,
    },
    Command {
        turn: usize,
        message: TurnText,
        status: String,
        exit: Option<i64>,
        output: Option<String>,
    },
}

impl StopPoint {
    pub fn offset(&self) -> u64 {
        match self {
            Self::Assistant { message, .. } | Self::Command { message, .. } => {
                message.position.byte_offset
            }
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Conversation {
    pub first: Option<TurnSpan>,
    pub recent: VecDeque<TurnSpan>,
    // The latest user is always first or the back of recent.
    pub latest_user_context: Option<(usize, TurnText)>,
    pub stop: Option<StopPoint>,
    pub last_command: Option<StopPoint>,
    pub omitted: Vec<(u64, u64)>,
    pub snapshot: Option<TranscriptSnapshot>,
    pub earliest_only: bool,
    pub turn_count: usize,
    pub unavailable: bool,
    pub warnings: Vec<String>,
    pub coverage_notes: Vec<String>,
    pub redaction_count: usize,
}

impl Conversation {
    pub fn latest(&self) -> Option<&TurnSpan> {
        self.recent.back().or(self.first.as_ref())
    }

    pub fn turns(&self) -> impl DoubleEndedIterator<Item = &TurnSpan> {
        self.first.iter().chain(self.recent.iter())
    }
}

#[derive(Default)]
struct Gaps {
    unknown: usize,
    user: usize,
}

pub(crate) struct RowEvent {
    pub value: Value,
    pub offset: u64,
    pub record_id: Option<String>,
    // An absolute line number is unavailable after skipping the middle.
    pub line: u64,
    end: u64,
}

impl RowEvent {
    fn new(value: Value, offset: u64, end: u64, line: u64) -> Self {
        let record_id = [
            &value["uuid"],
            &value["id"],
            &value["payload"]["id"],
            &value["data"]["id"],
            &value["stepId"],
        ]
        .into_iter()
        .find_map(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
        Self {
            value,
            offset,
            record_id,
            line,
            end,
        }
    }
}

enum Event {
    Row(RowEvent),
    Gap { offset: u64 },
    SampleBreak,
    Boundary { offset: u64 },
}

/// An admitted conversation has a verified, read-only projection. Keep
/// provider tools, private reasoning, answers in progress, and the unsent
/// draft out of a handoff. Display positions are not transcript pointers.
pub(crate) fn visible_turns(rows:&[crate::conversation::continuation::Line], secrets:&[String], english:bool)->Conversation {
    let mut conversation=Conversation::default();
    let mut pending=None;
    let mut offset=0;
    for row in rows {
        let clean=super::canonical_text(&row.text);
        let text=git_context::redact(&clean,secrets);
        conversation.redaction_count+=super::redaction_delta(&clean,&text);
        let position=TurnPosition {record_id:None, byte_offset:offset, line:None,
            role:if row.user {"user"}else{"assistant"}.into(), preview:text.chars().take(120).collect()};
        offset+=text.len() as u64;
        let message=TurnText{position,text,image_note:"",end:offset};
        if row.user {
            pending=Some(message);
        } else if let Some(user)=pending.take() {
            conversation.turn_count+=1;
            let turn=TurnSpan{index:conversation.turn_count,user,assistant:Some(message.clone()),end:offset};
            conversation.stop=Some(StopPoint::Assistant{turn:turn.index,message});
            if conversation.first.is_none(){conversation.first=Some(turn);}
            else{conversation.recent.push_back(turn); if conversation.recent.len()>RECENT_TURNS {conversation.recent.pop_front();}}
        }
    }
    conversation.coverage_notes.push(if english {
        "Only visible completed exchanges in this segment, without attachments or tool results. The target starts with its own permissions."
    }else{
        "仅含本段可见的已完成问答，不含附件、工具结果和未发草稿。目标使用自己的权限。"
    }.into());
    conversation
}

pub(crate) fn extract(
    provider: &str,
    provider_session_id: Option<&str>,
    path: Option<&Path>,
    secrets: &[String],
    english: bool,
    source_busy: bool,
) -> Conversation {
    let mut result = Conversation::default();
    let mut attached = false;
    let mut sampled = false;
    let mut uncertain_boundary = false;
    let mut old_boundary = false;
    let mut gaps = Gaps::default();
    let mut old_gaps = 0;
    let mut cut = None;
    let mut break_offset = None;
    let mut adjacent_choice = None;
    let mut output_redactions = 0;
    let mut pending_commands = VecDeque::new();
    let mut accept = |event| {
        let row = match event {
            Event::Row(row) => row,
            Event::Boundary { offset } | Event::Gap { offset } => {
                uncertain_boundary |= matches!(event, Event::Boundary { .. });
                debug_assert!(cut.as_ref().is_none_or(|(_, end)| *end <= offset));
                gaps.unknown += 1;
                attached = false;
                pending_commands.clear();
                return;
            }
            Event::SampleBreak => {
                sampled = true;
                result.earliest_only = result.first.is_none();
                break_offset = cut.as_ref().map(|(_, end)| *end);
                attached = false;
                pending_commands.clear();
                return;
            }
        };
        cut = Some((row.record_id.clone(), row.end));
        let current_turn = result.turn_count;
        let mut make_text = |text: &str, role: &str, image_note| {
            let text = super::canonical_text(text);
            let redacted = git_context::redact(&text, secrets);
            result.redaction_count += redaction_delta(&text, &redacted);
            let text = if role == "command" && redacted.len() > CANDIDATE_BYTES {
                if english {
                    "[See source pointer]"
                } else {
                    "[见回查指针]"
                }
                .into()
            } else {
                super::fit_text(
                    &redacted,
                    CANDIDATE_BYTES,
                    true,
                    "…",
                    if english {
                        "[See source pointer]"
                    } else {
                        "[见回查指针]"
                    },
                )
            };
            let position = TurnPosition {
                record_id: row.record_id.clone(),
                byte_offset: row.offset,
                line: (row.line != 0).then_some(row.line),
                role: role.into(),
                preview: super::fit_text(
                    text.lines().next().unwrap_or_default(),
                    120,
                    false,
                    "…",
                    "[…]",
                ),
            };
            TurnText {
                position,
                text,
                image_note,
                end: row.end,
            }
        };
        if attached
            && let Some(command) = command_result(provider, &row.value, &mut pending_commands)
        {
            let target = if command.target.is_empty() {
                if english {
                    "[See source pointer]"
                } else {
                    "[见回查指针]"
                }
            } else {
                &command.target
            };
            let message = make_text(target, "command", "");
            let output = command
                .output
                .and_then(canonical_output_tail)
                .map(|text| {
                    let redacted = git_context::redact(&text, secrets);
                    output_redactions += redaction_delta(&text, &redacted);
                    redacted
                })
                .filter(|text| !text.is_empty());
            result.last_command = Some(StopPoint::Command {
                turn: current_turn,
                message,
                status: command.status.into(),
                exit: command.exit,
                output,
            });
            if let Some(turn) = result.recent.back_mut().or(result.first.as_mut()) {
                turn.end = row.end;
            }
        }
        let Some(message) = visible_message(provider, &row.value, english) else {
            return;
        };
        if message.text.is_empty() && message.missing_text {
            gaps.user += 1;
            attached = false;
            pending_commands.clear();
            return;
        }
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
        };
        let text = make_text(&message.text, role, message.image_note);
        match message.role {
            Role::User => {
                pending_commands.clear();
                let choice = adjacent_choice.take();
                result.latest_user_context = if attached && message.text.chars().count() <= 24 {
                    choice
                } else {
                    None
                };
                old_gaps += gaps.unknown + gaps.user;
                old_boundary |= std::mem::take(&mut uncertain_boundary);
                gaps = Gaps {
                    user: usize::from(message.missing_text),
                    unknown: 0,
                };
                attached = true;
                result.turn_count += 1;
                let turn = TurnSpan {
                    index: result.turn_count,
                    user: text,
                    assistant: None,
                    end: row.end,
                };
                if result.first.is_none() {
                    result.first = Some(turn);
                } else {
                    result.recent.push_back(turn);
                    if result.recent.len() > RECENT_TURNS {
                        let old = result
                            .recent
                            .pop_front()
                            .expect("recent exceeded its limit");
                        let start = old.user.position.byte_offset;
                        if let Some((range_start, end)) = result.omitted.last_mut()
                            && !break_offset
                                .is_some_and(|split| *range_start < split && split <= start)
                        {
                            *end = old.end;
                        } else {
                            result.omitted.push((start, old.end));
                        }
                    }
                }
            }
            Role::Assistant if attached => {
                if let Some(turn) = result.recent.back_mut().or(result.first.as_mut()) {
                    if refers_to_choice(&text.text) {
                        adjacent_choice = Some((turn.index, text.clone()));
                    }
                    result.stop = Some(StopPoint::Assistant {
                        turn: turn.index,
                        message: text.clone(),
                    });
                    turn.assistant = Some(text);
                    turn.end = row.end;
                }
            }
            Role::Assistant => {}
        }
    };
    let read = path.and_then(|p| read_rows(p, source_busy, &mut accept).ok());
    let Some((incomplete, file_size, compressed)) = read else {
        result = Conversation::default();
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
    result.redaction_count += output_redactions;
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
    if sampled {
        result.coverage_notes.push(if english {
            "Only the beginning and end of the large transcript were sampled. The middle was not sent."
        } else {
            "原会话较大，只读取了首尾；中间部分未随单发送。"
        }.into());
    }
    if result.first.is_none() {
        result.unavailable = true;
        result.coverage_notes.push(
            if english {
                "No original conversation is available."
            } else {
                "没有可用的原对话。"
            }
            .into(),
        );
    }
    if let Some(path) = path {
        let (cut_record_id, cut_byte_offset) = cut.unzip();
        result.snapshot = Some(TranscriptSnapshot {
            path: path.to_string_lossy().into_owned(),
            provider_session_id: provider_session_id.unwrap_or_default().into(),
            file_size: if compressed {
                file_size
            } else {
                file_size.max(cut_byte_offset.unwrap_or(0))
            },
            cut_record_id: cut_record_id.flatten(),
            cut_byte_offset,
            read_range: if sampled { "head-tail" } else { "full" },
            middle_unknown: sampled,
            selected: Vec::new(),
            omitted_ranges: Vec::new(),
            compressed,
        });
    }
    result
}

fn refers_to_choice(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "选项",
        "方案",
        "要不要",
        "还是",
        "如果",
        "或者",
        "你选",
        "确认",
        "限制",
        "option",
        "choose",
        " or ",
        " if ",
        "would you",
        "should i",
        "constraint",
    ]
    .iter()
    .any(|word| lower.contains(word))
        || text.contains(['?', '？'])
        || text
            .lines()
            .any(|line| line.starts_with("A.") || line.starts_with("B."))
}

struct PendingCommand {
    id: String,
    target: String,
}

struct ObservedCommand<'a> {
    target: String,
    status: &'a str,
    exit: Option<i64>,
    output: Option<&'a str>,
}

fn canonical_output_tail(output: &str) -> Option<String> {
    let mut lines = output.trim_end().rsplitn(3, '\n');
    let last = lines.next()?;
    if last.len() > 256 {
        return None;
    }
    let tail = lines
        .next()
        .filter(|line| line.len() + last.len() < 256)
        .map_or_else(|| last.to_owned(), |line| format!("{line}\n{last}"));
    Some(super::canonical_text(&tail))
}

fn command_result<'a>(
    provider: &str,
    row: &'a Value,
    pending: &mut VecDeque<PendingCommand>,
) -> Option<ObservedCommand<'a>> {
    match provider {
        "codex" if row["type"] == "event_msg" && row["payload"]["type"] == "exec_command_end" => {
            let payload = &row["payload"];
            let target = payload["command"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| {
                    let args = payload["command"].as_array()?;
                    Some(
                        args.iter()
                            .map(Value::as_str)
                            .collect::<Option<Vec<_>>>()?
                            .join(" "),
                    )
                })
                .unwrap_or_else(|| "shell".into());
            observed_command(target, payload, None)
        }
        "claude-code" if !claude_auxiliary(row) => {
            let blocks = row["message"]["content"].as_array()?;
            if row["type"] == "assistant" && row["message"]["role"] == "assistant" {
                for block in blocks
                    .iter()
                    .filter(|block| block["type"] == "tool_use" && block["name"] == "Bash")
                {
                    if let (Some(id), Some(command)) =
                        (block["id"].as_str(), block["input"]["command"].as_str())
                    {
                        if id.len() > 256 {
                            continue;
                        }
                        // Keep the command whole or locate it by the paired result row.
                        let target = if command.len() > CANDIDATE_BYTES {
                            ""
                        } else {
                            command
                        };
                        pending.push_back(PendingCommand {
                            id: id.into(),
                            target: target.into(),
                        });
                        if pending.len() > 8 {
                            pending.pop_front();
                        }
                    }
                }
                return None;
            }
            if row["type"] != "user" || row["message"]["role"] != "user" {
                return None;
            }
            blocks
                .iter()
                .rev()
                .filter(|block| block["type"] == "tool_result")
                .find_map(|block| {
                    let id = block["tool_use_id"].as_str()?;
                    let index = pending.iter().position(|command| command.id == id)?;
                    let command = pending.remove(index)?;
                    observed_command(
                        command.target,
                        &row["toolUseResult"],
                        block["is_error"].as_bool(),
                    )
                })
        }
        _ => None,
    }
}

fn observed_command<'a>(
    target: String,
    payload: &'a Value,
    is_error: Option<bool>,
) -> Option<ObservedCommand<'a>> {
    let exit = payload["exit_code"]
        .as_i64()
        .or_else(|| payload["exitCode"].as_i64());
    let status = payload["status"]
        .as_str()
        .filter(|status| {
            matches!(
                *status,
                "completed" | "failed" | "success" | "error" | "cancelled" | "aborted"
            )
        })
        .or(match (payload["interrupted"].as_bool(), is_error) {
            (Some(true), _) => Some("interrupted"),
            (_, Some(true)) => Some("error"),
            (Some(false), _) | (_, Some(false)) => Some("result"),
            _ => None,
        });
    if exit.is_none() && status.is_none() {
        return None;
    }
    let output = ["stderr", "stdout", "aggregated_output"]
        .into_iter()
        .find_map(|key| payload[key].as_str().filter(|text| !text.trim().is_empty()));
    Some(ObservedCommand {
        target,
        status: status.unwrap_or_default(),
        exit,
        output,
    })
}

fn claude_auxiliary(row: &Value) -> bool {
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
type ReadSummary = (Option<Vec<u8>>, u64, bool);

fn read_rows(path: &Path, busy: bool, mut emit: impl FnMut(Event)) -> io::Result<ReadSummary> {
    let file = File::open(path)?;
    let length = file.metadata()?.len();
    if path.extension().and_then(|s| s.to_str()) == Some("zstd") {
        let decoder = ruzstd::decoding::StreamingDecoder::new(BufReader::new(file))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid zstd"))?;
        return Ok((
            read_lines(BufReader::new(decoder), 0, &mut emit)?.map(|(_, _, line)| line),
            length,
            true,
        ));
    }
    Ok((
        read_snapshot(file, path, length, busy, emit)?,
        length,
        false,
    ))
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
                emit(Event::Boundary { offset: head_end });
            }
            start = tail_start;
            if tail.is_none() {
                // Both probes can fall inside the same oversized record. Count it once.
                if head.is_some() {
                    emit(Event::Boundary { offset: t });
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
    if let Some((offset, line, prefix)) = partial {
        if busy && let Ok(Some(row)) = retry_last(&mut file, path, length, offset, line, &prefix) {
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
    line_number: u64,
    prefix: &[u8],
) -> io::Result<Option<RowEvent>> {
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
    Ok(serde_json::from_slice(line)
        .ok()
        .map(|value| RowEvent::new(value, offset, offset + bytes.len() as u64, line_number)))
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
) -> io::Result<Option<(u64, u64, Vec<u8>)>> {
    let mut line_number = u64::from(offset == 0);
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
            emit(Event::Gap { offset: start });
        } else if !data.iter().all(u8::is_ascii_whitespace) {
            match serde_json::from_slice(data) {
                Ok(row) => emit(Event::Row(RowEvent::new(row, start, offset, line_number))),
                Err(e)
                    if eof
                        && e.is_eof()
                        && std::str::from_utf8(data)
                            .err()
                            .is_none_or(|e| e.error_len().is_none()) =>
                {
                    return Ok(Some((start, line_number, line)));
                }
                Err(_) => emit(Event::Gap { offset: start }),
            }
        }
        if eof {
            return Ok(None);
        }
        start = offset;
        if line_number != 0 {
            line_number += 1;
        }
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
            if claude_auxiliary(row) {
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

    fn text(conversation: &Conversation) -> String {
        conversation
            .turns()
            .flat_map(|turn| std::iter::once(&turn.user).chain(turn.assistant.iter()))
            .map(|message| format!("{}{}", message.text, message.image_note))
            .collect::<Vec<_>>()
            .join("\n")
    }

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
        assert!(text(&excerpt).contains("goal 0"));
        assert!(text(&excerpt).contains("goal 8"));
        assert_eq!(excerpt.recent.len(), RECENT_TURNS);
        assert_eq!(excerpt.omitted.len(), 1);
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
            assert!(text(&excerpt).contains("goal"), "{provider}");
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
        assert!(text(&excerpt).contains("[REDACTED]"));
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
        assert!(text(&excerpt).contains("real goal"));
        assert!(!text(&excerpt).contains("background result"));
        assert!(!text(&excerpt).contains("system-reminder"));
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
        assert!(text(&excerpt).contains("real goal"));
        assert!(!text(&excerpt).contains("hidden"));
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
        assert!(text(&excerpt).contains("original goal"));
        assert!(text(&excerpt).contains("recent goal 7"));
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
        assert!(text(&excerpt).contains("stable goal"));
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
        assert_eq!(e.turns().count(), 2);
        assert!(text(&e).contains("这啥意思 话也没说完\n补一句\n（原消息含截图，交接单仅含文字）"));
        assert!(text(&e).contains("（用户发了一张截图，交接单未附图）"));
        assert_eq!(text(&e).matches("原消息含截图").count(), 1);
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
                        values.push(v.value["message"]["content"].as_str().unwrap().to_owned())
                    }
                    Event::Gap { .. } => values.push("gap".into()),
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
        assert_eq!(utf8[0].value["message"]["content"], "中文🙂");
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
            assert_eq!((e.turn_count, e.turns().count()), (2, 2));
            assert!(e.coverage_notes.is_empty() && e.warnings.is_empty());
        }
    }

    #[test]
    fn tool_only_transcript_has_a_neutral_explanation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tools.jsonl");
        fs::write(&path,user(serde_json::json!([{"type":"tool_result","content":[{"type":"image","source":{"data":"AAAA"}}]}]))).unwrap();
        let e = extract("claude-code", None, Some(&path), &[], false, false);
        assert!(e.unavailable && e.warnings.is_empty() && text(&e).is_empty());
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
        assert!(!text(&e).contains("fake"));
        fs::write(&path, format!("{large}\n{}", user("latest".into()))).unwrap();
        let e = extract("claude-code", None, Some(&path), &[], false, false);
        assert!(e.warnings.is_empty());
        assert!(e.coverage_notes.iter().any(|s| s.contains("1 处")));
        assert!(e.earliest_only);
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
        assert!(!text(&e).contains("orphan"));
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
                if busy && grows {
                    assert_eq!(seen[1].end, rows.len() as u64);
                    assert_eq!(seen[1].line, 2);
                }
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
            assert_eq!((excerpt.turn_count, excerpt.turns().count()), (1, 1));
            assert_eq!(text(&excerpt), "real goal");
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
        use crate::{
            agent_hud_projection::HudProvider,
            handoff::{HandoffContentMode, HandoffOptions, SessionHandoffState},
        };
        use matou_native_core::sessions::InterfaceLocale;
        let name = std::env::var_os("MATOU_HANDOFF_REPLAY").unwrap();
        let original = File::open(&name).unwrap();
        let file_size = original.metadata().unwrap().len();
        const REPORTED_SNAPSHOT: u64 = 13_746_214;
        assert!(file_size >= REPORTED_SNAPSHOT);
        // The original is append-only. Replay the reported cutoff so new
        // records written after the report do not alter its expectations.
        let mut fixture = tempfile::NamedTempFile::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        assert_eq!(
            io::copy(&mut original.take(REPORTED_SNAPSHOT), &mut fixture).unwrap(),
            REPORTED_SNAPSHOT
        );
        let path = fixture.path();
        let e = extract("claude-code", None, Some(path), &[], false, false);
        assert_eq!(e.turn_count, 2);
        assert!(text(&e).contains("为什么没法恢复"));
        assert!(text(&e).contains("提交到main 用main打个包 更新本机app"));
        assert!(e.warnings.is_empty());
        let StopPoint::Assistant { message, .. } = e.stop.expect("last attributable reply") else {
            panic!("the captured stop should be an assistant update");
        };
        assert!(message.position.record_id.is_some());
        assert!(message.position.byte_offset > 10_000_000);
        for mode in [
            HandoffContentMode::Brief,
            HandoffContentMode::Recent,
            HandoffContentMode::Full,
        ] {
            let brief = SessionHandoffState::new(HudProvider::ClaudeCode)
                .build_handoff_with_options(
                    None,
                    None,
                    InterfaceLocale::Chinese,
                    &[],
                    &[],
                    &[],
                    &HandoffOptions {
                        transcript_path: Some(path),
                        content_mode: mode,
                        ..Default::default()
                    },
                );
            assert_eq!((brief.turn_count, brief.included_turns), (2, 2));
            assert!(brief.warnings.is_empty());
            assert_eq!(brief.coverage_notes.len(), 1);
            assert!(brief.coverage_notes[0].contains("中间部分未随单发送"));
            let snapshot = brief.snapshot.as_ref().unwrap();
            assert!(snapshot.middle_unknown);
            assert_eq!(snapshot.file_size, REPORTED_SNAPSHOT);
            assert!(
                snapshot
                    .selected
                    .iter()
                    .any(|record| record == &message.position)
            );
            assert_eq!(
                brief.markdown.contains("## 最近对话"),
                mode == HandoffContentMode::Recent
            );
            assert_eq!(
                brief.markdown.contains("## 完整对话"),
                mode == HandoffContentMode::Full
            );
            if mode == HandoffContentMode::Recent {
                assert!(brief.markdown.contains("中段未读取，无法计数"));
                assert!(brief.markdown.contains("已选 1 段"));
                assert!(
                    snapshot
                        .selected
                        .iter()
                        .any(|position| position.role == "command")
                );
            }
            if mode == HandoffContentMode::Full {
                assert!(brief.markdown.contains(path.to_str().unwrap()));
            }
            println!(
                "{mode:?}: {} read turns, {} warnings, stop byte {}, {} selected positions, {} omitted ranges, {} Markdown bytes",
                brief.turn_count,
                brief.warnings.len(),
                message.position.byte_offset,
                snapshot.selected.len(),
                snapshot.omitted_ranges.len(),
                brief.markdown.len()
            );
        }
    }
}
