use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

use super::history::{
    HistoryGapKind, HistoryItem, HistoryItemKind, HistoryOffset, HistoryPage, HistoryRow, bound_row,
};
use super::process_groups::{Boundary, ProcessGroups};
use super::{
    AssistantMessagePhase, ConversationEvent, EventEnvelope, EventMeta, MessageRole, ProcessGroup,
    ProviderId, RequestKind, RequestOutcome, RequestState, ToolActivityMetadata, ToolStatus,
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
    pub observed_at_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimelineKind {
    UserText {
        text: String,
        turn_id: String,
        unanswered: bool,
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
    pub provider: ProviderId,
    pub activity: Option<ToolActivityMetadata>,
    /// A later structured Codex activity update, kept apart from raw arguments.
    pub activity_input: Option<Value>,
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
    pub tool_id: Option<String>,
    pub kind: RequestKind,
    pub supports_updated_input: bool,
    pub cancel_supported: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveTurnStatus {
    Running,
    Completed,
    Interrupted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveTurnInfo {
    pub generation: u64,
    pub turn_id: String,
    pub start_sequence: u64,
    pub end_sequence: Option<u64>,
    pub started_at_ms: Option<u64>,
    pub ended_at_ms: Option<u64>,
    pub status: LiveTurnStatus,
}

#[derive(Default)]
pub struct Timeline {
    latest_replies: HashMap<(u64, String), TimelineItemId>,
    assistant_phases: HashMap<TimelineItemId, (Option<AssistantMessagePhase>, bool)>,
    checkpoints: HashMap<TimelineItemId, String>,
    turns: Vec<LiveTurnInfo>,
    items: Vec<TimelineItem>,
    positions: HashMap<TimelineItemId, usize>,
    seen: BTreeSet<(u64, u64)>,
    tools: HashMap<(u64, String), TimelineItemId>,
    early_tool_ends: HashMap<(u64, String), (ToolStatus, Option<Value>)>,
    tool_updates: HashMap<(u64, String), ToolUpdate>,
    stream_chunks: HashMap<TimelineItemId, Vec<(u64, usize)>>,
    requests: HashMap<TimelineItemId, TimelineRequest>,
    gaps: BTreeSet<TimelineGap>,
    process_groups: ProcessGroups,
    row_revision: u64,
}

#[derive(Default)]
struct ToolUpdate {
    name: ToolUpdateField<String>,
    input: ToolUpdateField<Value>,
    activity: ToolUpdateField<ToolActivityMetadata>,
}

#[derive(Default)]
struct ToolUpdateField<T> {
    sequence: u64,
    value: Option<T>,
}

impl<T> ToolUpdateField<T> {
    fn update(&mut self, sequence: u64, value: Option<T>) {
        if sequence >= self.sequence && value.is_some() {
            self.sequence = sequence;
            self.value = value;
        }
    }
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
        if let TurnStoppedLocally { turn_id } = event {
            // A local event can share a sequence number with the later native
            // end. Keep it out of the provider's sequence deduplication set.
            self.stop_live_turn_locally(&meta, &turn_id);
            self.process_groups.stop_turn_locally(&meta, turn_id);
            return;
        }
        let sequence = meta.sequence;
        if !self.seen.insert((meta.generation, sequence)) {
            return;
        }
        self.process_groups.observe_generation(meta.generation);

        match event {
            TurnStarted { turn_id } => {
                self.observe_turn_started(&meta, &turn_id);
                self.process_groups.start_turn(&meta, turn_id);
            }
            TurnEnded {
                turn_id,
                reason,
                detail,
            } => {
                // In ACP a failed prompt can have no response row at all.
                // Match its own turn, never another copy of the same text.
                if meta.provider == ProviderId::Antigravity
                    && reason == super::TurnEndReason::Failed
                    && let Some(item) = self.items.last_mut()
                    && item.id.generation == meta.generation && item.sequence < sequence
                    && let TimelineKind::UserText { turn_id: prompt, unanswered, .. } = &mut item.kind
                    && prompt == &turn_id
                {
                    *unanswered = true;
                    self.row_revision += 1;
                }
                if let Some(id) = self.latest_replies.remove(&(meta.generation, turn_id.clone()))
                    && reason == super::TurnEndReason::Completed
                {
                    let native = if meta.provider == ProviderId::Claude {
                        id.native_id.clone()
                    } else {
                        turn_id.clone()
                    };
                    self.checkpoints.insert(id, native);
                }
                self.observe_turn_ended(&meta, &turn_id, reason);
                self.process_groups.end_turn(&meta, turn_id, reason, detail);
            }
            CompactionBoundary => self.insert_compaction_boundary(&meta),
            ResponseRetry { partial_item_id: Some(item_id), .. } => {
                let id = TimelineItemId::new(&meta, ItemSource::Message, item_id);
                if let Some(&index) = self.positions.get(&id)
                    && matches!(self.items[index].kind, TimelineKind::AssistantText { streaming: true, .. })
                    && self.items[index].sequence < sequence
                {
                    self.items.remove(index);
                    self.positions.remove(&id);
                    self.stream_chunks.remove(&id);
                    self.process_groups.remove_assistant_boundary(&id);
                    self.update_positions_from(index);
                    self.row_revision += 1;
                }
            }
            MessageDelta {
                turn_id,
                item_id,
                text: delta,
            } => {
                self.ensure_turn_for_message(&meta, &turn_id);
                let id = TimelineItemId::new(&meta, ItemSource::Message, item_id);
                if !delta.trim().is_empty() {
                    self.process_groups.assistant_visible(&id, &meta);
                }
                let index = self.insert(id.clone(), sequence, || TimelineKind::AssistantText {
                    text: String::new(),
                    streaming: true,
                });
                if let TimelineKind::AssistantText {
                    text,
                    streaming: true,
                } = &mut self.items[index].kind
                {
                    let was_blank = text.trim().is_empty();
                    insert_chunk(
                        self.stream_chunks.entry(id.clone()).or_default(),
                        text,
                        sequence,
                        &delta,
                    );
                    if was_blank && !text.trim().is_empty() {
                        self.row_revision += 1;
                    }
                }
                self.move_to_earlier_sequence(&id, sequence);
            }
            MessagePhaseRecorded {
                turn_id,
                item_id,
                phase,
                async_delivery,
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Message, item_id);
                self.assistant_phases.insert(id.clone(), (phase, async_delivery));
                if (phase == Some(AssistantMessagePhase::Commentary) || async_delivery)
                    && self
                        .latest_replies
                        .get(&(meta.generation, turn_id.clone()))
                        == Some(&id)
                {
                    self.latest_replies.remove(&(meta.generation, turn_id));
                }
                self.row_revision += 1;
            }
            MessageDone {
                turn_id,
                item_id,
                role,
                mut text,
            } => {
                if role == MessageRole::System {
                    return;
                }
                self.ensure_turn_for_message(&meta, &turn_id);
                let id = TimelineItemId::new(&meta, ItemSource::Message, item_id);
                if role == MessageRole::Assistant
                    && !self
                        .assistant_phases
                        .get(&id)
                        .is_some_and(|(p, a)| *p == Some(AssistantMessagePhase::Commentary) || *a)
                {
                    self.latest_replies.insert((meta.generation, turn_id.clone()), id.clone());
                }
                if role == MessageRole::Assistant && !text.trim().is_empty() {
                    self.process_groups.assistant_visible(&id, &meta);
                } else if role == MessageRole::User && !self.positions.contains_key(&id) {
                    self.process_groups.cut(&meta, Boundary::VisibleRow);
                }
                if let Some(&index) = self.positions.get(&id) {
                    let TimelineKind::AssistantText {
                        text: previous,
                        streaming: true,
                    } = &mut self.items[index].kind
                    else {
                        return;
                    };
                    let was_blank = previous.trim().is_empty();
                    if text.is_empty() {
                        text = std::mem::take(previous);
                    }
                    if was_blank != text.trim().is_empty() {
                        self.row_revision += 1;
                    }
                    self.items[index].kind = finished_text(role, text, turn_id);
                    self.stream_chunks.remove(&id);
                    self.move_to_earlier_sequence(&id, sequence);
                } else {
                    self.insert(id, sequence, || finished_text(role, text, turn_id));
                }
            }
            ToolStarted {
                tool_id,
                item_id,
                name,
                input,
                activity,
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Tool, item_id);
                let key = (meta.generation, tool_id.clone());
                if self.tools.contains_key(&key) || self.positions.contains_key(&id) {
                    return;
                }
                self.tools.insert(key.clone(), id.clone());
                let replay = activity.as_ref().is_some_and(|activity| activity.replay);
                if request_tool(meta.provider, &name) {
                    self.process_groups
                        .represent_by_request(&meta, tool_id.clone(), None);
                } else if replay {
                    self.process_groups.cut(&meta, Boundary::VisibleRow);
                } else if !self
                    .process_groups
                    .represented_by_request(meta.generation, &tool_id)
                {
                    self.process_groups.add(id.clone(), sequence);
                }
                let (status, output) = self
                    .early_tool_ends
                    .remove(&key)
                    .map_or((None, None), |(status, output)| (Some(status), output));
                let index = self.insert(id, sequence, || TimelineKind::Tool {
                    tool_id,
                    name,
                    status,
                    detail: ToolDetail {
                        input,
                        stream: String::new(),
                        output,
                        provider: meta.provider,
                        activity,
                        activity_input: None,
                    },
                    collapsed: true,
                });
                if let Some(update) = self.tool_updates.get_mut(&key) {
                    update.apply(&mut self.items[index].kind);
                }
            }
            ToolUpdated {
                tool_id,
                name,
                input,
                activity,
            } => {
                let key = (meta.generation, tool_id);
                let update = self.tool_updates.entry(key.clone()).or_default();
                update.name.update(sequence, name);
                update.input.update(sequence, input);
                update.activity.update(sequence, activity);
                if let Some(id) = self.tools.get(&key) {
                    update.apply(&mut self.items[self.positions[id]].kind);
                }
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
                let key = (meta.generation, tool_id);
                if let Some(id) = self.tools.get(&key) {
                    if let TimelineKind::Tool { status, detail, .. } =
                        &mut self.items[self.positions[id]].kind
                    {
                        if status.is_none() {
                            *status = Some(outcome);
                            detail.output = output;
                            self.stream_chunks.remove(id);
                        } else if detail.output.is_none() && *status == Some(outcome) {
                            detail.output = output;
                        }
                    }
                } else if self.early_tool_ends.len() < 128 {
                    self.early_tool_ends.entry(key).or_insert((outcome, output));
                }
            }
            ApprovalRequested {
                request_id,
                tool_id,
                tool,
                input,
                options,
                supports_updated_input,
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Approval, request_id.clone());
                self.observe_request(&meta, &id, tool_id.clone());
                self.insert(id.clone(), sequence, || TimelineKind::Approval {
                    request_id,
                    state: RequestState::Pending,
                });
                self.requests.entry(id).or_insert(TimelineRequest {
                    meta,
                    tool_id,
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
                tool_id,
                questions,
                cancel_supported,
            } => {
                let id = TimelineItemId::new(&meta, ItemSource::Question, request_id.clone());
                self.observe_request(&meta, &id, tool_id.clone());
                self.insert(id.clone(), sequence, || TimelineKind::Question {
                    request_id,
                    state: RequestState::Pending,
                });
                self.requests.entry(id).or_insert(TimelineRequest {
                    meta,
                    tool_id,
                    kind: RequestKind::Question { questions },
                    supports_updated_input: false,
                    cancel_supported,
                });
            }
            BackgroundTaskStarted { task_id, .. } => {
                let id = TimelineItemId::new(&meta, ItemSource::BackgroundTask, task_id.clone());
                if !self.positions.contains_key(&id) {
                    self.process_groups.cut(&meta, Boundary::Background);
                }
                self.insert(id, sequence, || TimelineKind::BackgroundTask {
                    task_id,
                    status: None,
                });
            }
            BackgroundTaskEnded { task_id, status } => {
                let id = TimelineItemId::new(&meta, ItemSource::BackgroundTask, task_id.clone());
                if !self.positions.contains_key(&id) {
                    self.process_groups.cut(&meta, Boundary::Background);
                }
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
                self.process_groups.cut(&meta, Boundary::Error);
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

    pub fn turns(&self) -> &[LiveTurnInfo] {
        &self.turns
    }

    pub fn assistant_message_meta(
        &self,
        id: &TimelineItemId,
    ) -> (Option<AssistantMessagePhase>, bool) {
        self.assistant_phases
            .get(id)
            .copied()
            .unwrap_or((None, false))
    }

    pub fn has_checkpoint(&self, id: &TimelineItemId) -> bool {
        self.checkpoints.contains_key(id)
    }

    pub fn turn_for_item(&self, item: &TimelineItem) -> Option<&LiveTurnInfo> {
        self.turns
            .iter()
            .rev()
            .find(|turn| {
                turn.generation == item.id.generation
                    && turn.start_sequence <= item.sequence
                    && turn.end_sequence.is_none_or(|end| item.sequence <= end)
            })
    }

    fn observe_turn_started(&mut self, meta: &EventMeta, turn_id: &str) {
        let now = now_unix_ms();
        for existing in &mut self.turns {
            if existing.status == LiveTurnStatus::Running
                && (existing.generation < meta.generation
                    || (existing.generation == meta.generation && existing.turn_id != turn_id))
            {
                existing.status = LiveTurnStatus::Interrupted;
                existing.end_sequence.get_or_insert(meta.sequence.saturating_sub(1));
                existing.ended_at_ms.get_or_insert_with(|| now.unwrap_or(0));
            }
        }
        if let Some(turn) = self
            .turns
            .iter_mut()
            .find(|t| t.generation == meta.generation && t.turn_id == turn_id)
        {
            turn.start_sequence = turn.start_sequence.min(meta.sequence);
            if turn.started_at_ms.is_none() {
                turn.started_at_ms = now;
            }
        } else {
            self.turns.push(LiveTurnInfo {
                generation: meta.generation,
                turn_id: turn_id.to_owned(),
                start_sequence: meta.sequence,
                end_sequence: None,
                started_at_ms: now,
                ended_at_ms: None,
                status: LiveTurnStatus::Running,
            });
        }
        self.row_revision += 1;
    }

    fn ensure_turn_for_message(&mut self, meta: &EventMeta, turn_id: &str) {
        if turn_id.is_empty() {
            return;
        }
        if let Some(turn) = self
            .turns
            .iter_mut()
            .find(|t| t.generation == meta.generation && t.turn_id == turn_id)
        {
            turn.start_sequence = turn.start_sequence.min(meta.sequence);
        } else {
            self.turns.push(LiveTurnInfo {
                generation: meta.generation,
                turn_id: turn_id.to_owned(),
                start_sequence: meta.sequence,
                end_sequence: None,
                started_at_ms: now_unix_ms(),
                ended_at_ms: None,
                status: LiveTurnStatus::Running,
            });
        }
    }

    fn stop_live_turn_locally(&mut self, meta: &EventMeta, turn_id: &str) {
        if let Some(turn) = self
            .turns
            .iter_mut()
            .rev()
            .find(|t| t.generation == meta.generation && (t.turn_id == turn_id || turn_id.is_empty()))
            && turn.status == LiveTurnStatus::Running
        {
            turn.status = LiveTurnStatus::Interrupted;
            turn.end_sequence = Some(meta.sequence);
            turn.ended_at_ms = now_unix_ms();
            self.row_revision += 1;
        }
    }

    fn observe_turn_ended(&mut self, meta: &EventMeta, turn_id: &str, reason: super::TurnEndReason) {
        let status = match reason {
            super::TurnEndReason::Completed => LiveTurnStatus::Completed,
            super::TurnEndReason::Interrupted => LiveTurnStatus::Interrupted,
            super::TurnEndReason::Failed => LiveTurnStatus::Failed,
        };
        let now = now_unix_ms();
        if let Some(turn) = self
            .turns
            .iter_mut()
            .rev()
            .find(|t| t.generation == meta.generation && t.turn_id == turn_id)
        {
            turn.status = status;
            turn.end_sequence = Some(turn.end_sequence.map_or(meta.sequence, |e| e.max(meta.sequence)));
            if turn.ended_at_ms.is_none() {
                turn.ended_at_ms = now;
            }
            self.row_revision += 1;
        } else {
            self.turns.push(LiveTurnInfo {
                generation: meta.generation,
                turn_id: turn_id.to_owned(),
                start_sequence: 0,
                end_sequence: Some(meta.sequence),
                started_at_ms: None,
                ended_at_ms: now,
                status,
            });
            self.row_revision += 1;
        }
    }

    /// Changes when live row order or process membership can change. Text,
    /// detail and status updates can repaint without rebuilding the row index.
    pub fn live_layout_revision(&self) -> (u64, u64) {
        (self.row_revision, self.process_groups.layout_revision)
    }

    /// Live grouping is queried by any member ID. History rows use their
    /// existing projection and do not consult this index.
    pub fn process_group_for(&self, id: &TimelineItemId) -> Option<ProcessGroup<'_>> {
        let item = self.item(id)?;
        if !matches!(item.kind, TimelineKind::Tool { .. }) {
            return None;
        }
        self.process_groups
            .get(id.generation, item.sequence, |member| {
                matches!(
                    self.item(member).map(|item| &item.kind),
                    Some(TimelineKind::Tool {
                        status: Some(_),
                        ..
                    })
                )
            })
    }

    pub fn tool_is_represented_by_request(&self, id: &TimelineItemId) -> bool {
        match self.item(id).map(|item| &item.kind) {
            Some(TimelineKind::Tool {
                tool_id, detail, ..
            }) => {
                !detail
                    .activity
                    .as_ref()
                    .is_some_and(|activity| activity.replay)
                    && self
                        .process_groups
                        .represented_by_request(id.generation, tool_id)
            }
            _ => false,
        }
    }

    fn observe_request(&mut self, meta: &EventMeta, id: &TimelineItemId, tool_id: Option<String>) {
        if !self.positions.contains_key(id) {
            self.process_groups.cut(meta, Boundary::VisibleRow);
        }
        if let Some(tool_id) = tool_id {
            let sequence = self
                .tools
                .get(&(meta.generation, tool_id.clone()))
                .and_then(|id| self.item(id))
                .map(|item| item.sequence);
            self.process_groups
                .represent_by_request(meta, tool_id, sequence);
        }
    }

    pub fn request(&self, id: &TimelineItemId) -> Option<&TimelineRequest> {
        self.requests.get(id)
    }

    /// Returns `Some(elapsed_seconds)` when this request's linked tool call is
    /// currently running (`status == None`), or `None` once the tool has ended
    /// (or if no linked tool exists).
    pub fn request_running_tool(&self, request: &TimelineRequest) -> Option<Option<u64>> {
        let tool_id = request.tool_id.as_deref()?;
        let item_id = self.tools.get(&(request.meta.generation, tool_id.to_owned()))?;
        match &self.item(item_id)?.kind {
            TimelineKind::Tool {
                status: None,
                detail,
                ..
            } => Some(detail.activity.as_ref().and_then(|a| a.elapsed_seconds)),
            _ => None,
        }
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
        self.process_groups.cut(meta, Boundary::VisibleRow);
        self.insert(id, meta.sequence, || TimelineKind::CompactionBoundary);
    }

    /// Record an actual gap reported by history loading. A jump in live event
    /// sequences alone is inconclusive because some frames are filtered upstream.
    pub fn mark_gap(&mut self, gap: TimelineGap) {
        if gap.first_sequence <= gap.last_sequence && self.gaps.insert(gap) {
            self.process_groups
                .cut_at(gap.generation, gap.first_sequence, Boundary::VisibleRow);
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
        self.collect_rows(first_generation, generation, None)
    }

    fn collect_rows(
        &self,
        first_generation: u64,
        generation: u64,
        submissions: Option<&super::continuation::Submissions>,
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
                TimelineKind::UserText { text, unanswered, .. } => stored_prompt(text, *unanswered),
                TimelineKind::AssistantText { text, .. } => {
                    (HistoryItemKind::Assistant, Value::String(text.clone()))
                }
                TimelineKind::Question { state: RequestState::Acknowledged, request_id } => {
                    let Some(request) = self.requests.get(&item.id) else { continue };
                    let RequestKind::Question { questions } = &request.kind else { continue };
                    let Some((id, answers)) = submissions.and_then(|s| s.get(&request.meta)) else {
                        continue;
                    };
                    if id != request_id {
                        continue;
                    }
                    let Some(pairs) = super::history::AnsweredQuestion::from_response(questions, answers) else {
                        continue;
                    };
                    (HistoryItemKind::User, serde_json::json!({"questionReply": pairs}))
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
                timestamp_ms: item.observed_at_ms,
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

    pub(crate) fn continuation_window(
        &self,
        first: u64,
        generation: u64,
        submissions: &super::continuation::Submissions,
    ) -> super::continuation::Window {
        let (rows, gap) = self.collect_rows(first, generation, Some(submissions));
        let mut window = super::continuation::Window { rows, partial: gap.is_some(), ..Default::default() };
        for item in self.items.iter().rev().take_while(|item| item.id.generation >= first) {
            if item.id.generation <= generation && let Some(native) = self.checkpoints.get(&item.id) {
                window.checkpoints.insert(format!("live:{}:{}", item.id.generation, item.sequence), native.clone());
            }
        }
        window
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
        let kind = kind();
        let observed_at_ms = matches!(kind, TimelineKind::UserText { .. })
            .then(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok())
            .flatten()
            .map(|elapsed| elapsed.as_millis() as u64);
        self.items.insert(
            index,
            TimelineItem {
                id,
                kind,
                sequence,
                observed_at_ms,
            },
        );
        self.row_revision += 1;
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
        self.row_revision += 1;
        self.update_positions_from(target);
    }

    fn update_positions_from(&mut self, index: usize) {
        for (offset, item) in self.items[index..].iter().enumerate() {
            self.positions.insert(item.id.clone(), index + offset);
        }
    }
}

impl ToolUpdate {
    fn apply(&mut self, tool: &mut TimelineKind) {
        if let TimelineKind::Tool { name, detail, .. } = tool {
            if let Some(updated_name) = self.name.value.take() {
                *name = updated_name;
            }
            if let Some(input) = self.input.value.take() {
                if detail.provider == ProviderId::Codex {
                    detail.activity_input = Some(input);
                } else {
                    detail.input = input;
                }
            }
            if let Some(activity) = self.activity.value.take() {
                detail.activity = Some(activity);
            }
        }
    }
}

fn request_tool(provider: ProviderId, name: &str) -> bool {
    match provider {
        ProviderId::Claude => name == "AskUserQuestion",
        ProviderId::Codex => name == "requestUserInput",
        ProviderId::Dsh => matches!(name, "ask_user_question" | "request_user_input"),
        ProviderId::Antigravity => false,
    }
}

fn item_order(item: &TimelineItem) -> (u64, u64) {
    (item.id.generation, item.sequence)
}

fn now_unix_ms() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_millis() as u64)
}

fn finished_text(role: MessageRole, text: String, turn_id: String) -> TimelineKind {
    if role == MessageRole::User {
        TimelineKind::UserText { text, turn_id, unanswered: false }
    } else {
        TimelineKind::AssistantText {
            text,
            streaming: false,
        }
    }
}

fn stored_prompt(text: &str, unanswered: bool) -> (HistoryItemKind, Value) {
    (HistoryItemKind::User, if unanswered {
        serde_json::json!({"content": text, "noRecordedReply": true})
    } else {
        Value::String(text.to_owned())
    })
}

fn history_item(item: &TimelineItem, offset: usize) -> HistoryItem {
    let (kind, payload) = match &item.kind {
        TimelineKind::UserText { text, unanswered, .. } => stored_prompt(text, *unanswered),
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
    fn a_failed_acp_prompt_keeps_its_own_receipt_after_an_identical_retry() {
        use super::super::TurnEndReason;
        let mut timeline = Timeline::default();
        let mut deliver = |sequence, event| {
            let mut item = envelope(sequence, event);
            item.meta.provider = ProviderId::Antigravity;
            timeline.apply(item);
        };
        let ask = |id: &str| ConversationEvent::MessageDone {
            role: MessageRole::User, turn_id: id.into(), item_id: id.into(), text: "again".into(),
        };
        let fail = |id: &str| ConversationEvent::TurnEnded {
            turn_id: id.into(), reason: TurnEndReason::Failed, detail: None,
        };
        deliver(1, ask("first"));
        deliver(2, fail("first"));
        deliver(3, ask("second"));
        deliver(4, fail("first"));
        deliver(5, ConversationEvent::MessageDone {
            role: MessageRole::Assistant, turn_id: "second".into(), item_id: "answer".into(), text: "OK".into(),
        });
        let (rows, _) = timeline.replay_rows(1, 1);
        assert_eq!(rows[0].payload, serde_json::json!({"content": "again", "noRecordedReply": true}));
        assert_eq!(rows[1].payload, "again");
        assert_eq!(rows[2].payload, "OK");
    }

    #[test]
    fn continuation_quotes_only_the_acknowledged_choice_from_the_same_request() {
        use super::super::{Question, QuestionAnswer, QuestionOption, continuation::{Purpose, Submissions}};

        let mut timeline = Timeline::default();
        let request = envelope(3, ConversationEvent::QuestionRequested {
            request_id: "form".into(),
            tool_id: None,
            cancel_supported: true,
            questions: vec![Question {
                id: "item".into(),
                header: None,
                prompt: "哪一项？".into(),
                options: ["忽略", "海边"].into_iter().enumerate().map(|(i, label)| QuestionOption {
                    id: format!("native-{i}"),
                    label: label.into(),
                    description: Some("不要交接说明".into()),
                }).collect(),
                multiple: true,
                required: true,
                allow_free_text: true,
            }],
        });
        let meta = request.meta.clone();
        timeline.apply(request);
        let answers = vec![QuestionAnswer {
            question_id: "item".into(),
            selected_option_ids: vec!["native-1".into()],
            free_text: Some("日落".into()),
        }];
        let submissions = Submissions::from([(meta.clone(), ("form".into(), answers.clone()))]);
        let resolve = |outcome| envelope(3, ConversationEvent::RequestResolved {
            request_id: "form".into(),
            outcome,
        });
        let rows = |timeline: &Timeline, answers: &Submissions| {
            timeline.continuation_window(1, 1, answers).visible()
        };
        assert!(rows(&timeline, &submissions).is_empty());
        timeline.apply(resolve(RequestOutcome::DeliveryUnknown));
        assert!(rows(&timeline, &submissions).is_empty());
        timeline.apply(resolve(RequestOutcome::Answered));
        let mut other = meta.clone();
        other.session_id = "another".into();
        let wrong = Submissions::from([
            (other, ("form".into(), answers.clone())),
            (meta, ("other".into(), answers)),
        ]);
        assert!(rows(&timeline, &wrong).is_empty());
        timeline.apply(envelope(4, ConversationEvent::MessageDone {
            turn_id: "turn".into(),
            item_id: "done".into(),
            role: MessageRole::Assistant,
            text: "已登记".into(),
        }));
        let window = timeline.continuation_window(1, 1, &submissions);
        let cut = |purpose, id| window.cut(
            purpose, Some(id), ProviderId::Dsh, "card", "thread", "test", std::path::Path::new("/"),
        );
        assert!(cut(Purpose::Edit, "live:1:3").is_err());
        let branch = cut(Purpose::Branch, "live:1:4").unwrap();
        assert_eq!(branch.rows.len(), 2);
        assert!(branch.rows[0].user && !branch.rows[1].user);
        let prompt = branch.handoff();
        assert!(prompt.contains("哪一项？") && prompt.contains("海边, 日落"));
        assert!(!prompt.contains("忽略") && !prompt.contains("native-") && !prompt.contains("说明"));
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
