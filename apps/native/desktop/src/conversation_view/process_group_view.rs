use std::{cell::Cell, rc::Rc};

use matou_native_core::sessions::InterfaceLocale;
use matou_native_runtime::conversation::{
    EventMeta, LiveTurnInfo, LiveTurnStatus, ProcessGroup, ProcessGroupId, ProcessGroupStatus,
    ProviderId,
};

use super::{
    process_group::{Category, GroupActivity, classify, group_activity},
    turn_fold::{ActionBarMeta, TurnFoldStats, bounded_turn_duration, is_foldable_interim_reply},
    *,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum LiveRow {
    Item(TimelineItemId),
    Group(ProcessGroupId, TimelineItemId),
    TurnFold(ProcessGroupId, TimelineItemId),
    TurnTail {
        closing_id: TimelineItemId,
        meta: ActionBarMeta,
    },
}

#[derive(Clone)]
pub(super) struct LiveTurnFold {
    pub(super) id: ProcessGroupId,
    pub(super) members: Vec<TimelineItemId>,
    pub(super) status: ProcessGroupStatus,
    pub(super) stats: TurnFoldStats,
    pub(super) reason: Option<String>,
    pub(super) full_reason: Option<String>,
}

pub(super) struct GroupDisclosure {
    head: FocusHandle,
    scope: FocusHandle,
    open: bool,
    scroll: ScrollHandle,
    initial_follow: Option<bool>,
}

impl GroupDisclosure {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            head: cx.focus_handle().tab_stop(true),
            scope: cx.focus_handle().tab_stop(false),
            open: false,
            scroll: ScrollHandle::new(),
            initial_follow: None,
        }
    }

    pub(super) fn scope(&self) -> FocusHandle {
        self.scope.clone()
    }

    #[cfg(test)]
    pub(super) fn head(&self) -> &FocusHandle {
        &self.head
    }

    #[cfg(test)]
    pub(super) fn is_open(&self) -> bool {
        self.open
    }

    /// Returns whether this click closed the group.
    pub(super) fn toggle(&mut self, running: bool, window: &mut Window, cx: &App) -> bool {
        let closed = self.open;
        if closed {
            if self.scope.contains_focused(window, cx) {
                window.focus(&self.head);
            }
        } else if self.initial_follow.is_none() && self.scroll.bounds().size.height == px(0.) {
            self.initial_follow = Some(running);
        }
        self.open = !self.open;
        closed
    }
}

pub(super) struct GroupHeader<'a> {
    pub(super) key: SharedString,
    pub(super) selector: String,
    pub(super) status: ProcessGroupStatus,
    pub(super) activity: &'a GroupActivity,
    pub(super) hybrid_stats: Option<TurnFoldStats>,
    pub(super) reason: Option<&'a str>,
    pub(super) full_reason: Option<&'a str>,
}

#[derive(Default)]
pub(super) struct LiveRows {
    revision: (u64, u64),
    identity: Option<(ProviderId, String, String)>,
    pub(super) rows: Vec<LiveRow>,
    pub(super) positions: HashMap<TimelineItemId, usize>,
    pub(super) group_positions: HashMap<ProcessGroupId, usize>,
    groups: HashMap<ProcessGroupId, GroupDisclosure>,
    turn_folds: HashMap<ProcessGroupId, LiveTurnFold>,
    action_bars: HashMap<TimelineItemId, ActionBarMeta>,
    pub(super) latest_action_index: Option<usize>,
    pub(super) viewport: Rc<Cell<Size<Pixels>>>,
}

impl LiveRows {
    pub(super) fn observe_identity(&mut self, meta: &EventMeta) {
        if self
            .identity
            .as_ref()
            .is_some_and(|(provider, card, session)| {
                *provider == meta.provider && card == &meta.card_id && session == &meta.session_id
            })
        {
            return;
        }
        self.identity = Some((meta.provider, meta.card_id.clone(), meta.session_id.clone()));
        // The same view can be rebound by an inspect or a history binding.
        // Keep existing focus handles until the projection has been cleared.
        for group in self.groups.values_mut() {
            group.open = false;
            group.scroll = ScrollHandle::new();
            group.initial_follow = None;
        }
    }

    fn update(
        &mut self,
        timeline: &Timeline,
        provider: Option<ProviderId>,
    ) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
        let revision = timeline.live_layout_revision();
        if revision == self.revision {
            return None;
        }
        self.revision = revision;
        let mut rows = Vec::new();
        let prev_action_bars = std::mem::take(&mut self.action_bars);
        self.positions.clear();
        self.group_positions.clear();
        self.turn_folds.clear();

        let visible_items: Vec<&TimelineItem> = timeline
            .items()
            .iter()
            .filter(|item| {
                !timeline.tool_is_represented_by_request(&item.id)
                    && !matches!(&item.kind, TimelineKind::AssistantText { text, .. } if text.trim().is_empty())
            })
            .collect();

        let has_running_tail = timeline
            .turns()
            .last()
            .is_some_and(|t| t.status == LiveTurnStatus::Running);
        let mut cursor = 0usize;
        let mut has_opening_user = false;
        while cursor < visible_items.len() {
            let item = visible_items[cursor];
            if matches!(item.kind, TimelineKind::UserText { .. }) {
                has_opening_user = true;
                let index = rows.len();
                rows.push(LiveRow::Item(item.id.clone()));
                self.positions.insert(item.id.clone(), index);
                cursor += 1;
                continue;
            }
            if matches!(item.kind, TimelineKind::CompactionBoundary) {
                let post_compaction_continues = has_opening_user
                    && (visible_items[cursor + 1..]
                        .iter()
                        .take_while(|it| !matches!(it.kind, TimelineKind::UserText { .. }))
                        .any(|it| {
                            matches!(
                                it.kind,
                                TimelineKind::AssistantText { .. } | TimelineKind::Tool { .. }
                            )
                        })
                        || (cursor + 1 == visible_items.len() && has_running_tail));
                if !post_compaction_continues {
                    has_opening_user = false;
                }
                let index = rows.len();
                rows.push(LiveRow::Item(item.id.clone()));
                self.positions.insert(item.id.clone(), index);
                cursor += 1;
                continue;
            }
            if matches!(
                item.kind,
                TimelineKind::Approval { .. } | TimelineKind::Question { .. }
            ) {
                let index = rows.len();
                rows.push(LiveRow::Item(item.id.clone()));
                self.positions.insert(item.id.clone(), index);
                cursor += 1;
                continue;
            }

            let turn = timeline.turn_for_item(item);
            let Some(settled_turn) = turn.filter(|t| t.status != LiveTurnStatus::Running) else {
                // Active/running turn or untracked standalone item: keep open
                // for real-time observation and suppress premature action bars.
                if let Some(group) = timeline.process_group_for(&item.id) {
                    if !self.group_positions.contains_key(&group.id) {
                        let index = rows.len();
                        rows.push(LiveRow::Group(group.id, item.id.clone()));
                        self.group_positions.insert(group.id, index);
                        self.positions.extend(
                            group
                                .members
                                .iter()
                                .map(|member| (member.item_id.clone(), index)),
                        );
                    }
                } else if !self.positions.contains_key(&item.id) {
                    if turn.is_none()
                        && matches!(&item.kind, TimelineKind::AssistantText { text, streaming: false } if is_live_error_text(text))
                    {
                        self.action_bars.insert(
                            item.id.clone(),
                            ActionBarMeta {
                                branch_unavailable: true,
                            },
                        );
                    }
                    let index = rows.len();
                    rows.push(LiveRow::Item(item.id.clone()));
                    self.positions.insert(item.id.clone(), index);
                }
                cursor += 1;
                continue;
            };

            // Collect contiguous settled items belonging to this user turn (or
            // standalone native turn when no opening UserText precedes it).
            let start = cursor;
            cursor += 1;
            while cursor < visible_items.len() {
                let candidate = visible_items[cursor];
                if matches!(
                    candidate.kind,
                    TimelineKind::UserText { .. }
                        | TimelineKind::CompactionBoundary
                        | TimelineKind::Approval { .. }
                        | TimelineKind::Question { .. }
                ) {
                    break;
                }
                let joinable = timeline
                    .turn_for_item(candidate)
                    .is_some_and(|t| {
                        t.generation == settled_turn.generation
                            && t.status != LiveTurnStatus::Running
                            && (has_opening_user || t.turn_id == settled_turn.turn_id)
                    });
                if !joinable {
                    break;
                }
                cursor += 1;
            }
            let remaining_in_user_turn = visible_items[cursor..]
                .iter()
                .take_while(|it| !matches!(it.kind, TimelineKind::UserText { .. }));
            let has_later_turn_activity = has_opening_user
                && (remaining_in_user_turn.clone().any(|it| {
                    matches!(
                        it.kind,
                        TimelineKind::AssistantText { .. }
                            | TimelineKind::Tool { .. }
                            | TimelineKind::Approval {
                                state: matou_native_runtime::conversation::RequestState::Pending
                                    | matou_native_runtime::conversation::RequestState::Responding
                                    | matou_native_runtime::conversation::RequestState::DeliveryUnknown,
                                ..
                            }
                            | TimelineKind::Question {
                                state: matou_native_runtime::conversation::RequestState::Pending
                                    | matou_native_runtime::conversation::RequestState::Responding
                                    | matou_native_runtime::conversation::RequestState::DeliveryUnknown,
                                ..
                            }
                    )
                }) || (cursor == visible_items.len() && has_running_tail));
            self.project_settled_live_segment(
                timeline,
                provider,
                settled_turn,
                &visible_items[start..cursor],
                has_later_turn_activity,
                &mut rows,
            );
        }

        self.latest_action_index = if has_running_tail {
            None
        } else {
            rows.iter().rposition(|row| match row {
                LiveRow::Item(id) => self.action_bars.contains_key(id),
                LiveRow::TurnTail { .. } => true,
                _ => false,
            })
        };

        let same_row = |old: &LiveRow, new: &LiveRow| -> bool {
            old == new
                && match (old, new) {
                    (LiveRow::Item(old_id), LiveRow::Item(new_id)) => {
                        prev_action_bars.get(old_id) == self.action_bars.get(new_id)
                    }
                    _ => true,
                }
        };

        let prefix = self
            .rows
            .iter()
            .zip(&rows)
            .take_while(|(old, new)| same_row(old, new))
            .count();
        let suffix = self.rows[prefix..]
            .iter()
            .rev()
            .zip(rows[prefix..].iter().rev())
            .take_while(|(old, new)| same_row(old, new))
            .count();
        let old_changed = prefix..self.rows.len() - suffix;
        let new_changed = prefix..rows.len() - suffix;
        self.rows = rows;
        (!old_changed.is_empty() || !new_changed.is_empty()).then_some((old_changed, new_changed))
    }

    fn project_settled_live_segment(
        &mut self,
        timeline: &Timeline,
        provider: Option<ProviderId>,
        turn: &LiveTurnInfo,
        segment: &[&TimelineItem],
        suppress_action_bar: bool,
        rows: &mut Vec<LiveRow>,
    ) {
        let is_tool = |item: &&TimelineItem| matches!(item.kind, TimelineKind::Tool { .. });
        let is_assistant =
            |item: &&TimelineItem| matches!(item.kind, TimelineKind::AssistantText { .. });

        let Some(closing_idx) = segment.iter().rposition(is_assistant) else {
            // Tool-only settled turn: keep existing ProcessGroup projection so
            // failure tooltips, manually opened groups, and category summaries hold.
            self.emit_settled_live_items(timeline, segment, false, rows);
            return;
        };

        let has_tools = segment.iter().any(is_tool);
        if !has_tools {
            for (idx, item) in segment.iter().enumerate() {
                if idx == closing_idx && !suppress_action_bar {
                    let closing_turn = timeline.turn_for_item(item).unwrap_or(turn);
                    let branch_unavailable =
                        live_branch_unavailable(timeline, provider, closing_turn, item, false);
                    self.action_bars
                        .insert(item.id.clone(), ActionBarMeta { branch_unavailable });
                }
                let index = rows.len();
                rows.push(LiveRow::Item(item.id.clone()));
                self.positions.insert(item.id.clone(), index);
            }
            return;
        }

        // Partition `0..=closing_idx` right-to-left at visible milestones so
        // multi-wakeup user turns fold each pre-reply work phase while keeping
        // substantive intermediate deliverables clean (no mid-turn action bar).
        let mut milestones = vec![closing_idx];
        let mut next_milestone = closing_idx;
        for idx in (0..closing_idx).rev() {
            let TimelineKind::AssistantText { text, .. } = &segment[idx].kind else {
                continue;
            };
            let followed_by_tool = segment[idx + 1..next_milestone].iter().any(is_tool);
            if !(followed_by_tool && is_foldable_interim_reply(text)) {
                milestones.push(idx);
                next_milestone = idx;
            }
        }
        milestones.reverse();

        let milestone_count = milestones.len();
        let mut phase_start = 0usize;
        for (phase_idx, milestone_idx) in milestones.into_iter().enumerate() {
            let is_closing = phase_idx + 1 == milestone_count;
            let fold_slice = &segment[phase_start..milestone_idx];
            let milestone_item = segment[milestone_idx];
            let milestone_turn = timeline.turn_for_item(milestone_item).unwrap_or(turn);

            if fold_slice.iter().any(is_tool) {
                let first = fold_slice[0];
                let first_turn = timeline.turn_for_item(first).unwrap_or(milestone_turn);
                let fold_id = ProcessGroupId {
                    generation: milestone_turn.generation,
                    anchor_sequence: first.sequence,
                };
                // Preserve user-expanded state if any member tool group was opened while running.
                let was_open = fold_slice.iter().any(|item| {
                    timeline
                        .process_group_for(&item.id)
                        .and_then(|g| self.groups.get(&g.id))
                        .is_some_and(|d| d.open)
                });
                if was_open && let Some(existing) = self.groups.get_mut(&fold_id) {
                    existing.open = true;
                }

                let mut tool_calls = 0usize;
                let mut subagent_calls = 0usize;
                let mut failed_calls = 0usize;
                let mut all_settled = true;
                let mut interim_messages = 0usize;
                let mut reason: Option<String> = None;
                let mut full_reason: Option<String> = None;

                for item in fold_slice {
                    match &item.kind {
                        TimelineKind::Tool {
                            name,
                            status,
                            detail,
                            ..
                        } => {
                            let (category, _) = classify(name, detail);
                            if category == Category::Subagents {
                                subagent_calls += 1;
                            } else {
                                tool_calls += 1;
                            }
                            if *status == Some(ToolStatus::Failed) {
                                failed_calls += 1;
                            }
                            if !matches!(status, Some(ToolStatus::Succeeded | ToolStatus::Failed)) {
                                all_settled = false;
                            }
                            if reason.is_none()
                                && let Some(pg) = timeline.process_group_for(&item.id)
                            {
                                reason = pg.reason.map(str::to_owned);
                                full_reason = pg.full_reason.map(str::to_owned);
                            }
                        }
                        TimelineKind::AssistantText { .. } => {
                            interim_messages += 1;
                        }
                        _ => {}
                    }
                }

                let milestone_is_error = matches!(
                    &milestone_item.kind,
                    TimelineKind::AssistantText { text, .. } if is_live_error_text(text)
                );
                let status =
                    if milestone_turn.status == LiveTurnStatus::Failed || milestone_is_error {
                        ProcessGroupStatus::Failed
                    } else if milestone_turn.status == LiveTurnStatus::Interrupted {
                        ProcessGroupStatus::Interrupted
                    } else if all_settled {
                        ProcessGroupStatus::Completed
                    } else {
                        ProcessGroupStatus::Unknown
                    };
                let stats = TurnFoldStats {
                    duration_ms: bounded_turn_duration(
                        first_turn.started_at_ms,
                        milestone_turn.ended_at_ms,
                    ),
                    tool_calls,
                    subagent_calls,
                    interim_messages,
                    failed_calls,
                    interrupted: milestone_turn.status == LiveTurnStatus::Interrupted,
                };
                let index = rows.len();
                rows.push(LiveRow::TurnFold(fold_id, first.id.clone()));
                self.group_positions.insert(fold_id, index);
                for item in fold_slice {
                    self.positions.insert(item.id.clone(), index);
                }
                self.turn_folds.insert(
                    fold_id,
                    LiveTurnFold {
                        id: fold_id,
                        members: fold_slice.iter().map(|item| item.id.clone()).collect(),
                        status,
                        stats,
                        reason,
                        full_reason,
                    },
                );
            } else {
                self.emit_settled_live_items(timeline, fold_slice, true, rows);
            }

            if is_closing {
                let trailing_slice = &segment[closing_idx + 1..];
                let has_trailing_tools = trailing_slice.iter().any(is_tool);
                let branch_unavailable = live_branch_unavailable(
                    timeline,
                    provider,
                    milestone_turn,
                    milestone_item,
                    has_trailing_tools,
                );

                if has_trailing_tools && !suppress_action_bar {
                    let closing_index = rows.len();
                    rows.push(LiveRow::Item(milestone_item.id.clone()));
                    self.positions.insert(milestone_item.id.clone(), closing_index);
                    self.emit_settled_live_items(timeline, trailing_slice, true, rows);
                    rows.push(LiveRow::TurnTail {
                        closing_id: milestone_item.id.clone(),
                        meta: ActionBarMeta { branch_unavailable },
                    });
                } else {
                    if !suppress_action_bar {
                        self.action_bars.insert(
                            milestone_item.id.clone(),
                            ActionBarMeta { branch_unavailable },
                        );
                    }
                    let closing_index = rows.len();
                    rows.push(LiveRow::Item(milestone_item.id.clone()));
                    self.positions.insert(milestone_item.id.clone(), closing_index);
                    self.emit_settled_live_items(timeline, trailing_slice, true, rows);
                }
            } else {
                let mid_index = rows.len();
                rows.push(LiveRow::Item(milestone_item.id.clone()));
                self.positions.insert(milestone_item.id.clone(), mid_index);
            }

            phase_start = milestone_idx + 1;
        }
    }

    fn emit_settled_live_items(
        &mut self,
        timeline: &Timeline,
        slice: &[&TimelineItem],
        unwrap_single_completed_tool: bool,
        rows: &mut Vec<LiveRow>,
    ) {
        for item in slice {
            if self.positions.contains_key(&item.id) {
                continue;
            }
            if let Some(group) = timeline.process_group_for(&item.id) {
                let already_open = self.groups.get(&group.id).is_some_and(|d| d.open);
                if unwrap_single_completed_tool
                    && group.members.len() == 1
                    && group.status == ProcessGroupStatus::Completed
                    && group.reason.is_none()
                    && !already_open
                {
                    let index = rows.len();
                    rows.push(LiveRow::Item(item.id.clone()));
                    self.positions.insert(item.id.clone(), index);
                } else {
                    let index = rows.len();
                    rows.push(LiveRow::Group(group.id, item.id.clone()));
                    self.group_positions.insert(group.id, index);
                    self.positions.extend(
                        group
                            .members
                            .iter()
                            .map(|member| (member.item_id.clone(), index)),
                    );
                }
            } else {
                let index = rows.len();
                rows.push(LiveRow::Item(item.id.clone()));
                self.positions.insert(item.id.clone(), index);
            }
        }
    }
}

fn is_live_error_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    trimmed.starts_with("错误：") || trimmed.starts_with("Error:")
}

fn live_branch_unavailable(
    timeline: &Timeline,
    provider: Option<ProviderId>,
    turn: &LiveTurnInfo,
    closing_item: &TimelineItem,
    has_trailing_tools: bool,
) -> bool {
    if has_trailing_tools || turn.status != LiveTurnStatus::Completed {
        return true;
    }
    if let TimelineKind::AssistantText { text, .. } = &closing_item.kind
        && is_live_error_text(text)
    {
        return true;
    }
    if matches!(provider, Some(ProviderId::Claude | ProviderId::Codex))
        && !timeline.has_checkpoint(&closing_item.id)
    {
        return true;
    }
    false
}

impl ConversationView {
    pub(super) fn sync_live_rows(&mut self, prefix: usize, cx: &mut Context<Self>) {
        let provider = self.provider.map(|p| p.id());
        let Some((old, new)) = self.live_rows.update(&self.timeline, provider) else {
            return;
        };
        let focusable = self.live_rows.rows[new].iter().map(|row| match row {
            LiveRow::Item(_) | LiveRow::TurnTail { .. } => None,
            LiveRow::Group(id, _) | LiveRow::TurnFold(id, _) => Some(
                self.live_rows
                    .groups
                    .entry(*id)
                    .or_insert_with(|| GroupDisclosure::new(cx))
                    .scope
                    .clone(),
            ),
        });
        self.list
            .splice_focusable(prefix + old.start..prefix + old.end, focusable);
    }

    pub(super) fn render_live_row(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let is_latest = self.live_rows.latest_action_index == Some(index);
        match self.live_rows.rows.get(index) {
            Some(LiveRow::Item(id)) => {
                let action_bar = self.live_rows.action_bars.get(id).copied();
                self.timeline
                    .item(id)
                    .map_or_else(div, |item| {
                        self.render_row(item, action_bar, is_latest, window, cx)
                    })
            }
            Some(LiveRow::Group(_, first)) => self
                .timeline
                .process_group_for(first)
                .map_or_else(div, |group| self.render_group(&group, window, cx)),
            Some(LiveRow::TurnFold(id, _)) => self
                .live_rows
                .turn_folds
                .get(id)
                .cloned()
                .map_or_else(div, |fold| self.render_live_turn_fold(&fold, window, cx)),
            Some(LiveRow::TurnTail { closing_id, meta }) => self
                .timeline
                .item(closing_id)
                .map_or_else(div, |item| {
                    self.render_live_turn_tail(item, *meta, is_latest, cx)
                }),
            None => div(),
        }
    }

    pub(super) fn live_flow_kind(&self, index: usize) -> FlowKind {
        match self.live_rows.rows.get(index) {
            Some(LiveRow::Group(..) | LiveRow::TurnFold(..)) => FlowKind::Tool,
            Some(LiveRow::TurnTail { .. }) => FlowKind::Other,
            Some(LiveRow::Item(id)) => match self.timeline.item(id).map(|item| &item.kind) {
                Some(TimelineKind::AssistantText { .. }) => FlowKind::Assistant,
                Some(TimelineKind::UserText { .. }) => FlowKind::User,
                Some(TimelineKind::Tool { .. }) => FlowKind::Tool,
                _ => FlowKind::Other,
            },
            None => FlowKind::Other,
        }
    }

    pub(super) fn reveal_activity(
        &mut self,
        item: &TimelineItemId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(&index) = self.live_rows.positions.get(item)
            && let Some(LiveRow::TurnFold(id, _)) = self.live_rows.rows.get(index)
        {
            let id = *id;
            if self.live_rows.groups.get(&id).is_some_and(|g| !g.open) {
                self.toggle_process_group(id, false, window, cx);
            }
            return;
        }
        let Some(group) = self.timeline.process_group_for(item) else {
            return;
        };
        let id = group.id;
        let running = group.status == ProcessGroupStatus::Running;
        if self.live_rows.groups.get(&id).is_some_and(|g| !g.open) {
            self.toggle_process_group(id, running, window, cx);
        }
    }

    fn toggle_process_group(
        &mut self,
        id: ProcessGroupId,
        running: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .live_rows
            .group_positions
            .get(&id)
            .map(|index| index + self.replay.prefix_len())
        else {
            return;
        };
        let group = self
            .live_rows
            .groups
            .get_mut(&id)
            .expect("projected process group");
        let closed = group.toggle(running, window, cx);
        let scope = group.scope();
        self.refresh_process_row(index, scope, closed, cx);
    }

    pub(super) fn refresh_process_row(
        &mut self,
        index: usize,
        scope: FocusHandle,
        closed: bool,
        cx: &mut Context<Self>,
    ) {
        let mut offset = self.list.logical_scroll_top();
        if closed && offset.item_ix == index && offset.offset_in_item > px(24.) {
            // The old viewport may start within the body that is disappearing.
            offset.offset_in_item = px(0.);
        }
        let anchor = self.anchor_at(offset.item_ix);
        self.list.splice_focusable(index..index + 1, [Some(scope)]);
        // Manual disclosure preserves the reading position even when the
        // closed list was at the tail. Only a subsequent user scroll follows it.
        self.follow_tail = false;
        self.anchor_offset = offset.offset_in_item;
        self.scroll_anchor = anchor.or_else(|| self.scroll_anchor.clone());
        self.list.scroll_to(offset);
        cx.notify();
    }

    fn render_group(
        &self,
        group: &ProcessGroup<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        use ProcessGroupStatus::*;
        let state = &self.live_rows.groups[&group.id];
        let activity = group_activity(&self.timeline, group);
        let locale = self.strip_locale;
        let fallback_reason = terminal_group_label(group.status, locale);
        let id = group.id;
        let running = group.status == Running;
        self.render_process_group(
            GroupHeader {
                key: format!("process:{}:{}", id.generation, id.anchor_sequence).into(),
                selector: format!("conversation-process-head-{}", id.anchor_sequence),
                status: group.status,
                activity: &activity,
                hybrid_stats: None,
                reason: group.reason.or(fallback_reason),
                full_reason: group.full_reason,
            },
            state,
            window,
            cx,
            move |view, window, cx| view.toggle_process_group(id, running, window, cx),
            |style, window, cx| self.render_group_body(group, state, style, window, cx),
        )
    }

    fn render_live_turn_fold(
        &self,
        fold: &LiveTurnFold,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let state = &self.live_rows.groups[&fold.id];
        let mut categories = Vec::new();
        for member_id in &fold.members {
            if let Some(TimelineKind::Tool { name, detail, .. }) =
                self.timeline.item(member_id).map(|item| &item.kind)
            {
                categories.push(classify(name, detail).0);
            }
        }
        let activity = GroupActivity::completed(categories);
        let fallback_reason = terminal_group_label(fold.status, self.strip_locale);
        let id = fold.id;
        let members = fold.members.clone();
        self.render_process_group(
            GroupHeader {
                key: format!("turn-fold:{}:{}", id.generation, id.anchor_sequence).into(),
                selector: format!("conversation-process-head-{}", id.anchor_sequence),
                status: fold.status,
                activity: &activity,
                hybrid_stats: Some(fold.stats),
                reason: fold.reason.as_deref().or(fallback_reason),
                full_reason: fold.full_reason.as_deref(),
            },
            state,
            window,
            cx,
            move |view, window, cx| view.toggle_process_group(id, false, window, cx),
            |style, window, cx| {
                let items = members.iter().filter_map(|member_id| {
                    let item = self.timeline.item(member_id)?;
                    let key = format!("turn-fold-member:{:?}", item.id).into();
                    Some((key, item))
                });
                self.render_process_members(state, items, window, cx, |item, scroll, window, cx| {
                    match &item.kind {
                        TimelineKind::Tool { .. } => (
                            self.render_live_tool(item, style, Some(scroll), window, cx),
                            self.expanded_tools.contains(&item.id),
                        ),
                        TimelineKind::AssistantText { text, .. } => {
                            let md_key = SharedString::from(format!(
                                "{:?}:fold-note:{:?}",
                                cx.entity_id(),
                                item.id
                            ));
                            let note = div()
                                .debug_selector(|| {
                                    format!("conversation-folded-note-{}", item.sequence)
                                })
                                .w_full()
                                .min_w_0()
                                .my(px(2.))
                                .pl(px(10.))
                                .border_l_2()
                                .border_color(rgba(style.border_l2))
                                .text_size(px(13.))
                                .line_height(px(20.))
                                .text_color(rgba(style.secondary))
                                .child(conversation_skin::assistant_markdown(
                                    md_key,
                                    text,
                                    &self.skin,
                                    window,
                                    cx,
                                ));
                            (note, false)
                        }
                        _ => (div(), false),
                    }
                })
            },
        )
    }

    fn render_live_turn_tail(
        &self,
        closing_item: &TimelineItem,
        meta: ActionBarMeta,
        is_latest: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let style = ConversationStyle::resolve(&self.skin);
        let TimelineKind::AssistantText { text, .. } = &closing_item.kind else {
            return div();
        };
        let key = SharedString::from(format!("{:?}:{:?}:tail", cx.entity_id(), closing_item.id));
        let position = format!("live:{}:{}", closing_item.id.generation, closing_item.sequence);
        let copied = self.copied_message.as_ref().is_some_and(|(id, _)| id == &key);
        let bar = self
            .turn_tail_actions(
                key,
                closing_item.observed_at_ms,
                position,
                meta.branch_unavailable,
                text.clone(),
                style,
                cx,
            )
            .debug_selector(|| format!("conversation-turn-tail-{}", closing_item.sequence))
            .opacity(if copied {
                1.
            } else if is_latest {
                0.78
            } else {
                0.6
            })
            .hover(|row| row.opacity(1.));
        message_row(&style).child(message_column(&style).child(bar))
    }

    fn process_viewport(&self) -> Size<Pixels> {
        if self.history_open {
            self.history_panel.viewport.get()
        } else {
            self.live_rows.viewport.get()
        }
    }

    pub(super) fn render_process_group(
        &self,
        header: GroupHeader<'_>,
        state: &GroupDisclosure,
        window: &mut Window,
        cx: &mut Context<Self>,
        toggle: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        body: impl FnOnce(&ConversationStyle, &mut Window, &mut Context<Self>) -> Div,
    ) -> Div {
        use ProcessGroupStatus::*;
        let GroupHeader {
            key,
            selector,
            status,
            activity,
            hybrid_stats,
            reason,
            full_reason,
        } = header;
        let style = ConversationStyle::resolve(&self.skin);
        let locale = self.strip_locale;
        let glyph_status = match status {
            Running => None,
            Completed => Some(ToolStatus::Succeeded),
            Failed => Some(ToolStatus::Failed),
            Interrupted | Unknown => Some(ToolStatus::Cancelled),
        };
        let (glyph, glyph_color) = self.tool_glyph(&style, glyph_status);
        let width = (self.process_viewport().width - px(style.scroll_gutter * 2.))
            .min(px(style.content_width))
            - px(44.);
        let font = window.text_style().font();
        let text_width = |text: &str| {
            let run = TextRun {
                len: text.len(),
                font: font.clone(),
                color: rgba(style.secondary).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            window
                .text_system()
                .shape_line(text.to_owned().into(), px(13.), &[run], None)
                .width
        };
        let terminal_label = reason.and(terminal_group_label(status, locale));
        let (summary, detail, summary_width) = if status == Running {
            let (label, detail) = activity.running_label(locale);
            let detail =
                detail.filter(|detail| text_width(&format!("{label} · {detail}")) <= width);
            (label.to_owned(), detail, width)
        } else if let Some(stats) = hybrid_stats {
            let candidates = stats.summary_candidates(locale);
            let activity_hint = (stats.duration_ms.is_none()
                && stats.interim_messages == 0
                && stats.failed_calls == 0
                && (stats.tool_calls + stats.subagent_calls) > 0)
                .then(|| activity.completed_label(locale, 2));
            let detail = reason.map(|reason| {
                let richest = &candidates[0];
                if text_width(&format!("{richest} · {reason}")) <= width {
                    reason
                } else {
                    terminal_label.unwrap_or(reason)
                }
            });
            let summary_width =
                width - detail.map_or(px(0.), |detail| text_width(&format!(" · {detail}")).ceil());
            let chosen = candidates
                .iter()
                .find(|label| text_width(label) <= summary_width)
                .cloned()
                .unwrap_or_else(|| candidates.last().cloned().unwrap_or_default());
            if detail.is_none()
                && let Some(ref hint) = activity_hint
                && text_width(&format!("{chosen} · {hint}")) <= width
            {
                let combined = format!("{chosen} · {hint}");
                (combined, None, width)
            } else {
                (chosen, detail, summary_width)
            }
        } else {
            let full_summary = activity.completed_label(locale, 3);
            let detail = reason.map(|reason| {
                if text_width(&format!("{full_summary} · {reason}")) <= width {
                    reason
                } else {
                    terminal_label.unwrap_or(reason)
                }
            });
            let summary_width =
                width - detail.map_or(px(0.), |detail| text_width(&format!(" · {detail}")).ceil());
            let summary = if text_width(&full_summary) <= summary_width {
                full_summary
            } else {
                (1..=2)
                    .rev()
                    .map(|count| activity.completed_label(locale, count))
                    .find(|label| text_width(label) <= summary_width)
                    .unwrap_or_else(|| activity.completed_label(locale, 1))
            };
            (summary, detail, summary_width)
        };
        // Never suppress a failure, an interrupted operation or a pending
        // request. The disclosure keeps its original children and focus.
        let reduced = self.preferences.compact_tools
            && status == Completed
            && !state.open
            && reason.is_none()
            && hybrid_stats.is_none();
        let summary=if reduced { locale.text("已完成 · 查看过程","Completed · Show steps").to_owned() } else {summary};
        let detail=if reduced {None}else{detail};
        let tip = detail.and_then(|display| {
            let full = full_reason.or(reason).unwrap_or(display);
            (full.trim() != display || text_width(&format!("{summary} · {display}")) > width)
                .then(|| full.to_owned())
        });
        let focused = state.head.is_focused(window);
        let head = div()
            .id("header")
            .group(key.clone())
            .track_focus(&state.head)
            .cursor_pointer()
            .hover(|row| row.bg(rgba(style.hover)))
            .focus(|row| row.bg(rgba(style.hover)))
            .rounded(px(4.))
            .h(px(style.tool_row_height))
            .flex()
            .items_center()
            .min_w_0()
            .font_weight(FontWeight::NORMAL)
            .text_size(px(13.))
            .line_height(px(style.tool_row_height))
            .text_color(rgba(style.secondary))
            .debug_selector(|| selector)
            .on_click(cx.listener(move |view, _, window, cx| toggle(view, window, cx)))
            .when_some(tip, |row, reason| {
                row.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::element({
                        let reason = reason.clone();
                        move |_, _| {
                            div()
                                .max_w(px(320.))
                                .whitespace_normal()
                                .child(reason.clone())
                        }
                    })
                    .build(window, cx)
                })
            })
            .child(
                div()
                    .size(px(16.))
                    .mr(px(6.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(16.))
                    .line_height(px(16.))
                    .text_color(rgba(glyph_color))
                    .debug_selector(|| format!("conversation-process-icon-{glyph}"))
                    .child(glyph),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .max_w(summary_width.max(px(0.)))
                            .flex_none()
                            .truncate()
                            .debug_selector(|| format!("conversation-process-summary:{summary}"))
                            .child(summary),
                    )
                    .when_some(detail, |content, detail| {
                        content.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .when(terminal_label.is_some(), |suffix| suffix.flex_none())
                                .when(terminal_label.is_none(), |detail| detail.flex_1())
                                .text_color(rgba(style.tertiary))
                                .debug_selector(|| {
                                    if terminal_label.is_some() {
                                        format!("conversation-process-terminal-status:{detail}")
                                    } else {
                                        "conversation-process-detail".into()
                                    }
                                })
                                .child(format!(" · {detail}")),
                        )
                    }),
            )
            .child(
                div()
                    .w(px(16.))
                    .ml(px(6.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .text_color(rgba(style.tertiary))
                    .opacity(if focused {
                        1.
                    } else if hybrid_stats.is_some() {
                        0.62
                    } else {
                        0.
                    })
                    .group_hover(key.clone(), |arrow| arrow.opacity(1.))
                    .debug_selector(|| "conversation-process-arrow".into())
                    .child(if state.open { "⌄" } else { "›" }),
            );
        message_row(&style).child(
            message_column(&style)
                .id(key)
                .track_focus(&state.scope)
                .flex()
                .flex_col()
                .child(head)
                .when(state.open, |column| column.child(body(&style, window, cx))),
        )
    }

    fn render_group_body(
        &self,
        group: &ProcessGroup<'_>,
        state: &GroupDisclosure,
        style: &ConversationStyle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let scroll = &state.scroll;
        let follow = state
            .initial_follow
            .unwrap_or_else(|| group_at_bottom(scroll));
        if follow {
            scroll.scroll_to_bottom();
        }
        if state.initial_follow.is_some() {
            let id = group.id;
            let view = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = view.update(cx, |view, _| {
                    if let Some(group) = view.live_rows.groups.get_mut(&id) {
                        group.initial_follow = None;
                    }
                });
            });
        }
        let items = group.members.iter().filter_map(|member| {
            let item = self.timeline.item(&member.item_id)?;
            let key = format!("process-member:{:?}", item.id).into();
            Some((key, item))
        });
        self.render_process_members(state, items, window, cx, |item, scroll, window, cx| {
            (
                self.render_live_tool(item, style, Some(scroll), window, cx),
                self.expanded_tools.contains(&item.id),
            )
        })
    }

    pub(super) fn render_process_members<T>(
        &self,
        state: &GroupDisclosure,
        items: impl Iterator<Item = (SharedString, T)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        mut render: impl FnMut(T, [ScrollHandle; 2], &mut Window, &mut Context<Self>) -> (Div, bool),
    ) -> Div {
        let scroll = &state.scroll;
        let mut details = Vec::new();
        let members = items
            .enumerate()
            .map(|(index, (key, item))| {
                let member = window.use_keyed_state(key.clone(), cx, |window, cx| {
                    GroupMember::new(index, scroll.clone(), window, cx)
                });
                let member = member.read(cx);
                member.index.set(index);
                let detail_scroll = member.details.clone();
                let scope = member.scope.clone();
                let (body, expanded) = render(item, detail_scroll.clone(), window, cx);
                if expanded {
                    details.extend(detail_scroll);
                }
                div().id(key).track_focus(&scope).flex_none().child(body)
            })
            .collect::<Vec<_>>();
        let height = group_body_height(self.process_viewport().height);
        div()
            .relative()
            .mt(px(4.))
            .ml(px(22.))
            .min_w_0()
            .debug_selector(|| "conversation-process-body".into())
            .child(
                div()
                    .id("members")
                    .debug_selector(|| "conversation-process-scroll".into())
                    .max_h(height)
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .overflow_y_scroll()
                    .track_scroll(scroll)
                    .children(members),
            )
            .child(nested_scroll_capture(scroll.clone(), details, false))
            .vertical_scrollbar(scroll)
    }
}

struct GroupMember {
    scope: FocusHandle,
    index: Rc<Cell<usize>>,
    details: [ScrollHandle; 2],
    _reveal: Subscription,
}

impl GroupMember {
    fn new(index: usize, group: ScrollHandle, window: &mut Window, cx: &mut App) -> Self {
        let scope = cx.focus_handle().tab_stop(false);
        let index = Rc::new(Cell::new(index));
        let reveal_index = index.clone();
        let reveal = window.on_focus_in(&scope, cx, move |window, _| {
            let Some(item) = group.bounds_for_item(reveal_index.get()) else {
                return;
            };
            let viewport = group.bounds();
            let offset = group.offset().y;
            let top = item.top() + offset;
            let bottom = top + px(24.);
            let shift = if top < viewport.top() {
                viewport.top() - top
            } else {
                (viewport.bottom() - bottom).min(px(0.))
            };
            if !shift.is_zero() {
                group.set_offset(point(
                    px(0.),
                    (offset + shift).clamp(-group.max_offset().height, px(0.)),
                ));
                window.refresh();
            }
        });
        Self {
            scope,
            index,
            details: [ScrollHandle::new(), ScrollHandle::new()],
            _reveal: reveal,
        }
    }
}

fn terminal_group_label(
    status: ProcessGroupStatus,
    locale: InterfaceLocale,
) -> Option<&'static str> {
    match status {
        ProcessGroupStatus::Failed => Some(locale.text("执行出错", "Execution failed")),
        ProcessGroupStatus::Interrupted => Some(locale.text("已停止", "Stopped")),
        _ => None,
    }
}

fn group_body_height(viewport: Pixels) -> Pixels {
    (viewport * 0.5).min(px(400.))
}

fn group_at_bottom(scroll: &ScrollHandle) -> bool {
    scroll.max_offset().height + scroll.offset().y <= px(0.5)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use matou_native_runtime::conversation::{MessageRole, TurnEndReason};
    use serde_json::json;

    fn emit(
        view: &mut ConversationView,
        cx: &mut Context<ConversationView>,
        sequence: u64,
        event: ConversationEvent,
    ) {
        view.apply(
            EventEnvelope {
                meta: EventMeta {
                    provider: ProviderId::Dsh,
                    card_id: "card".into(),
                    session_id: "session".into(),
                    generation: 1,
                    sequence,
                },
                event,
            },
            cx,
        );
    }

    fn tool(sequence: u64, name: &str, input: serde_json::Value) -> ConversationEvent {
        ConversationEvent::ToolStarted {
            tool_id: sequence.to_string(),
            item_id: sequence.to_string(),
            name: name.into(),
            input,
            activity: None,
        }
    }

    fn turn() -> ConversationEvent {
        ConversationEvent::TurnStarted {
            turn_id: "turn".into(),
        }
    }

    fn end(reason: TurnEndReason, detail: Option<String>) -> ConversationEvent {
        ConversationEvent::TurnEnded {
            turn_id: "turn".into(),
            reason,
            detail,
        }
    }

    fn message(sequence: u64) -> ConversationEvent {
        ConversationEvent::MessageDone {
            turn_id: "turn".into(),
            item_id: format!("message-{sequence}"),
            role: MessageRole::Assistant,
            text: format!("Visible reply {sequence}"),
        }
    }

    fn draw(window: &mut VisualTestContext) {
        window.update(|window, cx| window.draw(cx).clear());
    }

    fn press(window: &mut VisualTestContext, key: &str) {
        let keystroke = Keystroke::parse(key).unwrap();
        window.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
        });
        window.simulate_event(KeyUpEvent { keystroke });
        draw(window);
    }

    fn group(view: &ConversationView) -> (&GroupDisclosure, ProcessGroupId) {
        let (LiveRow::Group(id, _) | LiveRow::TurnFold(id, _)) = view
            .live_rows
            .rows
            .iter()
            .find(|row| matches!(row, LiveRow::Group(..) | LiveRow::TurnFold(..)))
            .unwrap()
        else {
            unreachable!()
        };
        (&view.live_rows.groups[id], *id)
    }

    #[::core::prelude::v1::test]
    fn tool_only_assistant_frames_leave_no_space_between_a_long_group_and_the_reply() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            emit(&mut view, cx, 1, turn());
            emit(
                &mut view,
                cx,
                2,
                tool(2, "read", json!({"file_path": "file-01.txt"})),
            );
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(480.), px(480.)));
        draw(&mut window);
        assert!(window.debug_bounds("conversation-process-detail").is_some());
        host.update(&mut cx, |view, _, cx| {
            for call in 0..35 {
                let started = 2 + call * 3;
                if call > 0 {
                    emit(
                        view,
                        cx,
                        started,
                        tool(started, "read", json!({"file_path": "sample.txt"})),
                    );
                }
                emit(
                    view,
                    cx,
                    started + 1,
                    ConversationEvent::MessageDone {
                        turn_id: "turn".into(),
                        item_id: format!("tool-only-{call}"),
                        role: MessageRole::Assistant,
                        text: "\n ".into(),
                    },
                );
                emit(
                    view,
                    cx,
                    started + 2,
                    ConversationEvent::ToolEnded {
                        tool_id: started.to_string(),
                        status: ToolStatus::Succeeded,
                        output: None,
                    },
                );
            }
            emit(
                view,
                cx,
                107,
                ConversationEvent::MessageDelta {
                    turn_id: "turn".into(),
                    item_id: "final-reply".into(),
                    text: " ".into(),
                },
            );
            assert_eq!(view.row_count(), 1);
            emit(
                view,
                cx,
                108,
                ConversationEvent::MessageDelta {
                    turn_id: "turn".into(),
                    item_id: "final-reply".into(),
                    text: "35".into(),
                },
            );
            emit(view, cx, 109, end(TurnEndReason::Completed, None));
            assert_eq!(view.row_count(), 2);
            assert_eq!(
                view.timeline
                    .process_group_for(&view.timeline.items()[0].id)
                    .unwrap()
                    .members
                    .len(),
                35
            );
        })
        .unwrap();
        draw(&mut window);
        let head = window.debug_bounds("conversation-process-head-2").unwrap();
        let reply = window.debug_bounds("conversation-assistant-107").unwrap();
        assert_eq!(reply.top() - head.bottom(), px(12.));
    }

    #[::core::prelude::v1::test]
    fn member_click_only_toggles_its_detail_and_group_reopening_retains_it() {
        struct Card(Entity<ConversationView>, Rc<Cell<usize>>);

        impl Render for Card {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let clicks = self.1.clone();
                div().id("card").size_full()
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1))
                    .child(self.0.clone())
            }
        }

        let mut cx = TestAppContext::single();
        let clicks = Rc::new(Cell::new(0));
        let host = cx.add_window(|_, cx| {
            let view = cx.new(|cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
                emit(&mut view, cx, 1, turn());
                emit(&mut view, cx, 2, tool(2, "查看目录", json!({"path": "项目资料/会议记录/本周"})));
                emit(&mut view, cx, 3, ConversationEvent::ToolEnded {
                    tool_id: "2".into(),
                    status: ToolStatus::Succeeded,
                    output: Some(json!("找到 3 条记录")),
                });
                emit(&mut view, cx, 4, ConversationEvent::ApprovalRequested {
                    tool_id: None,
                    request_id: "demo-approval".into(),
                    tool: "读取会议记录".into(),
                    input: json!({"路径": "项目资料/会议记录/本周/完整会议记录.md"}),
                    options: vec![],
                    supports_updated_input: false,
                });
                view
            });
            Card(view, clicks.clone())
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(442.), px(680.)));
        draw(&mut window);
        let head = "conversation-process-head-2";
        // GPUI retains old debug bounds after unmount. Check the live list height
        // and disclosure state for absence, and the painted sections for presence.
        let mut state = || host.update(&mut cx, |card, _, cx| {
            let view = card.0.read(cx);
            let (group, id) = group(view);
            let index = view.live_rows.group_positions[&id];
            let height = view.list.bounds_for_item(index).unwrap().size.height;
            (group.open, !view.expanded_tools.is_empty(), height)
        }).unwrap();
        let closed_height = state().2;
        let mut click = |selector: &'static str, open: bool, selected: bool| {
            let bounds = window.debug_bounds(selector).unwrap();
            let before = clicks.get();
            window.simulate_click(bounds.center(), Modifiers::none());
            draw(&mut window);
            draw(&mut window);
            let actual = state();
            eprintln!("click {selector} {bounds:?} parent clicks={} state={actual:?}", clicks.get() - before);
            assert_eq!((actual.0, actual.1), (open, selected));
            let member_height = closed_height + px(28.);
            if open && selected {
                let card = window.debug_bounds("conversation-tool-detail-card").unwrap();
                let input = window.debug_bounds("conversation-tool-IN").unwrap();
                let output = window.debug_bounds("conversation-tool-OUT").unwrap();
                assert!(card.intersects(&input) && card.intersects(&output));
                assert!(actual.2 >= member_height + card.size.height);
            } else {
                assert_eq!(actual.2, if open { member_height } else { closed_height });
            }
            if selector != head {
                assert_eq!(clicks.get(), before, "member click escaped into the outer card");
            }
        };
        click(head, true, false);
        click("conversation-tool-summary", true, true);
        click("conversation-tool-summary", true, false);
        click("conversation-tool-title", true, true);
        click(head, false, true);
        click(head, true, true);
        click("conversation-tool-arrow", true, false);
        click(head, false, false);
        click(head, true, false);
    }

    #[::core::prelude::v1::test]
    fn collapsed_group_is_one_tab_stop_and_click_enter_and_space_toggle_it() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            emit(&mut view, cx, 1, turn());
            emit(
                &mut view,
                cx,
                2,
                tool(2, "bash", json!({"command": "pnpm test"})),
            );
            emit(
                &mut view,
                cx,
                3,
                tool(3, "read", json!({"path": "README.md"})),
            );
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(500.), px(480.)));
        draw(&mut window);
        let head = window.debug_bounds("conversation-process-head-2").unwrap();
        assert_eq!(head.size.height, px(24.));
        assert!(
            window
                .debug_bounds("conversation-tool-summary-row")
                .is_none()
        );
        host.update(&mut cx, |view, _, _| assert_eq!(view.row_count(), 1))
            .unwrap();

        window.simulate_click(head.center(), Modifiers::none());
        draw(&mut window);
        assert!(window.debug_bounds("conversation-process-body").is_some());
        let member = window
            .debug_bounds("conversation-tool-summary-row")
            .unwrap();
        window.simulate_click(member.center(), Modifiers::none());
        draw(&mut window);
        assert!(
            window
                .debug_bounds("conversation-tool-detail-card")
                .is_some()
        );
        host.update(&mut cx, |view, window, cx| {
            let head = group(view).0.head.clone();
            window.focus(&head);
            window.focus_next();
            assert!(!head.is_focused(window));
            assert!(
                group(view).0.scope.contains_focused(window, cx),
                "Tab reaches the first tool"
            );
            let id = group(view).1;
            view.toggle_process_group(id, true, window, cx);
            assert!(
                head.is_focused(window),
                "collapse returns focus to the group head"
            );
        })
        .unwrap();
        draw(&mut window);
        host.update(&mut cx, |view, window, cx| {
            assert!(!group(view).0.open);
            assert_eq!(view.list.bounds_for_item(0).unwrap().size.height, px(56.));
            window.focus_next();
            assert!(
                !group(view).0.scope.contains_focused(window, cx),
                "hidden tools are outside Tab order"
            );
            window.focus(&group(view).0.head);
        })
        .unwrap();
        draw(&mut window);

        press(&mut window, "enter");
        host.update(&mut cx, |view, _, _| assert!(group(view).0.open))
            .unwrap();
        press(&mut window, "space");
        host.update(&mut cx, |view, _, _| assert!(!group(view).0.open))
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn failure_stays_collapsed_and_an_open_group_stays_open_on_settlement() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
            emit(&mut view, cx, 1, turn());
            emit(
                &mut view,
                cx,
                2,
                tool(2, "bash", json!({"command": "pnpm test"})),
            );
            emit(
                &mut view,
                cx,
                3,
                end(
                    TurnEndReason::Failed,
                    Some("Provider returned a structured explanation. ".repeat(10)),
                ),
            );
            emit(
                &mut view,
                cx,
                4,
                ConversationEvent::TurnStarted {
                    turn_id: "second".into(),
                },
            );
            emit(
                &mut view,
                cx,
                5,
                tool(5, "read", json!({"path": "manifest.toml"})),
            );
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(480.), px(440.)));
        draw(&mut window);
        assert!(window.debug_bounds("conversation-process-icon-✕").is_some());
        assert!(window.debug_bounds("conversation-process-body").is_none());
        let second = window.debug_bounds("conversation-process-head-5").unwrap();
        window.simulate_click(second.center(), Modifiers::none());
        host.update(&mut cx, |view, _, cx| {
            emit(
                view,
                cx,
                6,
                ConversationEvent::ToolEnded {
                    tool_id: "5".into(),
                    status: ToolStatus::Succeeded,
                    output: None,
                },
            );
            emit(
                view,
                cx,
                7,
                ConversationEvent::TurnEnded {
                    turn_id: "second".into(),
                    reason: TurnEndReason::Completed,
                    detail: None,
                },
            );
        })
        .unwrap();
        draw(&mut window);
        assert!(window.debug_bounds("conversation-process-icon-✓").is_some());
        assert!(window.debug_bounds("conversation-process-body").is_some());
        host.update(&mut cx, |view, _, _| {
            let failed = view.timeline.items().first().unwrap();
            let failed = view.timeline.process_group_for(&failed.id).unwrap();
            assert!(!view.live_rows.groups[&failed.id].open);
            assert!(failed.full_reason.unwrap().len() > failed.reason.unwrap().len());
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn narrow_card_omits_detail_before_shortening_the_summary_and_keeps_the_arrow() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.strip_locale = matou_native_core::sessions::InterfaceLocale::English;
            emit(&mut view, cx, 1, turn());
            for (index, name) in ["subagent", "web_fetch", "web_search", "bash"]
                .into_iter()
                .enumerate()
            {
                let sequence = index as u64 + 2;
                emit(
                    &mut view,
                    cx,
                    sequence,
                    tool(
                        sequence,
                        name,
                        json!({"command": "a very long command ".repeat(10)}),
                    ),
                );
            }
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(360.), px(440.)));
        draw(&mut window);
        assert!(window.debug_bounds("conversation-process-detail").is_none());
        assert!(
            window
                .debug_bounds("conversation-process-summary:Running commands")
                .is_some()
        );
        let arrow = window.debug_bounds("conversation-process-arrow").unwrap();
        let head = window.debug_bounds("conversation-process-head-2").unwrap();
        assert!(arrow.right() <= head.right() && head.right() <= px(360.));
        host.update(&mut cx, |view, _, cx| {
            emit(view, cx, 6, end(TurnEndReason::Completed, None))
        })
        .unwrap();
        draw(&mut window);
        assert!(
            window
                .debug_bounds(
                    "conversation-process-summary:Coordinated subagents and visited web pages"
                )
                .is_some()
                || window
                    .debug_bounds("conversation-process-summary:Coordinated subagents")
                    .is_some()
        );
        assert!(
            window.debug_bounds("conversation-process-icon-–").is_some(),
            "missing results stay neutral"
        );
        assert!(window.debug_bounds("conversation-process-icon-✓").is_none());
    }

    #[::core::prelude::v1::test]
    fn narrow_english_group_reserves_the_stopped_and_failed_labels() {
        for (reason, detail, status, glyph) in [
            (
                TurnEndReason::Interrupted,
                None,
                "conversation-process-terminal-status:Stopped",
                "conversation-process-icon-–",
            ),
            (
                TurnEndReason::Failed,
                Some("A long failure reason that does not fit on the group header".repeat(3)),
                "conversation-process-terminal-status:Execution failed",
                "conversation-process-icon-✕",
            ),
        ] {
            let mut cx = TestAppContext::single();
            let host = cx.add_window(|_, cx| {
                let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
                view.strip_locale = InterfaceLocale::English;
                emit(&mut view, cx, 1, turn());
                for (index, name) in ["read", "bash", "edit"].into_iter().enumerate() {
                    let sequence = index as u64 + 2;
                    emit(&mut view, cx, sequence, tool(sequence, name, json!({})));
                }
                emit(&mut view, cx, 5, end(reason, detail));
                view
            });
            let mut window = VisualTestContext::from_window(host.into(), &cx);
            window.simulate_resize(size(px(360.), px(440.)));
            draw(&mut window);
            let state = window.debug_bounds(status).unwrap();
            let arrow = window.debug_bounds("conversation-process-arrow").unwrap();
            assert!(state.size.width >= px(42.) && state.right() <= arrow.left());
            assert!(window.debug_bounds(glyph).is_some());
            let summary = window
                .debug_bounds("conversation-process-summary:Read files and ran commands")
                .or_else(|| window.debug_bounds("conversation-process-summary:Read files"))
                .unwrap();
            assert!(summary.right() <= state.left());
        }
    }

    #[::core::prelude::v1::test]
    fn group_body_is_capped_and_scrolling_only_follows_when_it_was_at_bottom() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            emit(&mut view, cx, 1, turn());
            for sequence in 2..=36 {
                emit(
                    &mut view,
                    cx,
                    sequence,
                    tool(sequence, "read", json!({"path": format!("{sequence}.txt")})),
                );
            }
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(480.), px(540.)));
        draw(&mut window);
        let head = window.debug_bounds("conversation-process-head-2").unwrap();
        window.simulate_click(head.center(), Modifiers::none());
        draw(&mut window);
        let body = window.debug_bounds("conversation-process-scroll").unwrap();
        let before = host
            .update(&mut cx, |view, _, _| {
                let state = group(view).0;
                assert!(
                    (body.size.height - group_body_height(view.timeline_viewport().size.height))
                        .abs()
                        <= px(1.)
                );
                assert!(state.scroll.max_offset().height > px(500.));
                assert!(group_at_bottom(&state.scroll));
                state.scroll.offset().y
            })
            .unwrap();
        window.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(56.))),
            ..Default::default()
        });
        let after = host
            .update(&mut cx, |view, _, cx| {
                let after = group(view).0.scroll.offset().y;
                assert!(after > before);
                emit(view, cx, 37, tool(37, "read", json!({"path":"new.txt"})));
                after
            })
            .unwrap();
        draw(&mut window);
        host.update(&mut cx, |view, _, _| {
            assert_eq!(group(view).0.scroll.offset().y, after)
        })
        .unwrap();
        window.simulate_event(ScrollWheelEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-4000.))),
            ..Default::default()
        });
        draw(&mut window);
        host.update(&mut cx, |view, _, cx| {
            assert!(group_at_bottom(&group(view).0.scroll));
            emit(view, cx, 38, tool(38, "read", json!({"path":"newer.txt"})));
        })
        .unwrap();
        draw(&mut window);
        host.update(&mut cx, |view, _, _| {
            assert!(group_at_bottom(&group(view).0.scroll))
        })
        .unwrap();
        assert_eq!(group_body_height(px(1000.)), px(400.));
    }

    #[::core::prelude::v1::test]
    fn opening_and_closing_preserves_outer_anchor_and_edges_release_the_wheel() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            emit(&mut view, cx, 1, turn());
            for sequence in 2..=12 {
                emit(&mut view, cx, sequence, message(sequence));
            }
            for sequence in 13..=32 {
                emit(
                    &mut view,
                    cx,
                    sequence,
                    tool(sequence, "bash", json!({"command":"echo ok"})),
                );
            }
            for sequence in 33..=52 {
                emit(&mut view, cx, sequence, message(sequence));
            }
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(480.), px(460.)));
        host.update(&mut cx, |view, _, _| {
            view.list.scroll_to(ListOffset {
                item_ix: 10,
                offset_in_item: px(4.),
            });
            view.set_follow_tail(false);
        })
        .unwrap();
        draw(&mut window);
        let head = window.debug_bounds("conversation-process-head-13").unwrap();
        let anchor = window.debug_bounds("conversation-assistant-12").unwrap();
        window.simulate_click(head.center(), Modifiers::none());
        draw(&mut window);
        assert_eq!(
            window.debug_bounds("conversation-process-head-13").unwrap(),
            head
        );
        assert_eq!(
            window.debug_bounds("conversation-assistant-12").unwrap(),
            anchor
        );
        window.simulate_click(head.center(), Modifiers::none());
        draw(&mut window);
        assert_eq!(
            window.debug_bounds("conversation-assistant-12").unwrap(),
            anchor
        );
        window.simulate_click(head.center(), Modifiers::none());
        draw(&mut window);
        let body = window.debug_bounds("conversation-process-scroll").unwrap();
        host.update(&mut cx, |view, _, _| {
            group(view).0.scroll.set_offset(point(px(0.), px(0.)))
        })
        .unwrap();
        draw(&mut window);
        let y = body.top() + px(15.);
        let before = host
            .update(&mut cx, |view, _, _| view.list.logical_scroll_top())
            .unwrap();
        window.simulate_event(ScrollWheelEvent {
            position: point(body.center().x, y),
            delta: ScrollDelta::Pixels(point(px(0.), px(80.))),
            ..Default::default()
        });
        host.update(&mut cx, |view, _, _| {
            assert!(view.list.logical_scroll_top().item_ix < before.item_ix);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn manual_toggle_keeps_the_head_at_the_same_y_when_the_list_was_at_the_tail() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 0), cx);
            emit(&mut view, cx, 1, turn());
            for sequence in 2..=19 {
                emit(&mut view, cx, sequence, message(sequence));
            }
            for sequence in 20..=54 {
                emit(
                    &mut view,
                    cx,
                    sequence,
                    tool(sequence, "read", json!({"path":"report.txt"})),
                );
            }
            for sequence in 55..=59 {
                emit(&mut view, cx, sequence, message(sequence));
            }
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(622.), px(460.)));
        draw(&mut window);
        host.update(&mut cx, |view, _, _| view.restore_scroll(px(0.)))
            .unwrap();
        draw(&mut window);
        // With the copy row, five replies fill the short viewport. The
        // cached bounds of an off-screen header are not a valid click target.
        let last = window.debug_bounds("conversation-assistant-59").unwrap();
        host.update(&mut cx, |view, _, _| {
            assert!(view.follows_tail());
            assert!(last.bottom() <= view.timeline_viewport().bottom());
        })
        .unwrap();
        window.simulate_resize(size(px(622.), px(600.)));
        draw(&mut window);
        let (initial, viewport) = host
            .update(&mut cx, |view, _, _| {
                assert!(view.follows_tail());
                let distance = view.distance_from_tail();
                assert!(distance <= px(1.), "{distance:?}");
                (view.list.logical_scroll_top(), view.timeline_viewport())
            })
            .unwrap();
        assert!(initial.item_ix > 0);
        let head = window.debug_bounds("conversation-process-head-20").unwrap();
        assert!(head.top() >= viewport.top() && head.bottom() <= viewport.bottom());

        for _ in 0..2 {
            window.simulate_click(head.center(), Modifiers::none());
            draw(&mut window);
            assert_eq!(
                window.debug_bounds("conversation-process-head-20"),
                Some(head)
            );
            host.update(&mut cx, |view, _, _| assert!(!view.follows_tail()))
                .unwrap();
        }
        window.simulate_click(head.center(), Modifiers::none());
        draw(&mut window);
        let body = window.debug_bounds("conversation-process-scroll").unwrap();
        assert!(
            body.bottom() > viewport.bottom()
                || host
                    .update(&mut cx, |view, _, _| view.distance_from_tail() > px(1.))
                    .unwrap()
        );
        let position = point(head.center().x, head.center().y);
        window.simulate_event(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Pixels(point(px(0.), px(-4000.))),
            ..Default::default()
        });
        host.update(&mut cx, |view, _, _| assert!(view.follows_tail()))
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn live_background_wakeup_within_one_user_prompt_merges_phases_with_single_tail_action_bar() {
        use matou_native_runtime::conversation::{MessageRole, TurnEndReason};

        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.enable_branch_actions_for_test(ProviderId::Dsh);
            emit(
                &mut view,
                cx,
                1,
                ConversationEvent::MessageDone {
                    turn_id: "t1".into(),
                    item_id: "u1".into(),
                    role: MessageRole::User,
                    text: "为啥是 272 不是 872 吗".into(),
                },
            );
            emit(
                &mut view,
                cx,
                2,
                ConversationEvent::TurnStarted {
                    turn_id: "t1".into(),
                },
            );
            emit(&mut view, cx, 3, tool(3, "bash", json!({"command": "env"})));
            emit(
                &mut view,
                cx,
                4,
                ConversationEvent::ToolEnded {
                    tool_id: "3".into(),
                    status: ToolStatus::Succeeded,
                    output: Some(json!("872000")),
                },
            );
            emit(
                &mut view,
                cx,
                5,
                ConversationEvent::MessageDone {
                    turn_id: "t1".into(),
                    item_id: "a1".into(),
                    role: MessageRole::Assistant,
                    text: "第一阶段答复：\n\n- 默认 272K\n- 实际生效 872K".into(),
                },
            );
            emit(
                &mut view,
                cx,
                6,
                ConversationEvent::TurnEnded {
                    turn_id: "t1".into(),
                    reason: TurnEndReason::Completed,
                    detail: None,
                },
            );
            // Background wakeup sub-turn t2 starts before user speaks again:
            emit(
                &mut view,
                cx,
                7,
                ConversationEvent::TurnStarted {
                    turn_id: "t2".into(),
                },
            );
            emit(
                &mut view,
                cx,
                8,
                ConversationEvent::MessageDone {
                    turn_id: "t2".into(),
                    item_id: "interim".into(),
                    role: MessageRole::Assistant,
                    text: "基线测试复现了既有失败，继续核对菜单。".into(),
                },
            );
            emit(
                &mut view,
                cx,
                9,
                tool(9, "bash", json!({"command": "cargo test"})),
            );
            view
        });
        let mut window = VisualTestContext::from_window(host.into(), &cx);
        window.simulate_resize(size(px(720.), px(620.)));
        draw(&mut window);

        // While background sub-turn t2 is running, t1's mid-turn reply must carry NO action bar.
        host.update(&mut cx, |view, _, _| {
            assert!(
                view.live_rows.action_bars.is_empty(),
                "no assistant action bar may appear while background follow-up turn is still running"
            );
        })
        .unwrap();
        assert!(
            window.debug_bounds("message-branch").is_none(),
            "mid-turn assistant reply must not paint a branch action button while t2 runs"
        );

        // Settle background sub-turn t2 with a closing reply.
        host.update(&mut cx, |view, _, cx| {
            emit(
                view,
                cx,
                10,
                ConversationEvent::ToolEnded {
                    tool_id: "9".into(),
                    status: ToolStatus::Succeeded,
                    output: Some(json!("ok")),
                },
            );
            emit(
                view,
                cx,
                11,
                ConversationEvent::MessageDone {
                    turn_id: "t2".into(),
                    item_id: "a2".into(),
                    role: MessageRole::Assistant,
                    text: "菜单这块做完了，代码和测试都过了验收。".into(),
                },
            );
            emit(
                view,
                cx,
                12,
                ConversationEvent::TurnEnded {
                    turn_id: "t2".into(),
                    reason: TurnEndReason::Completed,
                    detail: None,
                },
            );
            // Expected rows: [0] u1, [1] Phase1 TurnFold, [2] a1 (no bar), [3] Phase2 TurnFold (interim+tool), [4] a2 (single bar)
            assert_eq!(view.row_count(), 5);
            assert_eq!(
                view.live_rows.action_bars.len(),
                1,
                "merged multi-wakeup user turn must retain exactly one turn-tail action bar"
            );
            let only_bar_id = view.live_rows.action_bars.keys().next().unwrap();
            assert_eq!(
                only_bar_id.native_id, "a2",
                "only the closing reply at the end of the user turn may carry the action bar"
            );
        })
        .unwrap();
        draw(&mut window);
        assert!(
            window
                .debug_bounds("conversation-process-summary:1 次工具调用 · 1 条中间说明")
                .is_some()
        );
        assert!(
            window.debug_bounds("message-branch").is_some(),
            "closing reply at the tail of the user turn must expose the branch button"
        );
    }
}
