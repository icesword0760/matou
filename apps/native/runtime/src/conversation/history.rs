//! Read-only, bounded access to the append-only provider transcript.

use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

mod antigravity;
mod claude;
mod codex;
mod projection;
mod replay;

pub use projection::ReplayImage;
pub use replay::{
    HistoryResult, HistoryRow, ReplayBinding, ReplayCursor, ReplayPage, ReplayPosition,
    ReplayRequest, ReplayScope,
};
pub(crate) use replay::{ReplayReads, bound_row};
pub use replay::ReplaySource;

pub type ResumeHistory = (super::EventMeta, std::sync::Arc<ReplaySource>);

/// Visible answer only. No tool parameters, unselected options or provider IDs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnsweredQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    pub prompt: String,
    /// An explicit skip is distinct from typing the word "Skipped".
    pub answer: Option<String>,
}

impl AnsweredQuestion {
    /// Project only the visible prompt and accepted human input. An option's
    /// native ID and its description are not part of the user's reply.
    pub fn from_response(
        questions: &[super::Question],
        answers: &[super::QuestionAnswer],
    ) -> Option<Vec<Self>> {
        if questions.len() != answers.len() || questions.is_empty() {
            return None;
        }
        questions.iter().map(|question| {
            let answer = answers.iter().find(|a| a.question_id == question.id)?;
            let mut values = answer.selected_option_ids.iter().map(|id| {
                question.options.iter().find(|o| &o.id == id).map(|o| o.label.as_str())
            }).collect::<Option<Vec<_>>>()?;
            values.extend(answer.free_text.as_deref().filter(|s| !s.trim().is_empty()));
            if values.is_empty() && question.required {
                return None;
            }
            Some(Self {
                header: question.distinct_header().cloned(),
                prompt: question.prompt.clone(),
                answer: (!values.is_empty()).then(|| values.join(", ")),
            })
        }).collect()
    }
}

/// The transcript formats use ISO dates or Unix milliseconds. Reject
/// placeholders and seconds instead of accidentally displaying a 1970 date.
pub(crate) fn journal_time_ms(value: &Value) -> Option<u64> {
    crate::agent_hud_projection::timestamp_ms(value)
        .filter(|ms| (1_000_000_000_000.0..253_402_300_800_000.0).contains(ms))
        .map(|ms| ms as u64)
}

const MAX_RECORD_BYTES: usize = 1024 * 1024;
const MAX_PAGE_SCAN: u64 = 4 * 1024 * 1024;
const MAX_ITEMS: usize = 5000;
const MAX_PAGE_GAPS: usize = 256;

/// A JSONL record's byte position and the next visible block in that record.
/// The tail of a transcript always points to a record boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HistoryOffset {
    pub byte: u64,
    pub block: usize,
}

impl HistoryOffset {
    pub const fn at_byte(byte: u64) -> Self {
        Self { byte, block: 0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryItemKind {
    User,
    Assistant,
    ToolUse,
    ToolResult,
    Approval,
    Compaction,
    CompactionSummary,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub id: String,
    pub offset: HistoryOffset,
    pub kind: HistoryItemKind,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HistoryGapKind {
    MissingTranscript,
    UnreadableTranscript,
    InvalidCursor,
    CorruptRecord,
    OversizedRecord,
    ApprovalDecisionUnavailable,
    TruncatedBackfill,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryGap {
    pub start: HistoryOffset,
    pub end: HistoryOffset,
    pub kind: HistoryGapKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub next_offset: HistoryOffset,
    pub gaps: Vec<HistoryGap>,
}

impl HistoryPage {
    pub(crate) fn unavailable(
        start: HistoryOffset,
        end: HistoryOffset,
        kind: HistoryGapKind,
    ) -> Self {
        Self {
            items: Vec::new(),
            next_offset: end,
            gaps: vec![HistoryGap { start, end, kind }],
        }
    }
}

pub trait ConversationHistory {
    /// Snapshot the end of the last complete record.
    fn tail_offset(&self) -> io::Result<HistoryOffset>;

    /// Read [start, end). Continue at next_offset even if a page contains
    /// only gaps or non-message records.
    fn read_range(&self, start: HistoryOffset, end: HistoryOffset, limit: usize) -> HistoryPage;
}

pub struct ClaudeHistory {
    path: PathBuf,
}

impl ClaudeHistory {
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().into(),
        }
    }

    /// Bound the latest view to a recent window while keeping cursors aligned.
    pub(crate) fn recent_start(&self, end: HistoryOffset) -> HistoryOffset {
        let start = end.byte.saturating_sub(MAX_PAGE_SCAN / 4);
        if start == 0 {
            return HistoryOffset::default();
        }
        let result = (|| -> io::Result<_> {
            let mut file = File::open(&self.path)?;
            file.seek(SeekFrom::Start(start - 1))?;
            let mut tail = Vec::new();
            file.take(end.byte - start + 1).read_to_end(&mut tail)?;
            Ok(tail
                .iter()
                .position(|byte| *byte == b'\n')
                .map_or(end, |index| HistoryOffset::at_byte(start + index as u64)))
        })();
        result.unwrap_or(end)
    }

    fn read(
        &self,
        start: HistoryOffset,
        end: HistoryOffset,
        limit: usize,
    ) -> io::Result<HistoryPage> {
        let mut file = File::open(&self.path)?;
        if end.byte > file.metadata()?.len()
            || start > end
            || end.block != 0
            || !is_record_boundary(&mut file, start.byte)?
            || !is_record_boundary(&mut file, end.byte)?
        {
            return Ok(HistoryPage::unavailable(
                start,
                end,
                HistoryGapKind::InvalidCursor,
            ));
        }
        file.seek(SeekFrom::Start(start.byte))?;
        let scan = (end.byte - start.byte).min(MAX_PAGE_SCAN * 2);
        let mut reader = BufReader::new(file.take(scan));
        let mut page = HistoryPage {
            items: Vec::new(),
            next_offset: start,
            gaps: Vec::new(),
        };
        let mut bytes = Vec::new();
        while page.next_offset < end
            && page.next_offset.byte - start.byte < MAX_PAGE_SCAN
            && page.gaps.len() < MAX_PAGE_GAPS
        {
            let offset = page.next_offset;
            bytes.clear();
            let read = read_record(&mut reader, &mut bytes)?;
            if read == 0 {
                page.gaps.push(HistoryGap {
                    start: offset,
                    end,
                    kind: HistoryGapKind::UnreadableTranscript,
                });
                page.next_offset = end;
                break;
            }
            let next = HistoryOffset::at_byte(offset.byte + read);
            page.next_offset = next;
            if bytes.last() != Some(&b'\n') || read > MAX_RECORD_BYTES as u64 {
                // With no separator in the bounded scan, the remaining range
                // cannot be resumed safely at a known record boundary.
                if next.byte == start.byte + scan
                    && !is_record_boundary(reader.get_mut().get_mut(), next.byte)?
                {
                    page.next_offset = end;
                }
                page.gaps.push(HistoryGap {
                    start: offset,
                    end: page.next_offset,
                    kind: HistoryGapKind::OversizedRecord,
                });
                continue;
            }
            if bytes.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let row = match serde_json::from_slice::<Value>(&bytes) {
                Ok(row) if row.is_object() => row,
                _ => {
                    page.gaps.push(HistoryGap {
                        start: offset,
                        end: next,
                        kind: HistoryGapKind::CorruptRecord,
                    });
                    continue;
                }
            };
            let items = fragments(&row);
            if offset.block != 0 && offset.block >= items.len() {
                return Ok(HistoryPage::unavailable(
                    start,
                    end,
                    HistoryGapKind::InvalidCursor,
                ));
            }
            for (block, (kind, payload)) in items.into_iter().enumerate().skip(offset.block) {
                let item_offset = HistoryOffset {
                    byte: offset.byte,
                    block,
                };
                if page.items.len() == limit {
                    page.next_offset = item_offset;
                    return Ok(page);
                }
                if kind == HistoryItemKind::Approval
                    && (payload["type"] == "permission_decision"
                        || payload["subtype"] == "permission_decision")
                    && payload["decision"].is_null()
                {
                    page.gaps.push(HistoryGap {
                        start: item_offset,
                        end: next,
                        kind: HistoryGapKind::ApprovalDecisionUnavailable,
                    });
                }
                let source = row["uuid"].as_str().unwrap_or("record");
                page.items.push(HistoryItem {
                    id: format!("{source}:{}:{block}", offset.byte),
                    offset: item_offset,
                    kind,
                    payload: payload.clone(),
                });
            }
            if page.items.len() == limit {
                break;
            }
        }
        Ok(page)
    }
}

impl ConversationHistory for ClaudeHistory {
    fn tail_offset(&self) -> io::Result<HistoryOffset> {
        let mut file = File::open(&self.path)?;
        let end = file.metadata()?.len();
        if is_record_boundary(&mut file, end)? {
            return Ok(HistoryOffset::at_byte(end));
        }
        // A writer may be between writes. Keep the incomplete record out of
        // the snapshot so the next read will still see it once completed.
        let start = end.saturating_sub(MAX_RECORD_BYTES as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut tail = Vec::new();
        file.take(end - start).read_to_end(&mut tail)?;
        if let Some(last) = tail.iter().rposition(|byte| *byte == b'\n') {
            Ok(HistoryOffset::at_byte(start + last as u64 + 1))
        } else if start == 0 {
            Ok(HistoryOffset::default())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "transcript tail has no complete record boundary",
            ))
        }
    }

    fn read_range(&self, start: HistoryOffset, end: HistoryOffset, limit: usize) -> HistoryPage {
        self.read(start, end, limit.clamp(1, MAX_ITEMS))
            .unwrap_or_else(|error| HistoryPage::unavailable(start, end, gap_for_io(&error)))
    }
}

pub(crate) fn gap_for_io(error: &io::Error) -> HistoryGapKind {
    match error.kind() {
        io::ErrorKind::NotFound => HistoryGapKind::MissingTranscript,
        io::ErrorKind::InvalidData => HistoryGapKind::InvalidCursor,
        _ => HistoryGapKind::UnreadableTranscript,
    }
}

fn is_record_boundary(file: &mut File, offset: u64) -> io::Result<bool> {
    if offset == 0 {
        return Ok(true);
    }
    file.seek(SeekFrom::Start(offset - 1))?;
    let mut last = [0];
    Ok(file.read(&mut last)? == 1 && last[0] == b'\n')
}

fn read_record(reader: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<u64> {
    let mut read = 0;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(read);
        }
        let newline = buf.iter().position(|byte| *byte == b'\n');
        let amount = newline.map_or(buf.len(), |pos| pos + 1);
        bytes.extend_from_slice(&buf[..amount.min(MAX_RECORD_BYTES.saturating_sub(bytes.len()))]);
        reader.consume(amount);
        read += amount as u64;
        if newline.is_some() {
            return Ok(read);
        }
    }
}

fn fragments(row: &Value) -> Vec<(HistoryItemKind, &Value)> {
    use HistoryItemKind::*;
    if row["subtype"] == "compact_boundary" {
        return vec![(Compaction, row)];
    }
    if matches!(
        row["type"].as_str(),
        Some("permission_decision" | "permission_request")
    ) || matches!(
        row["subtype"].as_str(),
        Some("permission_decision" | "permission_request")
    ) {
        return vec![(Approval, row)];
    }
    if row["isMeta"] == true || row["isSidechain"] == true {
        return Vec::new();
    }
    let role = match row["type"].as_str() {
        Some("user") if row["isCompactSummary"] == true => CompactionSummary,
        Some("user") => User,
        Some("assistant") => Assistant,
        _ => return Vec::new(),
    };
    let content = &row["message"]["content"];
    let text = |value: &Value| value.as_str().is_some_and(visible_text);
    match content {
        Value::String(_) if text(content) => vec![(role, content)],
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|block| match block["type"].as_str() {
                Some("text") if text(&block["text"]) => Some((role, &block["text"])),
                Some("tool_use") => Some((ToolUse, block)),
                Some("tool_result") => Some((ToolResult, block)),
                Some("permission_decision" | "permission_request") => Some((Approval, block)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn visible_text(text: &str) -> bool {
    let text = text.trim_start();
    !text.is_empty()
        && ![
            "<system-reminder>",
            "<command-name>",
            "<command-message>",
            "<local-command-",
            "<task-notification>",
        ]
        .iter()
        .any(|prefix| text.starts_with(prefix))
}
