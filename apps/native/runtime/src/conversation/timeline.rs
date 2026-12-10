use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

use super::history::{
    HistoryGapKind, HistoryItem, HistoryItemKind, HistoryOffset, HistoryPage, HistoryRow, bound_row,
};
use super::{
    ConversationEvent, EventEnvelope, EventMeta, MessageRole, ProviderId, RequestKind,
    RequestOutcome, RequestState, ToolStatus,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TimelineItemId {
    pub generation: u64,
    pub native_id: String,
    source: ItemSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ItemSource {
    Message,
    Tool,
    Approval,
    Question,
    BackgroundTask,
    Compaction,
}

impl TimelineItemId {
    fn new(meta: &EventMeta, source: ItemSource, native_id: String) -> Self {
        Self {
            generation: meta.generation,
            native_id,
            source,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineItem {
    pub id: TimelineItemId,
    pub kind: TimelineKind,
    pub sequence: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimelineKind {
    UserText {
        text: String,
    },
    AssistantText {
        text: String,
        streaming: bool,
    },
    Tool {
        tool_id: String,
        name: String,
        status: Option<ToolStatus>,
        detail: ToolDetail,
        collapsed: bool,
    },
    Approval {
        request_id: String,
        state: RequestState,
    },
    Question {
        request_id: String,
        state: RequestState,
    },
    BackgroundTask {
        task_id: String,
        status: Option<ToolStatus>,
    },
    CompactionBoundary,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDetail {
    pub input: Value,
    pub stream: String,
    pub output: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct TimelineGap {
    pub generation: u64,
    pub first_sequence: u64,
    pub last_sequence: u64,
}

pub struct TimelinePage<'a> {
    pub items: &'a [TimelineItem],
    pub next_offset: Option<usize>,
    pub gaps: Vec<TimelineGap>,
}

/// The read model for a single card. Sequences may restart in each generation.
pub struct TimelineRequest {
    pub meta: EventMeta,
    pub kind: RequestKind,
    pub supports_updated_input: bool,
    pub cancel_supported: bool,
}

#[derive(Default)]
pub struct Timeline {
    items: Vec<TimelineItem>,
    positions: HashMap<TimelineItemId, usize>,
    seen: BTreeSet<(u64, u64)>,
    tools: HashMap<(u64, String), TimelineItemId>,
    stream_chunks: HashMap<TimelineItemId, Vec<(u64, usize)>>,
    requests: HashMap<TimelineItemId, TimelineRequest>,
    gaps: BTreeSet<TimelineGap>,
}

impl Timeline {
    pub fn apply(&mut self, envelope: EventEnvelope) {
        use ConversationEvent::*;
        let EventEnvelope { meta, event } = envelope;
        // Worker resolutions are updates to the original identity. Source events
        // still deduplicate by generation and sequence and never get new rows here.
        if let RequestResolved {
            request_id,
            outcome,
        } = event
        {
            self.resolve_request(&meta, &request_id, outcome);
            return;
        }
        let sequence = meta.sequence;
        if !self.seen.insert((meta.generation, sequence)) {
            return;
        }

        match event {
            MessageDelta {
                item_id,
                text: delta,
                ..
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Message, item_id);
                let index = self.insert(id.clone(), sequence, || TimelineKind::AssistantText {
                    text: String::new(),
                    streaming: true,
                });
                if let TimelineKind::AssistantText {
                    text,
                    streaming: true,
                } = &mut self.items[index].kind
                {
                    insert_chunk(
                        self.stream_chunks.entry(id.clone()).or_default(),
                        text,
                        sequence,
                        &delta,
                    );
                }
                self.move_to_earlier_sequence(&id, sequence);
            }
            MessageDone {
                item_id,
                role,
                mut text,
                ..
            } => {
                if role == MessageRole::System {
                    if meta.provider == ProviderId::Codex
                        && item_id.starts_with(super::codex::COMPACTION_ITEM_PREFIX)
                    {
                        self.insert_compaction_boundary(&meta);
                    }
                    return;
                }
                let id = TimelineItemId::new(&meta, ItemSource::Message, item_id);
                if let Some(&index) = self.positions.get(&id) {
                    let TimelineKind::AssistantText {
                        text: previous,
                        streaming: true,
                    } = &mut self.items[index].kind
                    else {
                        return;
                    };
                    if text.is_empty() {
                        text = std::mem::take(previous);
                    }
                    self.items[index].kind = finished_text(role, text);
                    self.stream_chunks.remove(&id);
                    self.move_to_earlier_sequence(&id, sequence);
                } else {
                    self.insert(id, sequence, || finished_text(role, text));
                }
            }
            ToolStarted {
                tool_id,
                item_id,
                name,
                input,
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Tool, item_id);
                self.tools
                    .entry((meta.generation, tool_id.clone()))
                    .or_insert_with(|| id.clone());
                self.insert(id, sequence, || TimelineKind::Tool {
                    tool_id,
                    name,
                    status: None,
                    detail: ToolDetail {
                        input,
                        stream: String::new(),
                        output: None,
                    },
                    collapsed: true,
                });
            }
            ToolOutput { tool_id, chunk } => {
                if let Some(id) = self.tools.get(&(meta.generation, tool_id))
                    && let TimelineKind::Tool {
                        detail,
                        status: None,
                        ..
                    } = &mut self.items[self.positions[id]].kind
                {
                    insert_chunk(
                        self.stream_chunks.entry(id.clone()).or_default(),
                        &mut detail.stream,
                        sequence,
                        &chunk,
                    );
                }
            }
            ToolEnded {
                tool_id,
                status: outcome,
                output,
            } => {
                if let Some(id) = self.tools.get(&(meta.generation, tool_id))
                    && let TimelineKind::Tool { status, detail, .. } =
                        &mut self.items[self.positions[id]].kind
                    && status.is_none()
                {
                    *status = Some(outcome);
                    detail.output = output;
                    self.stream_chunks.remove(id);
                }
            }
            ApprovalRequested {
                request_id,
                tool,
                input,
                options,
                supports_updated_input,
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Approval, request_id.clone());
                self.insert(id.clone(), sequence, || TimelineKind::Approval {
                    request_id,
                    state: RequestState::Pending,
                });
                self.requests.entry(id).or_insert(TimelineRequest {
                    meta,
                    kind: RequestKind::Approval {
                        tool,
                        input,
                        options,
                    },
                    supports_updated_input,
                    cancel_supported: false,
                });
            }
            QuestionRequested {
                request_id,
                questions,
                cancel_supported,
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Question, request_id.clone());
                self.insert(id.clone(), sequence, || TimelineKind::Question {
                    request_id,
                    state: RequestState::Pending,
                });
                self.requests.entry(id).or_insert(TimelineRequest {
                    meta,
                    kind: RequestKind::Question { questions },
                    supports_updated_input: false,
                    cancel_supported,
                });
            }
            BackgroundTaskStarted { task_id, .. } => {
                let id = TimelineItemId::new(&meta, ItemSource::BackgroundTask, task_id.clone());
                self.insert(id, sequence, || TimelineKind::BackgroundTask {
                    task_id,
                    status: None,
                });
            }
            BackgroundTaskEnded { task_id, status } => {
                let id = TimelineItemId::new(&meta, ItemSource::BackgroundTask, task_id.clone());
                let index = self.insert(id, sequence, || TimelineKind::BackgroundTask {
                    task_id,
                    status: Some(status),
                });
                if let TimelineKind::BackgroundTask {
                    status: current, ..
                } = &mut self.items[index].kind
                {
                    current.get_or_insert(status);
                }
            }
            Error { code, message, .. } => {
                let text = if !message.is_empty() {
                    format!("错误：{message}")
                } else if !code.is_empty() {
                    format!("错误：{code}")
                } else {
                    "错误：未知错误".into()
                };
                let id = TimelineItemId::new(
                    &meta,
                    ItemSource::Message,
                    format!("error-{sequence}"),
                );
                self.insert(id, sequence, || TimelineKind::AssistantText {
                    text,
                    streaming: false,
                });
            }
            _ => {}
        }
    }

    pub fn items(&self) -> &[TimelineItem] {
        &self.items
    }

    pub fn request(&self, id: &TimelineItemId) -> Option<&TimelineRequest> {
        self.requests.get(id)
    }

    pub fn item(&self, id: &TimelineItemId) -> Option<&TimelineItem> {
        self.positions.get(id).map(|&index| &self.items[index])
    }

    fn resolve_request(&mut self, meta: &EventMeta, request_id: &str, outcome: RequestOutcome) {
        for source in [ItemSource::Approval, ItemSource::Question] {
            let id = TimelineItemId::new(meta, source, request_id.to_owned());
            let Some(request) = self.requests.get(&id) else {
                continue;
            };
            if request.meta.provider != meta.provider
                || request.meta.card_id != meta.card_id
                || request.meta.session_id != meta.session_id
            {
                return;
            }
            let state = match &mut self.items[self.positions[&id]].kind {
                TimelineKind::Approval { state, .. } | TimelineKind::Question { state, .. } => {
                    state
                }
                _ => unreachable!("request index points to a request item"),
            };
            if matches!(
                state,
                RequestState::Pending | RequestState::Responding | RequestState::DeliveryUnknown
            ) {
                *state = outcome.into();
            }
            return;
        }
    }

    pub fn insert_compaction_boundary(&mut self, meta: &EventMeta) {
        let id = TimelineItemId::new(meta, ItemSource::Compaction, meta.sequence.to_string());
        self.insert(id, meta.sequence, || TimelineKind::CompactionBoundary);
    }

    /// Record an actual gap reported by history loading. A jump in live event
    /// sequences alone is inconclusive because some frames are filtered upstream.
    pub fn mark_gap(&mut self, gap: TimelineGap) {
        if gap.first_sequence <= gap.last_sequence {
            self.gaps.insert(gap);
        }
    }

    pub fn page(&self, offset: usize, limit: usize) -> TimelinePage<'_> {
        let start = offset.min(self.items.len());
        let end = start.saturating_add(limit).min(self.items.len());
        let previous = start.checked_sub(1).map(|i| item_order(&self.items[i]));
        let last = end.checked_sub(1).map(|i| item_order(&self.items[i]));
        let gaps = self
            .gaps
            .iter()
            .copied()
            .filter(|gap| {
                let after_previous =
                    previous.is_none_or(|key| (gap.generation, gap.last_sequence) > key);
                let before_last = end == self.items.len()
                    || last.is_some_and(|key| (gap.generation, gap.first_sequence) <= key);
                limit > 0 && offset <= self.items.len() && after_previous && before_last
            })
            .collect();
        TimelinePage {
            items: &self.items[start..end],
            next_offset: (start < end && end < self.items.len()).then_some(end),
            gaps,
        }
    }

    /// Project the live in-memory conversation into the read-only history
    /// shape used by the desktop history surface. Providers without a local
    /// transcript can still show the messages already received by this run.
    pub fn history_page(
        &self,
        from: Option<HistoryOffset>,
        through: Option<HistoryOffset>,
        max_items: usize,
        latest: bool,
    ) -> (HistoryPage, HistoryOffset) {
        let tail = HistoryOffset::at_byte(self.items.len() as u64);
        let end = through.map_or(tail.byte as usize, |offset| {
            (offset.byte as usize).min(tail.byte as usize)
        });
        let mut start = from.map_or(0, |offset| (offset.byte as usize).min(end));
        if latest && from.is_none() {
            start = end.saturating_sub(max_items.max(1));
        }
        let limit = max_items.max(1);
        let page_end = (start + limit).min(end);
        let items = self.items[start..page_end]
            .iter()
            .enumerate()
            .map(|(offset, item)| history_item(item, start + offset))
            .collect();
        (
            HistoryPage {
                items,
                next_offset: HistoryOffset::at_byte(page_end as u64),
                gaps: Vec::new(),
            },
            tail,
        )
    }

    pub(crate) fn replay_rows(
        &self,
        first_generation: u64,
        generation: u64,
    ) -> (Vec<HistoryRow>, Option<HistoryGapKind>) {
        let mut rows = Vec::new();
        let mut gap = None;
        let mut bytes = 0;
        for item in self
            .items
            .iter()
            .rev()
            .take_while(|item| item.id.generation >= first_generation)
        {
            if item.id.generation > generation {
                continue;
            }
            let (kind, payload) = match &item.kind {
                TimelineKind::UserText { text } => (HistoryItemKind::User, Value::String(text.clone())),
                TimelineKind::AssistantText { text, .. } => {
                    (HistoryItemKind::Assistant, Value::String(text.clone()))
                }
                TimelineKind::Tool { name, detail, status: Some(_), .. } => {
                    let Some(content) = detail
                        .output
                        .as_ref()
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                        .or_else(|| (!detail.stream.trim().is_empty()).then_some(detail.stream.as_str()))
                    else {
                        continue;
                    };
                    (HistoryItemKind::ToolResult, serde_json::json!({"name": name, "content": content}))
                }
                _ => continue,
            };
            let mut row = HistoryRow {
                id: format!("live:{}:{}", item.id.generation, item.sequence),
                kind,
                payload,
            };
            if bound_row(&mut row) {
                gap = Some(HistoryGapKind::OversizedRecord);
            }
            bytes += serde_json::to_vec(&row).map_or(0, |bytes| bytes.len());
            if rows.len() == 500 || bytes > 1024 * 1024 {
                gap = Some(HistoryGapKind::TruncatedBackfill);
                break;
            }
            rows.push(row);
        }
        rows.reverse();
        (rows, gap)
    }

    pub fn anchor_after(&self, id: &TimelineItemId) -> Option<usize> {
        self.positions.get(id).map(|index| index + 1)
    }

    fn insert(
        &mut self,
        id: TimelineItemId,
        sequence: u64,
        kind: impl FnOnce() -> TimelineKind,
    ) -> usize {
        if let Some(&index) = self.positions.get(&id) {
            return index;
        }
        let index = self
            .items
            .partition_point(|item| item_order(item) <= (id.generation, sequence));
        self.items.insert(
            index,
            TimelineItem {
                id,
                kind: kind(),
                sequence,
            },
        );
        self.update_positions_from(index);
        index
    }

    fn move_to_earlier_sequence(&mut self, id: &TimelineItemId, sequence: u64) {
        let index = self.positions[id];
        if sequence >= self.items[index].sequence {
            return;
        }
        let target = self.items[..index]
            .partition_point(|item| item_order(item) <= (id.generation, sequence));
        self.items[target..=index].rotate_right(1);
        self.items[target].sequence = sequence;
        self.update_positions_from(target);
    }

    fn update_positions_from(&mut self, index: usize) {
        for (offset, item) in self.items[index..].iter().enumerate() {
            self.positions.insert(item.id.clone(), index + offset);
        }
    }
}

fn item_order(item: &TimelineItem) -> (u64, u64) {
    (item.id.generation, item.sequence)
}

fn finished_text(role: MessageRole, text: String) -> TimelineKind {
    if role == MessageRole::User {
        TimelineKind::UserText { text }
    } else {
        TimelineKind::AssistantText {
            text,
            streaming: false,
        }
    }
}

fn history_item(item: &TimelineItem, offset: usize) -> HistoryItem {
    let (kind, payload) = match &item.kind {
        TimelineKind::UserText { text } => (HistoryItemKind::User, Value::String(text.clone())),
        TimelineKind::AssistantText { text, .. } => {
            (HistoryItemKind::Assistant, Value::String(text.clone()))
        }
        TimelineKind::Tool {
            name,
            status,
            detail,
            ..
        } => (
            HistoryItemKind::ToolUse,
            serde_json::json!({
                "name": name,
                "input": detail.input.clone(),
                "stream": detail.stream,
                "output": detail.output.clone(),
                "status": status.map(|status| format!("{status:?}")),
            }),
        ),
        TimelineKind::Approval { request_id, state } => (
            HistoryItemKind::Approval,
            serde_json::json!({"requestId": request_id, "state": format!("{state:?}")}),
        ),
        TimelineKind::Question { request_id, state } => (
            HistoryItemKind::Approval,
            serde_json::json!({"requestId": request_id, "state": format!("{state:?}")}),
        ),
        TimelineKind::BackgroundTask { task_id, status } => (
            HistoryItemKind::ToolResult,
            serde_json::json!({
                "taskId": task_id,
                "status": status.map(|status| format!("{status:?}")),
            }),
        ),
        TimelineKind::CompactionBoundary => (
            HistoryItemKind::Compaction,
            Value::String("对话已压缩".into()),
        ),
    };
    HistoryItem {
        id: format!("{}:{}", item.id.native_id, item.sequence),
        offset: HistoryOffset::at_byte(offset as u64),
        kind,
        payload,
    }
}

/// Keep only byte lengths for chunks, so late frames can be inserted without
/// storing a second copy of the streaming text.
fn insert_chunk(chunks: &mut Vec<(u64, usize)>, text: &mut String, sequence: u64, chunk: &str) {
    let index = chunks.partition_point(|&(previous, _)| previous < sequence);
    if index == chunks.len() {
        text.push_str(chunk);
    } else {
        let offset = chunks[..index].iter().map(|&(_, len)| len).sum();
        text.insert_str(offset, chunk);
    }
    chunks.insert(index, (sequence, chunk.len()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn envelope(sequence: u64, event: ConversationEvent) -> EventEnvelope {
        EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Dsh,
                card_id: "history-card".into(),
                session_id: "history-session".into(),
                generation: 1,
                sequence,
            },
            event,
        }
    }

    #[test]
    fn live_timeline_projects_to_readable_history_without_gaps() {
        let mut timeline = Timeline::default();
        timeline.apply(envelope(
            1,
            ConversationEvent::MessageDone {
                turn_id: "turn".into(),
                item_id: "user".into(),
                role: MessageRole::User,
                text: "用户消息".into(),
            },
        ));
        timeline.apply(envelope(
            2,
            ConversationEvent::MessageDone {
                turn_id: "turn".into(),
                item_id: "assistant".into(),
                role: MessageRole::Assistant,
                text: "助手回复".into(),
            },
        ));
        let (page, tail) = timeline.history_page(None, None, 100, true);
        assert_eq!(tail, HistoryOffset::at_byte(2));
        assert!(page.gaps.is_empty());
        assert_eq!(page.items.len(), 2);
        assert_eq!(page.items[0].kind, HistoryItemKind::User);
        assert_eq!(page.items[1].kind, HistoryItemKind::Assistant);
    }

    #[test]
    fn empty_live_timeline_projects_to_empty_history_without_a_gap() {
        let timeline = Timeline::default();
        let (page, tail) = timeline.history_page(None, None, 100, true);
        assert!(page.items.is_empty());
        assert!(page.gaps.is_empty());
        assert_eq!(page.next_offset, HistoryOffset::default());
        assert_eq!(tail, HistoryOffset::default());
    }

    #[test]
    fn error_is_recorded_as_a_non_streaming_assistant_text_and_deduplicated() {
        let mut timeline = Timeline::default();
        let event = envelope(
            3,
            ConversationEvent::Error {
                code: "MISSING_CREDENTIAL".into(),
                message: "no API key".into(),
                retryable: false,
            },
        );
        timeline.apply(event.clone());
        timeline.apply(event);

        assert_eq!(timeline.items().len(), 1);
        assert_eq!(timeline.items()[0].id.native_id, "error-3");
        assert_eq!(
            timeline.items()[0].kind,
            TimelineKind::AssistantText {
                text: "错误：no API key".into(),
                streaming: false,
            }
        );
    }
}
