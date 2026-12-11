use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, Ordering},
};

use matou_native_runtime::conversation::{
    ProviderId,
    history::{
        HistoryResult, HistoryRow, ReplayBinding, ReplayCursor, ReplayPosition, ReplayRequest,
        ReplayScope,
    },
};

use super::{
    history_process_group::{HistoryEntry, HistoryProcessGroup, project_page},
    process_group_view::{GroupDisclosure, GroupHeader},
    *,
};

const READING_HISTORY: &str = "正在读取会话记录…";
const HISTORY_GAP: &str = "完整历史暂不可回填";

static NEXT_READ: AtomicU64 = AtomicU64::new(1);

pub(super) fn request(scope: ReplayScope, position: ReplayPosition) -> ReplayRequest {
    ReplayRequest {
        id: NEXT_READ.fetch_add(1, Ordering::Relaxed),
        scope,
        position,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RowAnchor {
    History(String),
    Live(TimelineItemId),
    Process(
        matou_native_runtime::conversation::ProcessGroupId,
        TimelineItemId,
    ),
}

pub(super) enum ReplayRow {
    Plain(HistoryRow),
    Group {
        snapshot: String,
        group: HistoryProcessGroup,
        disclosure: GroupDisclosure,
    },
}

impl ReplayRow {
    pub(super) fn first(&self) -> &HistoryRow {
        match self {
            Self::Plain(row) => row,
            Self::Group { group, .. } => &group.members[0],
        }
    }

    pub(super) fn focus_scope(&self) -> Option<FocusHandle> {
        match self {
            Self::Plain(_) => None,
            Self::Group { disclosure, .. } => Some(disclosure.scope()),
        }
    }
}

#[derive(Default)]
pub(super) struct ReplayRows {
    pub(super) rows: VecDeque<ReplayRow>,
    positions_from_end: HashMap<String, usize>,
}

impl ReplayRows {
    pub(super) fn project(
        &self,
        provider: ProviderId,
        rows: impl IntoIterator<Item = Option<HistoryRow>>,
        unlocated_gap: bool,
    ) -> Vec<HistoryEntry> {
        let mut seen = HashSet::new();
        let rows = rows.into_iter().map(|row| {
            row.filter(|row| {
                !self.positions_from_end.contains_key(&row.id) && seen.insert(row.id.clone())
            })
        });
        if unlocated_gap || provider == ProviderId::Codex {
            // A page-level gap does not say which rows straddle it.
            rows.flatten()
                .filter(|row| !super::history_process_group::blank_assistant(row))
                .map(HistoryEntry::Row)
                .collect()
        } else {
            project_page(provider, rows)
        }
    }

    pub(super) fn prepend(
        &mut self,
        snapshot: &str,
        entries: Vec<HistoryEntry>,
        mut disclosure: impl FnMut(&str) -> GroupDisclosure,
    ) {
        for entry in entries.into_iter().rev() {
            let position = self.rows.len();
            let row = match entry {
                HistoryEntry::Row(row) => {
                    self.positions_from_end.insert(row.id.clone(), position);
                    ReplayRow::Plain(row)
                }
                HistoryEntry::Group(group) => {
                    for member in &group.members {
                        self.positions_from_end.insert(member.id.clone(), position);
                    }
                    ReplayRow::Group {
                        snapshot: snapshot.to_owned(),
                        disclosure: disclosure(&group.members[0].id),
                        group,
                    }
                }
            };
            self.rows.push_front(row);
        }
    }

    pub(super) fn index(&self, id: &str) -> Option<usize> {
        self.positions_from_end
            .get(id)
            .map(|end| self.rows.len() - 1 - end)
    }

    pub(super) fn toggle(
        &mut self,
        snapshot: &str,
        first: &str,
        window: &mut Window,
        cx: &App,
    ) -> Option<(usize, FocusHandle, bool)> {
        let index = self.index(first)?;
        let ReplayRow::Group {
            snapshot: current,
            group,
            disclosure,
        } = &mut self.rows[index]
        else {
            return None;
        };
        if snapshot != current || group.members[0].id != first {
            return None;
        }
        let closed = disclosure.toggle(false, window, cx);
        Some((index, disclosure.scope(), closed))
    }
}

#[derive(Default)]
pub(super) struct ReplayTimeline {
    binding: Option<ReplayBinding>,
    entries: ReplayRows,
    expanded: HashSet<String>,
    earlier: Option<ReplayCursor>,
    pending: Option<ReplayRequest>,
    retry: Option<ReplayPosition>,
    gap: bool,
    disconnected: bool,
}

impl ReplayTimeline {
    fn header(&self) -> bool {
        self.pending.is_some() || self.earlier.is_some() || self.gap || self.retry.is_some()
    }

    fn header_len(&self) -> usize {
        usize::from(self.header())
    }

    pub(super) fn prefix_len(&self) -> usize {
        self.header_len() + self.entries.rows.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.rows.is_empty() && !self.header()
    }

    pub(super) fn accepts(&self, envelope: &EventEnvelope) -> bool {
        self.binding.as_ref().is_none_or(|binding| {
            binding.provider == envelope.meta.provider
                && binding.session_id == envelope.meta.session_id
                && binding.generation <= envelope.meta.generation
        })
    }
}

impl ConversationView {
    pub(super) fn bind_history(&mut self, binding: ReplayBinding, cx: &mut Context<Self>) {
        let previous = self.replay.binding.as_ref();
        if previous == Some(&binding) && !self.replay.disconnected {
            return;
        }
        let different_history = self.replay.disconnected
            || previous.is_some_and(|old| {
                old.provider != binding.provider || old.session_id != binding.session_id
            });
        if different_history {
            self.timeline = Timeline::default();
            self.live_rows = LiveRows::default();
            self.latest_worker_event = None;
            self.replay = ReplayTimeline::default();
            self.expanded_tools.clear();
            self.request_controls.clear();
            self.request_in_flight = None;
            self.pinned_request = None;
            self.request_focus = None;
            self.usage = None;
            self.follow_tail = true;
            self.scroll_anchor = None;
            self.list.reset(0);
            self.history_panel = HistoryPanel::default();
            self.panel_request = None;
            self.history_detail = None;
            self.history_pending = false;
            self.history_starts.clear();
        }

        let previous = self.replay.binding.replace(binding.clone());
        if previous
            .as_ref()
            .is_some_and(|old| old.snapshot == binding.snapshot)
        {
            return;
        }
        if previous.is_some()
            && (!self.replay.entries.rows.is_empty() || !self.timeline.items().is_empty())
        {
            // The view still has content from the same identity. A new file tail
            // may include it, so keep this view's rows and expose the gap.
            let old_header = self.replay.header_len();
            let offset = self.list.logical_scroll_top();
            self.replay.pending = None;
            self.replay.retry = None;
            self.replay.earlier = None;
            self.replay.gap = true;
            self.splice_history(old_header, 0, offset);
        } else if binding.read_on_mount {
            self.request_timeline_history(ReplayPosition::Latest, cx);
        }
    }

    pub(crate) fn history_disconnected(&mut self) {
        if self.replay.binding.is_some() {
            self.replay.disconnected = true;
            if let Some(read) = self.replay.pending.take() {
                self.replay.retry = Some(read.position);
            }
        }
        if self.history_pending {
            self.history_pending = false;
            self.history_failed = true;
        }
        self.panel_request = None;
    }

    pub(super) fn request_timeline_history(
        &mut self,
        position: ReplayPosition,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = &self.replay.binding else {
            return;
        };
        if self.replay.pending.is_some() {
            return;
        }
        let old_header = self.replay.header_len();
        let offset = self.list.logical_scroll_top();
        let read = request(
            ReplayScope::Timeline {
                snapshot: binding.snapshot.clone(),
            },
            position.clone(),
        );
        self.replay.retry = None;
        if self.send_action.as_ref().is_some_and(|send| {
            send(ConversationAction::ReadHistory {
                from: None,
                through: None,
                request: Some(read.clone()),
            })
        }) {
            self.replay.pending = Some(read);
        } else {
            self.replay.retry = Some(position);
        }
        self.splice_history(old_header, 0, offset);
        cx.notify();
    }

    fn receive_timeline_history(
        &mut self,
        read: ReplayRequest,
        result: HistoryResult,
        cx: &mut Context<Self>,
    ) {
        if self.replay.pending.as_ref() != Some(&read) || self.replay.disconnected {
            return;
        }
        let old_header = self.replay.header_len();
        let offset = self.list.logical_scroll_top();
        self.replay.pending = None;
        let mut inserted = 0;
        if let HistoryResult::Page(page) = result
            && let Some(binding) = self
                .replay
                .binding
                .as_ref()
                .filter(|binding| binding.snapshot == page.snapshot)
        {
            let entries = self.replay.entries.project(
                binding.provider,
                page.rows.into_iter().map(Some),
                page.gap.is_some(),
            );
            inserted = entries.len();
            self.replay
                .entries
                .prepend(&page.snapshot, entries, |_| GroupDisclosure::new(cx));
            self.replay.earlier = page.earlier;
            self.replay.gap |= page.gap.is_some();
        } else {
            self.replay.retry = Some(read.position);
        }
        self.splice_history(old_header, inserted, offset);
    }

    fn splice_history(&mut self, old_header: usize, inserted: usize, offset: ListOffset) {
        if old_header != self.replay.header_len() || inserted != 0 {
            let header = (0..self.replay.header_len()).map(|_| None);
            let rows = self
                .replay
                .entries
                .rows
                .iter()
                .take(inserted)
                .map(ReplayRow::focus_scope);
            self.list
                .splice_focusable(0..old_header, header.chain(rows));
        }
        self.restore_scroll(offset.offset_in_item);
    }

    pub(super) fn row_count(&self) -> usize {
        self.replay.prefix_len() + self.live_rows.rows.len()
    }

    pub(super) fn anchor_at(&self, index: usize) -> Option<RowAnchor> {
        if index < self.replay.prefix_len() {
            self.replay
                .entries
                .rows
                .get(index.saturating_sub(self.replay.header_len()))
                .map(|row| RowAnchor::History(row.first().id.clone()))
        } else {
            self.live_rows
                .rows
                .get(index - self.replay.prefix_len())
                .map(|row| match row {
                    super::process_group_view::LiveRow::Item(id) => RowAnchor::Live(id.clone()),
                    super::process_group_view::LiveRow::Group(group, first) => {
                        RowAnchor::Process(*group, first.clone())
                    }
                })
        }
    }

    pub(super) fn anchor_index(&self, anchor: &RowAnchor) -> Option<usize> {
        match anchor {
            RowAnchor::History(id) => self
                .replay
                .entries
                .index(id)
                .map(|index| self.replay.header_len() + index),
            RowAnchor::Live(id) => self
                .live_rows
                .positions
                .get(id)
                .map(|index| self.replay.prefix_len() + index),
            RowAnchor::Process(group, first) => self
                .live_rows
                .group_positions
                .get(group)
                .or_else(|| self.live_rows.positions.get(first))
                .map(|index| self.replay.prefix_len() + index),
        }
    }

    pub(super) fn restore_scroll(&self, offset: Pixels) {
        if self.follow_tail {
            self.list.scroll_to(ListOffset {
                item_ix: self.row_count(),
                offset_in_item: px(0.),
            });
        } else if let Some(index) = self
            .scroll_anchor
            .as_ref()
            .and_then(|anchor| self.anchor_index(anchor))
        {
            self.list.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: offset,
            });
        }
    }

    pub(super) fn render_list_row(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let previous = index.checked_sub(1).map(|index| self.flow_kind(index));
        self.render_list_content(index, window, cx)
            .pt(px(flow_gap(previous, self.flow_kind(index))))
            .when(index + 1 == self.row_count(), |row| row.pb(px(16.)))
    }

    fn flow_kind(&self, index: usize) -> FlowKind {
        if let Some(row) = index
            .checked_sub(self.replay.header_len())
            .and_then(|i| self.replay.entries.rows.get(i))
        {
            return row.first().kind.into();
        }
        index
            .checked_sub(self.replay.prefix_len())
            .map_or(FlowKind::Other, |index| self.live_flow_kind(index))
    }

    fn render_list_content(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if self.replay.header() && index == 0 {
            return self.render_timeline_history_control(cx);
        }
        if let Some(row) = index
            .checked_sub(self.replay.header_len())
            .and_then(|i| self.replay.entries.rows.get(i))
        {
            return self.render_replay_row(HistorySurface::Timeline, row, window, cx);
        }
        index
            .checked_sub(self.replay.prefix_len())
            .map_or_else(div, |index| self.render_live_row(index, window, cx))
    }

    pub(super) fn render_replay_row(
        &self,
        surface: HistorySurface,
        row: &ReplayRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        match row {
            ReplayRow::Plain(row) => {
                self.render_history_row(surface, row.kind, &row.id, &row.payload, window, cx)
            }
            ReplayRow::Group {
                snapshot,
                group,
                disclosure,
            } => self.render_history_group(surface, snapshot, group, disclosure, window, cx),
        }
    }

    fn render_history_group(
        &self,
        surface: HistorySurface,
        snapshot: &str,
        group: &HistoryProcessGroup,
        disclosure: &GroupDisclosure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let first = group.members[0].id.clone();
        let snapshot = snapshot.to_owned();
        self.render_process_group(
            GroupHeader {
                key: format!("history-process:{surface:?}:{snapshot}:{first}").into(),
                selector: format!("conversation-history-process-head-{first}"),
                status: group.status,
                activity: &group.activity,
                reason: None,
                full_reason: None,
            },
            disclosure,
            window,
            cx,
            move |view, window, cx| match surface {
                HistorySurface::Timeline => {
                    view.toggle_history_group(&snapshot, &first, window, cx)
                }
                HistorySurface::Panel => view.toggle_panel_group(&snapshot, &first, window, cx),
            },
            |_, window, cx| {
                let members = group
                    .members
                    .iter()
                    .map(|row| (format!("history-process-member:{}", row.id).into(), row));
                self.render_process_members(
                    disclosure,
                    members,
                    window,
                    cx,
                    |row, scroll, window, cx| {
                        (
                            self.render_history_content(
                                surface,
                                row.kind,
                                &row.id,
                                &row.payload,
                                Some(scroll),
                                window,
                                cx,
                            ),
                            self.history_detail_expanded(surface, &row.id),
                        )
                    },
                )
            },
        )
    }

    fn toggle_history_group(
        &mut self,
        snapshot: &str,
        first: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((index, scope, closed)) =
            self.replay.entries.toggle(snapshot, first, window, cx)
        {
            self.refresh_process_row(self.replay.header_len() + index, scope, closed, cx);
        }
    }

    fn render_timeline_history_control(&self, cx: &mut Context<Self>) -> Div {
        let style = ConversationStyle::resolve(&self.skin);
        let mut column = message_column(&style)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.));
        if self.replay.pending.is_some() {
            column =
                column.child(conversation_text(READING_HISTORY).text_color(rgba(style.tertiary)));
        } else {
            let position = self
                .replay
                .retry
                .clone()
                .or_else(|| self.replay.earlier.clone().map(ReplayPosition::Before));
            if self.replay.gap || self.replay.retry.is_some() {
                column =
                    column.child(conversation_text(HISTORY_GAP).text_color(rgba(style.tertiary)));
            }
            if let Some(position) = position {
                column = column.child(
                    Button::new(("conversation-load-earlier", cx.entity_id()))
                        .small()
                        .ghost()
                        .text_color(rgba(style.secondary))
                        .child(conversation_skin::label(
                            if self.replay.retry.is_some() {
                                "重试"
                            } else {
                                "加载更早消息"
                            },
                            style.secondary,
                        ))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.request_timeline_history(position.clone(), cx)
                        })),
                );
            }
        }
        message_row(&style).child(column)
    }

    pub(super) fn request_panel(&mut self, position: ReplayPosition, from: Option<HistoryOffset>) {
        if !matches!(position, ReplayPosition::Before(_)) {
            self.history_detail = None;
        }
        let read = request(ReplayScope::Panel, position);
        self.history_pending = self.send_action.as_ref().is_some_and(|send| {
            send(ConversationAction::ReadHistory {
                from,
                through: self.history_panel.tail(),
                request: Some(read.clone()),
            })
        });
        self.panel_request = Some(read);
        self.history_failed = !self.history_pending;
    }

    pub(super) fn receive_history(
        &mut self,
        read: ReplayRequest,
        result: HistoryResult,
        cx: &mut Context<Self>,
    ) {
        if matches!(read.scope, ReplayScope::Timeline { .. }) {
            self.receive_timeline_history(read, result, cx);
            return;
        }
        if !self.history_open || !self.history_pending || self.panel_request.as_ref() != Some(&read)
        {
            return;
        }
        self.history_pending = false;
        match result {
            HistoryResult::Page(page) => {
                let provider = self
                    .provider
                    .map_or(ProviderId::Dsh, |profile| profile.id());
                self.history_failed =
                    !self
                        .history_panel
                        .receive_replay(page, provider, read.position, cx);
            }
            HistoryResult::Legacy { page, tail } => self.receive_legacy_history(page, tail, cx),
            HistoryResult::Failed(_) => self.history_failed = true,
        }
    }

    pub(super) fn retry_panel(&mut self) {
        let position = self
            .panel_request
            .as_ref()
            .map(|read| read.position.clone())
            .unwrap_or(ReplayPosition::Latest);
        self.request_panel(position, self.history_starts.last().copied().flatten());
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum HistorySurface {
    Timeline,
    Panel,
}

fn history_tool_status(kind: HistoryItemKind, payload: &serde_json::Value) -> Option<ToolStatus> {
    match payload["status"].as_str() {
        Some("Succeeded") => Some(ToolStatus::Succeeded),
        Some("Failed") => Some(ToolStatus::Failed),
        Some("Cancelled") => Some(ToolStatus::Cancelled),
        _ if kind == HistoryItemKind::ToolResult => {
            let flags = [payload["is_error"].as_bool(), payload["isError"].as_bool()];
            if flags.contains(&Some(true)) {
                Some(ToolStatus::Failed)
            } else if flags.contains(&Some(false)) {
                Some(ToolStatus::Succeeded)
            } else {
                None
            }
        }
        _ => None,
    }
}

impl ConversationView {
    fn history_detail_expanded(&self, surface: HistorySurface, id: &str) -> bool {
        match surface {
            HistorySurface::Timeline => self.replay.expanded.contains(id),
            HistorySurface::Panel => self.history_detail.as_deref() == Some(id),
        }
    }

    pub(super) fn render_history_row(
        &self,
        surface: HistorySurface,
        kind: HistoryItemKind,
        id: &str,
        payload: &serde_json::Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.render_history_content(surface, kind, id, payload, None, window, cx)
    }

    fn render_history_content(
        &self,
        surface: HistorySurface,
        kind: HistoryItemKind,
        id: &str,
        payload: &serde_json::Value,
        details_scroll: Option<ScrollHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let grouped = details_scroll.is_some();
        let colors = self.colors();
        let style = ConversationStyle::resolve(&self.skin);
        let inline = matches!(surface, HistorySurface::Timeline);
        let legacy_panel = !inline && !self.history_panel.is_replay();
        let key = SharedString::from(format!(
            "{}:{:?}:{id}",
            if inline {
                "timeline-history"
            } else {
                "conversation-history"
            },
            cx.entity_id()
        ));
        let label = match kind {
            HistoryItemKind::User => "用户",
            HistoryItemKind::Assistant => "助手",
            HistoryItemKind::ToolUse => "工具调用",
            HistoryItemKind::ToolResult => "工具结果",
            HistoryItemKind::Approval => "审批",
            HistoryItemKind::Compaction => "对话已压缩",
            HistoryItemKind::CompactionSummary => "压缩摘要",
        };
        let framed =
            || framed_panel(colors).child(conversation_text(label).text_color(rgba(colors.muted)));
        if matches!(kind, HistoryItemKind::ToolUse | HistoryItemKind::ToolResult)
            && payload.get("taskId").is_none()
        {
            let expanded = self.history_detail_expanded(surface, id);
            let id = id.to_owned();
            let details_key = SharedString::from(format!("{key}:details"));
            let selector = format!("conversation-history-details-{id}");
            let name = payload["name"]
                .as_str()
                .filter(|name| !name.is_empty())
                .unwrap_or(label);
            let status = history_tool_status(kind, payload);
            // An unmarked historical result uses the shared dash glyph at
            // display time. Its recorded status is still unknown.
            let display_status =
                status.or((kind == HistoryItemKind::ToolResult).then_some(ToolStatus::Cancelled));
            let content = payload
                .as_str()
                .or_else(|| payload["content"].as_str())
                .unwrap_or("");
            let summary = if kind == HistoryItemKind::ToolUse || payload.get("input").is_some() {
                payload
                    .get("input")
                    .map(conversation_cards::describe_arguments)
                    .unwrap_or_default()
            } else {
                content
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or_default()
                    .to_owned()
            };
            let summary = if summary.trim().is_empty() {
                name.to_owned()
            } else {
                summary
            };
            let body = if kind == HistoryItemKind::ToolUse {
                let empty = serde_json::Value::Null;
                conversation_cards::format_tool_details(
                    payload.get("input").unwrap_or(&empty),
                    payload["stream"].as_str().unwrap_or_default(),
                    payload.get("output"),
                )
            } else if content.is_empty() {
                serde_json::to_string_pretty(payload).unwrap_or_default()
            } else {
                content.to_owned()
            };
            let row_id = id.clone();
            let row = self.tool_disclosure(
                &style,
                name,
                display_status,
                &summary,
                &body,
                expanded,
                details_key,
                Some(selector),
                details_scroll,
                window,
                cx,
                move |view, _, cx| {
                    if inline {
                        if !view.replay.expanded.remove(&id) {
                            view.replay.expanded.insert(id.clone());
                        }
                    } else {
                        view.history_detail = (!expanded).then(|| id.clone());
                    }
                    cx.notify();
                },
            );
            let row = row.debug_selector(move || format!("conversation-history-tool-{row_id}"));
            return if inline && !grouped {
                message_row(&style).child(message_column(&style).child(row))
            } else {
                row
            };
        }
        if let Some(text) = payload.as_str() {
            if kind == HistoryItemKind::Assistant {
                let markdown =
                    conversation_skin::assistant_markdown(key, text, &self.skin, window, cx);
                return if inline {
                    message_row(&style).child(assistant_row(
                        message_column(&style),
                        style,
                        markdown,
                    ))
                } else {
                    framed().child(assistant_row(div(), style, markdown))
                };
            }
            if inline && kind == HistoryItemKind::User {
                return message_row(&style).child(user_row(
                    message_column(&style),
                    style,
                    selectable_text(key, text, window, cx),
                ));
            }
            return if legacy_panel {
                framed().child(conversation_text(text))
            } else {
                framed().child(selectable_text(key, text, window, cx))
            };
        }

        let summary = payload["name"]
            .as_str()
            .or_else(|| payload["content"].as_str().filter(|_| legacy_panel))
            .or_else(|| {
                let decision = &payload["decision"];
                if decision == "allow" || decision.get("Allow").is_some() {
                    Some("已允许")
                } else if decision == "deny" || decision.get("Deny").is_some() {
                    Some("已拒绝")
                } else {
                    None
                }
            });
        let expanded = self.history_detail_expanded(surface, id);
        let id = id.to_owned();
        let details_key = SharedString::from(format!("{key}:details"));
        let row = framed()
            .children(summary.map(conversation_text))
            .child(
                div()
                    .debug_selector(|| format!("conversation-history-details-{id}"))
                    .child(
                        Button::new(key)
                            .small()
                            .ghost()
                            .child(if expanded {
                                "收起详情"
                            } else {
                                "查看详情"
                            })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if inline {
                                    if !view.replay.expanded.remove(&id) {
                                        view.replay.expanded.insert(id.clone());
                                    }
                                } else {
                                    view.history_detail = (!expanded).then(|| id.clone());
                                }
                                cx.notify();
                            })),
                    ),
            )
            .when(expanded, |row| {
                let text = if legacy_panel {
                    serde_json::to_string_pretty(payload).unwrap_or_default()
                } else {
                    payload["content"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            serde_json::to_string_pretty(payload).unwrap_or_default()
                        })
                };
                if legacy_panel {
                    row.child(conversation_text(&text))
                } else {
                    row.child(selectable_text(details_key, &text, window, cx))
                }
            });
        if inline {
            message_row(&style).child(message_column(&style).child(row))
        } else {
            row
        }
    }
}

pub(super) fn selectable_text(
    key: SharedString,
    text: &str,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\n', "<br>");
    TextView::html(key, format!("<p>{escaped}</p>"), window, cx)
        .selectable(true)
        .min_w_0()
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};
    use matou_native_runtime::conversation::{
        EventMeta, ProviderId,
        history::{HistoryGapKind, ReplayPage},
    };
    use serde_json::json;

    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};

    const READY: EngineState = EngineState::Ready {
        idle: true,
        root_running: false,
        waiting: false,
        background_tasks: 0,
    };

    fn view(cx: &mut Context<ConversationView>) -> ConversationView {
        let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
        view.send_action = Some(Arc::new(|_| true));
        view.engine = READY;
        view
    }

    fn binding(snapshot: &str, session: &str, generation: u64) -> ReplayBinding {
        ReplayBinding {
            snapshot: snapshot.into(),
            provider: ProviderId::Dsh,
            session_id: session.into(),
            generation,
            read_on_mount: true,
        }
    }

    fn cursor(snapshot: &str, position: usize) -> ReplayCursor {
        serde_json::from_value(json!({
            "provider": "Dsh", "source": "Transcript", "snapshot": snapshot, "position": position,
        }))
        .unwrap()
    }

    fn page(snapshot: &str, from: usize, to: usize, more: bool) -> ReplayPage {
        ReplayPage {
            snapshot: snapshot.into(),
            rows: (from..to)
                .map(|id| HistoryRow {
                    id: format!("saved:{id}"),
                    kind: HistoryItemKind::Assistant,
                    payload: json!(format!(
                        "消息 {id}，{}",
                        "用于验证真实列表中的折行与定位。".repeat(3)
                    )),
                })
                .collect(),
            earlier: more.then(|| cursor(snapshot, from)),
            later: None,
            oldest: None,
            gap: None,
        }
    }

    fn live(sequence: u64, item: &str, text: &str) -> EventEnvelope {
        EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Dsh,
                card_id: "card".into(),
                session_id: "session".into(),
                generation: 5,
                sequence,
            },
            event: ConversationEvent::MessageDelta {
                turn_id: "turn".into(),
                item_id: item.into(),
                text: text.into(),
            },
        }
    }

    fn deliver(view: &mut ConversationView, page: ReplayPage, cx: &mut Context<ConversationView>) {
        view.handle_runtime_update(
            ConversationUpdate::HistoryResult {
                request: view.replay.pending.clone().expect("timeline request"),
                result: HistoryResult::Page(page),
            },
            cx,
        );
    }

    #[::core::prelude::v1::test]
    fn historical_tool_status_requires_an_explicit_result_flag_or_status() {
        for (payload, expected) in [
            (json!({"content": "output"}), None),
            (json!({"status": "unknown", "is_error": "false"}), None),
            (json!({"status": "Succeeded"}), Some(ToolStatus::Succeeded)),
            (json!({"status": "Failed"}), Some(ToolStatus::Failed)),
            (
                json!({"status": "Cancelled", "is_error": false}),
                Some(ToolStatus::Cancelled),
            ),
            (json!({"is_error": false}), Some(ToolStatus::Succeeded)),
            (json!({"isError": false}), Some(ToolStatus::Succeeded)),
            (json!({"is_error": true}), Some(ToolStatus::Failed)),
            (json!({"isError": true}), Some(ToolStatus::Failed)),
            (
                json!({"is_error": false, "isError": true}),
                Some(ToolStatus::Failed),
            ),
        ] {
            assert_eq!(
                history_tool_status(HistoryItemKind::ToolResult, &payload),
                expected,
                "{payload}"
            );
        }
        assert_eq!(
            history_tool_status(HistoryItemKind::ToolUse, &json!({"is_error": false})),
            None
        );
    }

    #[::core::prelude::v1::test]
    fn expanded_history_result_rows_show_evidence_based_glyphs() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(480.), px(480.)));
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("statuses", "session", 5), cx);
            let mut history = page("statuses", 0, 3, false);
            for (row, payload) in history.rows.iter_mut().zip([
                json!({"name": "read", "input": {"path": "unknown.txt"}, "content": "output"}),
                json!({"name": "read", "input": {"path": "success.txt"}, "is_error": false}),
                json!({"name": "read", "input": {"path": "failure.txt"}, "isError": true}),
            ]) {
                row.kind = HistoryItemKind::ToolResult;
                row.payload = payload;
            }
            deliver(view, history, cx);
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let head = visual
            .debug_bounds("conversation-history-process-head-saved:0")
            .unwrap();
        visual.simulate_click(head.center(), Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());
        for (icon, row) in [
            (
                "conversation-tool-icon-–",
                "conversation-history-tool-saved:0",
            ),
            (
                "conversation-tool-icon-✓",
                "conversation-history-tool-saved:1",
            ),
            (
                "conversation-tool-icon-✕",
                "conversation-history-tool-saved:2",
            ),
        ] {
            let glyph = visual.debug_bounds(icon).unwrap();
            let member = visual.debug_bounds(row).unwrap();
            assert!(glyph.intersects(&member));
        }
        assert!(visual.debug_bounds("conversation-tool-icon-…").is_none());
    }

    #[::core::prelude::v1::test]
    fn history_prefix_projects_one_row_per_group_and_keeps_the_previous_page_anchor() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(480.), px(480.)));
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("groups", "session", 5), cx);
            let mut newer = page("groups", 2, 4, true);
            for row in &mut newer.rows {
                row.kind = HistoryItemKind::ToolResult;
                row.payload = json!({
                    "name": "read",
                    "input": {"file_path": "sample.txt"},
                    "content": "file contents",
                });
            }
            deliver(view, newer, cx);
            view.apply(live(1, "answer", "Live reply"), cx);
            assert_eq!(view.row_count(), 3);
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-history-process-head-saved:2")
                .is_some()
        );
        assert!(visual.debug_bounds("conversation-process-icon-–").is_some());
        assert!(
            visual
                .debug_bounds("conversation-history-tool-saved:3")
                .is_none()
        );
        host.update(&mut cx, |view, _, cx| {
            let anchor = RowAnchor::History("saved:2".into());
            view.follow_tail = false;
            view.scroll_anchor = Some(anchor.clone());
            view.list.scroll_to(ListOffset {
                item_ix: 1,
                offset_in_item: px(3.),
            });
            let earlier = view.replay.earlier.clone().unwrap();
            view.request_timeline_history(ReplayPosition::Before(earlier), cx);
            let mut older = page("groups", 1, 2, true);
            older.rows[0].kind = HistoryItemKind::ToolResult;
            older.rows[0].payload = json!({
                "name": "bash",
                "input": {"command": "exit 1"},
                "is_error": true,
            });
            deliver(view, older, cx);
            assert_eq!(view.row_count(), 4);
            assert_eq!(view.anchor_at(2), Some(anchor));
            assert_eq!(
                view.anchor_index(&RowAnchor::History("saved:3".into())),
                Some(2)
            );
            assert_eq!(view.list.logical_scroll_top().item_ix, 2);
            assert_eq!(view.list.logical_scroll_top().offset_in_item, px(3.));
            view.list.scroll_to(ListOffset {
                item_ix: 1,
                offset_in_item: px(0.),
            });
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(visual.debug_bounds("conversation-process-icon-✕").is_some());
        assert!(
            visual
                .debug_bounds("conversation-history-tool-saved:1")
                .is_none()
        );
    }

    #[::core::prelude::v1::test]
    fn an_unlocated_replay_gap_leaves_tools_visible_without_claiming_continuity() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("gap", "session", 5), cx);
            let mut history = page("gap", 0, 2, false);
            history.gap = Some(HistoryGapKind::OversizedRecord);
            for row in &mut history.rows {
                row.kind = HistoryItemKind::ToolUse;
                row.payload = json!({"name":"read"});
            }
            deliver(view, history, cx);
            assert_eq!(view.row_count(), 3);
            assert!(
                view.replay
                    .entries
                    .rows
                    .iter()
                    .all(|row| matches!(row, ReplayRow::Plain(_)))
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn wrapped_draft_keeps_history_visible_at_the_bottom_of_the_card() {
        // Mount inside the card's clipped body. A standalone ConversationView
        // receives a definite window width and cannot reproduce this regression.
        struct Card(Entity<ConversationView>);
        impl Render for Card {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(div().h(px(44.)).flex_none())
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.0.clone()),
                    )
            }
        }

        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| Card(cx.new(view)));
        let conversation = host.update(&mut cx, |card, _, _| card.0.clone()).unwrap();
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(620.), px(625.)));
        conversation.update(&mut cx, |view, cx| {
            view.bind_history(binding("before", "session", 5), cx);
            let mut history = page("before", 0, 60, false);
            for row in history.rows.iter_mut().step_by(2) {
                row.kind = HistoryItemKind::User;
            }
            deliver(view, history, cx);
        });
        visual.update(|window, cx| window.draw(cx).clear());
        conversation.read_with(&cx, |view, _| {
            let last = view.list.bounds_for_item(59).unwrap();
            assert!((last.bottom() - view.timeline_viewport().bottom()).abs() <= px(1.));
        });

        for draft in [
            "Call your question tool to ask me a multiple-choice question with two short options (A / B).",
            "first line\nsecond line\nthird line",
            "",
        ] {
            visual.update(|window, cx| {
                conversation.update(cx, |view, cx| {
                    window.focus(view.focus());
                    view.input.draft.update(cx, |editor, cx| {
                        editor.clear(cx);
                        editor.replace_text_in_range(None, draft, window, cx);
                    });
                });
            });
            visual.update(|window, cx| window.draw(cx).clear());
            let viewport = conversation.read_with(&cx, |view, _| {
                assert_eq!(view.row_count(), 60);
                view.timeline_viewport()
            });
            assert_eq!(
                viewport.size.width,
                px(620.),
                "history viewport after editing draft"
            );
            assert!(
                visual
                    .debug_bounds("conversation-user-bubble")
                    .is_some_and(|row| row.intersects(&viewport)),
                "no painted history bubble in viewport"
            );
        }
    }

    #[::core::prelude::v1::test]
    fn delayed_history_keeps_live_rows_and_panel_return_restores_composer_focus() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(340.)));
        host.update(&mut cx, |view, window, cx| {
            window.focus(view.focus());
            view.bind_history(binding("before", "session", 5), cx);
            let first = view.replay.pending.clone().unwrap();
            view.bind_history(binding("before", "session", 5), cx);
            assert_eq!(view.replay.pending.as_ref(), Some(&first));
            assert_eq!(view.displayed_state(), None);
            assert_eq!(view.engine, READY);
            view.apply(live(1, "first-live", "实时输出已经到了"), cx);
            deliver(view, page("before", 2, 4, false), cx);
            assert_eq!(
                view.anchor_at(0),
                Some(RowAnchor::History("saved:2".into()))
            );
            assert!(matches!(view.anchor_at(2), Some(RowAnchor::Live(_))));
            assert_eq!(view.row_count(), 3);
            assert!(view.follow_tail);
            assert!(view.focus().is_focused(window));

            view.history_open = true;
            view.history_starts.push(None);
            view.request_history(None);
            let old_panel = view.panel_request.clone().unwrap();
            view.close_history(window, cx);
            view.history_open = true;
            view.history_starts.push(None);
            view.request_history(None);
            let open_panel = view.panel_request.clone().unwrap();
            view.handle_runtime_update(
                ConversationUpdate::HistoryResult {
                    request: old_panel,
                    result: HistoryResult::Page(page("previous-panel", 0, 1, false)),
                },
                cx,
            );
            assert!(!view.history_panel.is_replay());
            assert!(view.history_pending);
            view.handle_runtime_update(
                ConversationUpdate::HistoryResult {
                    request: open_panel,
                    result: HistoryResult::Page(page("current-panel", 3, 5, false)),
                },
                cx,
            );
            assert_eq!(view.history_panel.snapshot(), Some("current-panel"));
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-history-content")
                .is_some()
        );

        host.update(&mut cx, |view, window, cx| {
            view.close_history(window, cx);
            assert!(view.focus().is_focused(window));
            assert_eq!(view.row_count(), 3);
            assert!(view.follow_tail);
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(visual.debug_bounds("conversation-input").is_some());
    }

    #[::core::prelude::v1::test]
    fn prepending_and_failed_pages_hold_the_real_scroll_anchor_during_live_output() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(340.), px(300.)));

        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("before", "session", 5), cx);
            deliver(view, page("before", 10, 28, true), cx);
            assert_eq!(
                view.displayed_state(),
                None,
                "a history-only session is readable"
            );
            view.apply(live(1, "live", "下面的实时回复"), cx);
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let scroll = |y| ScrollWheelEvent {
            position: point(px(150.), px(135.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            ..Default::default()
        };
        visual.simulate_event(scroll(530.0));
        host.update(&mut cx, |view, _, cx| {
            assert!(!view.follow_tail);
            let anchor = view.scroll_anchor.clone().unwrap();
            let RowAnchor::History(_) = anchor else {
                panic!("expected history anchor")
            };
            let previous_top = view.list.logical_scroll_top();
            let position = ReplayPosition::Before(view.replay.earlier.clone().unwrap());
            view.request_timeline_history(position.clone(), cx);
            view.handle_runtime_update(
                ConversationUpdate::HistoryResult {
                    request: view.replay.pending.clone().unwrap(),
                    result: HistoryResult::Failed(HistoryGapKind::UnreadableTranscript),
                },
                cx,
            );
            assert_eq!(view.replay.entries.rows.len(), 18);
            assert_eq!(view.replay.retry.as_ref(), Some(&position));
            let after_failure = view.list.logical_scroll_top();
            assert_eq!(after_failure.item_ix, previous_top.item_ix);
            assert_eq!(after_failure.offset_in_item, previous_top.offset_in_item);

            view.request_timeline_history(position, cx);
            view.apply(live(2, "live", &"下一段正在输出。".repeat(30)), cx);
            deliver(view, page("before", 0, 11, false), cx);
            assert_eq!(
                view.replay.entries.rows.len(),
                28,
                "overlapping rows stay unique"
            );
            assert_eq!(view.row_count(), 29);
            assert_eq!(view.scroll_anchor.as_ref(), Some(&anchor));
            let after_prepend = view.list.logical_scroll_top();
            assert_eq!(after_prepend.item_ix, view.anchor_index(&anchor).unwrap());
            assert_eq!(after_prepend.offset_in_item, previous_top.offset_in_item);
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_event(scroll(-8000.0));
        host.update(&mut cx, |view, _, cx| {
            assert!(view.follow_tail);
            view.apply(live(3, "next", "继续追尾"), cx);
            assert_eq!(view.list.logical_scroll_top().item_ix, view.row_count());
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn read_only_tool_details_expand_inside_the_same_list_without_moving_the_anchor() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(350.), px(350.)));
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("before", "session", 5), cx);
            let mut history = page("before", 0, 16, false);
            let tool = &mut history.rows[14];
            tool.kind = HistoryItemKind::ToolResult;
            tool.payload =
                json!({"name":"Read","content":"一段可以展开查看的旧工具输出。".repeat(60)});
            deliver(view, history, cx);
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.update(|window, cx| window.draw(cx).clear());
        let folded = visual
            .debug_bounds("conversation-history-tool-saved:14")
            .expect("collapsed history tool row");
        assert_eq!(folded.size.height, px(24.));
        visual.simulate_event(ScrollWheelEvent {
            position: point(px(150.), px(90.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(80.))),
            ..Default::default()
        });
        visual.update(|window, cx| window.draw(cx).clear());
        let (anchor, height) = host
            .update(&mut cx, |view, _, _| {
                assert!(!view.follow_tail);
                (
                    view.scroll_anchor.clone().unwrap(),
                    view.list.bounds_for_item(14).unwrap().size.height,
                )
            })
            .unwrap();
        let bounds = visual
            .debug_bounds("conversation-history-details-saved:14")
            .unwrap();
        visual.simulate_click(
            point(bounds.left() + px(12.), bounds.center().y),
            Modifiers::none(),
        );
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, _, _| {
            assert!(view.replay.expanded.contains("saved:14"));
            assert_eq!(view.scroll_anchor.as_ref(), Some(&anchor));
            assert!(view.list.bounds_for_item(14).unwrap().size.height > height);
            assert!(view.request_controls.is_empty());
        })
        .unwrap();
        let row = visual
            .debug_bounds("conversation-history-tool-saved:14")
            .unwrap();
        visual.simulate_click(
            point(row.left() + px(6.), row.top() + px(12.)),
            Modifiers::none(),
        );
        host.update(&mut cx, |view, _, _| {
            assert!(!view.replay.expanded.contains("saved:14"))
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn empty_and_unreadable_replay_differ_and_other_bindings_cannot_fill_the_view() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("old", "old-session", 4), cx);
            let old = view.replay.pending.clone().unwrap();
            view.bind_history(binding("current", "session", 5), cx);
            view.handle_runtime_update(
                ConversationUpdate::HistoryResult {
                    request: old,
                    result: HistoryResult::Page(page("old", 0, 5, false)),
                },
                cx,
            );
            assert!(view.replay.entries.rows.is_empty());
            assert!(view.replay.pending.is_some());
            deliver(view, page("current", 0, 0, false), cx);
            assert_eq!(view.displayed_state(), None);
            assert_eq!(view.row_count(), 0);

            view.bind_history(binding("unreadable", "other-session", 6), cx);
            let mut unreadable = page("unreadable", 0, 0, false);
            unreadable.gap = Some(HistoryGapKind::MissingTranscript);
            deliver(view, unreadable, cx);
            assert!(view.replay.gap);
            assert_eq!(view.displayed_state(), None);
            assert_eq!(view.row_count(), 1);
            assert_eq!(view.engine, READY);

            let mut fresh = binding("fresh", "fresh-session", 7);
            fresh.read_on_mount = false;
            view.bind_history(fresh, cx);
            assert!(view.replay.pending.is_none());
            assert_eq!(view.displayed_state(), None);
        })
        .unwrap();
    }
}
