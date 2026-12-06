use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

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
