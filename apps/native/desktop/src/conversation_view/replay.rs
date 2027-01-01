use std::{
    borrow::Cow,
    collections::VecDeque,
    sync::atomic::{AtomicU64, Ordering},
};

use matou_native_runtime::conversation::{
    ProviderId,
    history::{
        HistoryResult, HistoryRow, ReplayBinding, ReplayCursor, ReplayImage, ReplayPosition, ReplayRequest,
        ReplayScope,
    },
};
use crate::conversation_materials::{PreviewImage, render_pixels};

use super::{
    history_process_group::{
        HistoryEntry, HistoryProcessGroup, ProjectedTimelineTurn, TimelineEntry,
        TimelineFoldMember, TimelineTurnFold, TimelineTurnTail, codex_turn_index_of_row,
        project_page, project_timeline_turns,
    },
    process_group_view::{GroupDisclosure, GroupHeader},
    turn_fold::{ActionBarMeta, TurnFoldStats},
    *,
};

const READING_HISTORY: &str = "正在读取会话记录…";
const HISTORY_GAP: &str = "完整历史暂不可回填";
const AUTOLOAD_TOP_ROWS: usize = 2;

pub(super) fn has_unlocated_gap(gap: Option<matou_native_runtime::conversation::history::HistoryGapKind>) -> bool {
    gap.is_some_and(|gap| {
        gap != matou_native_runtime::conversation::history::HistoryGapKind::TruncatedBackfill
    })
}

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
    TurnFold(
        matou_native_runtime::conversation::ProcessGroupId,
        TimelineItemId,
    ),
}

pub(super) struct ReplayFoldSlice {
    pub(super) after_visible_id: Option<String>,
    pub(super) rows: Vec<ReplayRow>,
}

struct ExpandedChildMeta {
    snapshot: String,
    fold_anchor_id: String,
    after_visible_id: Option<String>,
}

pub(super) enum ReplayRow {
    Plain(HistoryRow),
    TimelinePlain {
        row: HistoryRow,
        action_bar: Option<ActionBarMeta>,
    },
    Group {
        snapshot: String,
        group: HistoryProcessGroup,
        disclosure: GroupDisclosure,
    },
    TurnFold {
        snapshot: String,
        anchor_row: HistoryRow,
        stats: TurnFoldStats,
        disclosure: GroupDisclosure,
        collapsed_slices: Vec<ReplayFoldSlice>,
    },
    TurnTail(TimelineTurnTail),
}

impl ReplayRow {
    pub(super) fn first(&self) -> &HistoryRow {
        match self {
            Self::Plain(row) | Self::TimelinePlain { row, .. } => row,
            Self::Group { group, .. } => &group.members[0],
            Self::TurnFold { anchor_row, .. } => anchor_row,
            Self::TurnTail(tail) => &tail.synthetic_row,
        }
    }

    pub(super) fn focus_scope(&self) -> Option<FocusHandle> {
        match self {
            Self::Plain(_) | Self::TimelinePlain { .. } | Self::TurnTail(_) => None,
            Self::Group { disclosure, .. } | Self::TurnFold { disclosure, .. } => {
                Some(disclosure.scope())
            }
        }
    }

    pub(super) fn flow_kind(&self) -> FlowKind {
        match self {
            Self::Plain(row) | Self::TimelinePlain { row, .. } => row.kind.into(),
            Self::Group { .. } | Self::TurnFold { .. } => FlowKind::Tool,
            Self::TurnTail(_) => FlowKind::Other,
        }
    }

    pub(super) fn carries_turn_action_bar(&self) -> bool {
        matches!(
            self,
            Self::TimelinePlain {
                action_bar: Some(_),
                ..
            } | Self::TurnTail(_)
        )
    }
}

struct LeadingTurnState {
    snapshot: String,
    raw_stream: Vec<Option<HistoryRow>>,
    first_sealed_anchor_id: Option<String>,
}

#[derive(Default)]
pub(super) struct ReplayRows {
    pub(super) rows: VecDeque<ReplayRow>,
    positions_from_end: HashMap<String, usize>,
    expanded_children: HashMap<String, ExpandedChildMeta>,
    leading_turn: Option<LeadingTurnState>,
}

fn find_first_sealed_turn_index(
    provider: ProviderId,
    turns: &[ProjectedTimelineTurn],
) -> Option<usize> {
    if turns.len() <= 1 {
        return None;
    }
    let mut saw_gap = turns[0].raw_rows.iter().any(Option::is_none);
    let mut seen_codex_turns: HashSet<u64> = turns[0]
        .raw_rows
        .iter()
        .flatten()
        .filter_map(|r| codex_turn_index_of_row(provider, r))
        .collect();
    for (idx, turn) in turns.iter().enumerate().skip(1) {
        if saw_gap || turn.raw_rows.iter().any(Option::is_none) {
            let seal_at =
                if turn.entries.is_empty() && turn.raw_rows.iter().all(Option::is_none) {
                    idx + 1
                } else {
                    idx
                };
            return (seal_at < turns.len()).then_some(seal_at);
        }
        let starts_with_opening_user = turn
            .raw_rows
            .iter()
            .flatten()
            .next()
            .is_some_and(|r| {
                r.kind == HistoryItemKind::User && r.payload.get("questionReply").is_none()
            });
        if starts_with_opening_user {
            if provider != ProviderId::Codex {
                return Some(idx);
            }
            let first_codex_turn = turn
                .raw_rows
                .iter()
                .flatten()
                .find_map(|r| codex_turn_index_of_row(provider, r));
            if first_codex_turn.is_none_or(|t| !seen_codex_turns.contains(&t)) {
                return Some(idx);
            }
        }
        saw_gap |= turn.raw_rows.iter().any(Option::is_none);
        for row in turn.raw_rows.iter().flatten() {
            if let Some(t) = codex_turn_index_of_row(provider, row) {
                seen_codex_turns.insert(t);
            }
        }
    }
    None
}

fn expand_localized_seams(rows: Vec<Option<HistoryRow>>) -> Vec<Option<HistoryRow>> {
    let mut stream = Vec::with_capacity(rows.len());
    for entry in rows {
        let Some(row) = entry else {
            stream.push(None);
            continue;
        };
        let gap_before = row.payload["gapBefore"] == true;
        let gap_after = row.payload["gapAfter"] == true;
        if gap_before {
            stream.push(None);
        }
        stream.push(Some(row));
        if gap_after {
            stream.push(None);
        }
    }
    stream
}

fn has_unverified_tool_gap(rows: &[Option<HistoryRow>], unlocated_gap: bool) -> bool {
    unlocated_gap
        && rows.iter().flatten().any(|row| {
            matches!(row.kind, HistoryItemKind::ToolUse | HistoryItemKind::ToolResult)
                && row.payload["seamChecked"] != true
        })
}

impl ReplayRows {
    pub(super) fn project(
        &self,
        provider: ProviderId,
        rows: impl IntoIterator<Item = Option<HistoryRow>>,
        unlocated_gap: bool,
    ) -> Vec<HistoryEntry> {
        let mut seen = HashSet::new();
        let rows: Vec<Option<HistoryRow>> = rows
            .into_iter()
            .map(|row| {
                row.filter(|row| {
                    !self.positions_from_end.contains_key(&row.id) && seen.insert(row.id.clone())
                })
            })
            .collect();
        if has_unverified_tool_gap(&rows, unlocated_gap) {
            // A page-level gap does not say which rows straddle it.
            rows.into_iter()
                .flatten()
                .filter(|row| !super::history_process_group::blank_assistant(row))
                .map(HistoryEntry::Row)
                .collect()
        } else {
            project_page(provider, expand_localized_seams(rows))
        }
    }

    pub(super) fn prepend_timeline_page(
        &mut self,
        snapshot: &str,
        provider: ProviderId,
        rows: impl IntoIterator<Item = Option<HistoryRow>>,
        unlocated_gap: bool,
        mut disclosure: impl FnMut(&str) -> GroupDisclosure,
    ) -> (usize, usize) {
        let mut seen = HashSet::new();
        let rows: Vec<Option<HistoryRow>> = rows
            .into_iter()
            .map(|row| {
                row.filter(|row| {
                    !self.positions_from_end.contains_key(&row.id) && seen.insert(row.id.clone())
                })
            })
            .collect();
        if rows.iter().all(Option::is_none) && rows.is_empty() {
            return (0, 0);
        }
        if has_unverified_tool_gap(&rows, unlocated_gap) {
            self.leading_turn = None;
            let fallback_entries: Vec<TimelineEntry> = rows
                .into_iter()
                .flatten()
                .filter(|row| !super::history_process_group::blank_assistant(row))
                .map(|row| {
                    let action_bar = (row.kind == HistoryItemKind::Assistant).then_some(
                        ActionBarMeta {
                            branch_unavailable: true,
                        },
                    );
                    TimelineEntry::Row { row, action_bar }
                })
                .collect();
            let new_front = self.build_and_prepend_rows(
                snapshot,
                fallback_entries,
                &HashSet::new(),
                &HashSet::new(),
                &mut disclosure,
            );
            self.rebuild_positions();
            return (0, new_front);
        }

        let page_stream = expand_localized_seams(rows);
        if page_stream.is_empty() {
            return (0, 0);
        }
        let has_dialogue = |stream: &[Option<HistoryRow>]| {
            stream.iter().flatten().any(|r| {
                matches!(
                    r.kind,
                    HistoryItemKind::User
                        | HistoryItemKind::Assistant
                        | HistoryItemKind::Compaction
                        | HistoryItemKind::CompactionSummary
                )
            })
        };

        let can_stitch = self.leading_turn.as_ref().is_some_and(|lt| {
            lt.snapshot == snapshot && (has_dialogue(&lt.raw_stream) || has_dialogue(&page_stream))
        });

        let mut open_fold_members: HashSet<String> = HashSet::new();
        let mut open_group_members: HashSet<String> = HashSet::new();
        let (replaced_front, existing_sealed_anchor, combined) = if can_stitch {
            let lt = self.leading_turn.take().unwrap();
            let replaced = match &lt.first_sealed_anchor_id {
                Some(anchor_id) => self
                    .rows
                    .iter()
                    .position(|r| r.first().id == *anchor_id)
                    .unwrap_or(self.rows.len()),
                None => self.rows.len(),
            };
            let mut open_fold_anchors: HashSet<String> = HashSet::new();
            let mut drained_rows: Vec<ReplayRow> = self.rows.drain(0..replaced).collect();
            for row in &drained_rows {
                if let ReplayRow::TurnFold {
                    anchor_row,
                    disclosure: disc,
                    ..
                } = row
                    && disc.is_open()
                {
                    open_fold_anchors.insert(anchor_row.id.clone());
                    if let Some(member_id) = anchor_row.id.strip_prefix("turn-fold:") {
                        open_fold_members.insert(member_id.to_owned());
                    }
                }
            }
            for row in drained_rows.drain(..) {
                let first_id = row.first().id.clone();
                if let Some(meta) = self.expanded_children.remove(&first_id)
                    && open_fold_anchors.contains(&meta.fold_anchor_id)
                {
                    open_fold_members.insert(first_id);
                }
                match row {
                    ReplayRow::Group {
                        group,
                        disclosure: disc,
                        ..
                    } if disc.is_open() => {
                        for m in group.members {
                            open_group_members.insert(m.id);
                        }
                    }
                    ReplayRow::TurnFold {
                        collapsed_slices, ..
                    } => {
                        for slice in collapsed_slices {
                            for child in slice.rows {
                                if let ReplayRow::Group {
                                    group,
                                    disclosure: disc,
                                    ..
                                } = child
                                    && disc.is_open()
                                {
                                    for m in group.members {
                                        open_group_members.insert(m.id);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            let mut merged = Vec::with_capacity(page_stream.len() + lt.raw_stream.len());
            merged.extend(page_stream);
            merged.extend(lt.raw_stream);
            (replaced, lt.first_sealed_anchor_id, merged)
        } else {
            let existing_anchor = self.rows.front().map(|r| r.first().id.clone());
            self.leading_turn = None;
            (0, existing_anchor, page_stream)
        };

        let mut projected_turns = project_timeline_turns(provider, combined);
        let split_k = find_first_sealed_turn_index(provider, &projected_turns)
            .unwrap_or(projected_turns.len());
        let sealed_turns = projected_turns.split_off(split_k);
        let unsealed_turns = projected_turns;

        let sealed_entries: Vec<TimelineEntry> =
            sealed_turns.into_iter().flat_map(|t| t.entries).collect();
        let sealed_inserted = self.build_and_prepend_rows(
            snapshot,
            sealed_entries,
            &open_fold_members,
            &open_group_members,
            &mut disclosure,
        );
        let new_sealed_anchor = if sealed_inserted > 0 {
            self.rows.front().map(|r| r.first().id.clone())
        } else {
            existing_sealed_anchor
        };

        let mut unsealed_raw = Vec::new();
        let mut unsealed_entries = Vec::new();
        for turn in unsealed_turns {
            unsealed_raw.extend(turn.raw_rows);
            unsealed_entries.extend(turn.entries);
        }
        let unsealed_inserted = self.build_and_prepend_rows(
            snapshot,
            unsealed_entries,
            &open_fold_members,
            &open_group_members,
            &mut disclosure,
        );
        if !unsealed_raw.is_empty() {
            self.leading_turn = Some(LeadingTurnState {
                snapshot: snapshot.to_owned(),
                raw_stream: unsealed_raw,
                first_sealed_anchor_id: new_sealed_anchor,
            });
        } else {
            self.leading_turn = None;
        }
        self.rebuild_positions();
        (replaced_front, unsealed_inserted + sealed_inserted)
    }

    fn build_and_prepend_rows(
        &mut self,
        snapshot: &str,
        entries: Vec<TimelineEntry>,
        open_fold_members: &HashSet<String>,
        open_group_members: &HashSet<String>,
        disclosure: &mut impl FnMut(&str) -> GroupDisclosure,
    ) -> usize {
        if entries.is_empty() {
            return 0;
        }
        let mut built: Vec<ReplayRow> = Vec::with_capacity(entries.len());
        for entry in entries {
            match entry {
                TimelineEntry::Row {
                    row,
                    action_bar: None,
                } => built.push(ReplayRow::Plain(row)),
                TimelineEntry::Row { row, action_bar } => {
                    built.push(ReplayRow::TimelinePlain { row, action_bar });
                }
                TimelineEntry::Group(group) => {
                    let was_open = group
                        .members
                        .iter()
                        .any(|m| open_group_members.contains(&m.id));
                    let mut disc = disclosure(&group.members[0].id);
                    if was_open {
                        disc.set_open(true);
                    }
                    built.push(ReplayRow::Group {
                        snapshot: snapshot.to_owned(),
                        disclosure: disc,
                        group,
                    });
                }
                TimelineEntry::TurnFold(TimelineTurnFold {
                    anchor_row,
                    stats,
                    slices,
                }) => {
                    let mut should_expand = anchor_row
                        .id
                        .strip_prefix("turn-fold:")
                        .is_some_and(|id| open_fold_members.contains(id));
                    let mut collapsed_slices = Vec::with_capacity(slices.len());
                    for slice in slices {
                        let mut child_rows = Vec::with_capacity(slice.members.len());
                        for member in slice.members {
                            match member {
                                TimelineFoldMember::Row(row) => {
                                    should_expand |= open_fold_members.contains(&row.id);
                                    child_rows.push(ReplayRow::Plain(row));
                                }
                                TimelineFoldMember::Group(group) => {
                                    should_expand |= group
                                        .members
                                        .iter()
                                        .any(|m| open_fold_members.contains(&m.id));
                                    let was_open = group
                                        .members
                                        .iter()
                                        .any(|m| open_group_members.contains(&m.id));
                                    let mut disc = disclosure(&group.members[0].id);
                                    if was_open {
                                        disc.set_open(true);
                                    }
                                    child_rows.push(ReplayRow::Group {
                                        snapshot: snapshot.to_owned(),
                                        group,
                                        disclosure: disc,
                                    });
                                }
                            }
                        }
                        collapsed_slices.push(ReplayFoldSlice {
                            after_visible_id: slice.after_visible_id,
                            rows: child_rows,
                        });
                    }
                    let mut disc = disclosure(&anchor_row.id);
                    if should_expand {
                        disc.set_open(true);
                    }
                    built.push(ReplayRow::TurnFold {
                        snapshot: snapshot.to_owned(),
                        anchor_row,
                        stats,
                        disclosure: disc,
                        collapsed_slices,
                    });
                }
                TimelineEntry::TurnTail(tail) => built.push(ReplayRow::TurnTail(tail)),
            }
        }

        let mut cursor = 0usize;
        while cursor < built.len() {
            let expand_anchor = match &built[cursor] {
                ReplayRow::TurnFold {
                    anchor_row,
                    disclosure: disc,
                    collapsed_slices,
                    ..
                } if disc.is_open() && !collapsed_slices.is_empty() => Some(anchor_row.id.clone()),
                _ => None,
            };
            let Some(fold_anchor_id) = expand_anchor else {
                cursor += 1;
                continue;
            };
            let slices = match &mut built[cursor] {
                ReplayRow::TurnFold {
                    collapsed_slices, ..
                } => std::mem::take(collapsed_slices),
                _ => unreachable!(),
            };
            let mut max_touched = cursor;
            for slice in slices {
                let insert_at = match &slice.after_visible_id {
                    None => cursor + 1,
                    Some(after_id) => (cursor + 1..built.len())
                        .find(|&i| built[i].first().id == *after_id)
                        .map_or(max_touched + 1, |pos| pos + 1),
                };
                for (offset, child) in slice.rows.into_iter().enumerate() {
                    let child_id = child.first().id.clone();
                    self.expanded_children.insert(
                        child_id,
                        ExpandedChildMeta {
                            snapshot: snapshot.to_owned(),
                            fold_anchor_id: fold_anchor_id.clone(),
                            after_visible_id: slice.after_visible_id.clone(),
                        },
                    );
                    let slot = insert_at + offset;
                    built.insert(slot, child);
                    max_touched = max_touched.max(slot);
                }
            }
            cursor += 1;
        }

        let count = built.len();
        for row in built.into_iter().rev() {
            self.rows.push_front(row);
        }
        count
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

    pub(super) fn latest_action_index(&self) -> Option<usize> {
        self.rows
            .iter()
            .rposition(ReplayRow::carries_turn_action_bar)
    }

    pub(super) fn index(&self, id: &str) -> Option<usize> {
        self.positions_from_end
            .get(id)
            .or_else(|| {
                id.strip_prefix("turn-fold:")
                    .and_then(|member_id| self.positions_from_end.get(member_id))
            })
            .map(|end| self.rows.len() - 1 - end)
    }

    fn rebuild_positions(&mut self) {
        self.positions_from_end.clear();
        let len = self.rows.len();
        for (idx, row) in self.rows.iter().enumerate() {
            let pos = len - 1 - idx;
            match row {
                ReplayRow::Plain(r) | ReplayRow::TimelinePlain { row: r, .. } => {
                    self.positions_from_end.insert(r.id.clone(), pos);
                }
                ReplayRow::Group { group, .. } => {
                    for m in &group.members {
                        self.positions_from_end.insert(m.id.clone(), pos);
                    }
                }
                ReplayRow::TurnFold {
                    anchor_row,
                    collapsed_slices,
                    ..
                } => {
                    self.positions_from_end.insert(anchor_row.id.clone(), pos);
                    for slice in collapsed_slices {
                        for child in &slice.rows {
                            match child {
                                ReplayRow::Plain(r) | ReplayRow::TimelinePlain { row: r, .. } => {
                                    self.positions_from_end.insert(r.id.clone(), pos);
                                }
                                ReplayRow::Group { group, .. } => {
                                    for m in &group.members {
                                        self.positions_from_end.insert(m.id.clone(), pos);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                ReplayRow::TurnTail(tail) => {
                    self.positions_from_end
                        .insert(tail.synthetic_row.id.clone(), pos);
                }
            }
        }
    }

    pub(super) fn owns_expanded_child_of_fold(
        &self,
        row_index: usize,
        snapshot: &str,
        fold_anchor_id: &str,
    ) -> bool {
        self.rows
            .get(row_index)
            .and_then(|row| self.expanded_children.get(&row.first().id))
            .is_some_and(|meta| {
                meta.snapshot == snapshot && meta.fold_anchor_id == fold_anchor_id
            })
    }

    pub(super) fn toggle(
        &mut self,
        snapshot: &str,
        first: &str,
        window: &mut Window,
        cx: &App,
    ) -> Option<(usize, FocusHandle, bool)> {
        let index = self.index(first)?;
        match &mut self.rows[index] {
            ReplayRow::Group {
                snapshot: current,
                group,
                disclosure,
            } if snapshot == current && group.members[0].id == first => {
                let closed = disclosure.toggle(false, window, cx);
                Some((index, disclosure.scope(), closed))
            }
            _ => None,
        }
    }

    pub(super) fn toggle_timeline(
        &mut self,
        snapshot: &str,
        first: &str,
        window: &mut Window,
        cx: &App,
    ) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>, bool)> {
        let index = self.index(first)?;
        match &mut self.rows[index] {
            ReplayRow::Group {
                snapshot: current,
                group,
                disclosure,
            } if snapshot == current && group.members[0].id == first => {
                let closed = disclosure.toggle(false, window, cx);
                return Some((index..index + 1, index..index + 1, closed));
            }
            ReplayRow::TurnFold {
                snapshot: current,
                anchor_row,
                ..
            } if snapshot == current && anchor_row.id == first => {}
            _ => return None,
        }

        let closed = match &mut self.rows[index] {
            ReplayRow::TurnFold { disclosure, .. } => disclosure.toggle(false, window, cx),
            _ => unreachable!(),
        };

        if !closed {
            // Expanding: splice stored slices out into `self.rows` at their chronological slots.
            let slices = match &mut self.rows[index] {
                ReplayRow::TurnFold {
                    collapsed_slices, ..
                } => std::mem::take(collapsed_slices),
                _ => unreachable!(),
            };
            let mut max_touched_ix = index;
            let mut inserted_count = 0usize;
            for slice in slices {
                let insert_at = match &slice.after_visible_id {
                    None => index + 1,
                    Some(after_id) => (index + 1..self.rows.len())
                        .find(|&i| self.rows[i].first().id == *after_id)
                        .map_or(max_touched_ix + 1, |pos| pos + 1),
                };
                for (offset, child) in slice.rows.into_iter().enumerate() {
                    let child_id = child.first().id.clone();
                    self.expanded_children.insert(
                        child_id,
                        ExpandedChildMeta {
                            snapshot: snapshot.to_owned(),
                            fold_anchor_id: first.to_owned(),
                            after_visible_id: slice.after_visible_id.clone(),
                        },
                    );
                    let slot = insert_at + offset;
                    self.rows.insert(slot, child);
                    max_touched_ix = max_touched_ix.max(slot);
                    inserted_count += 1;
                }
            }
            self.rebuild_positions();
            let old_end = max_touched_ix + 1 - inserted_count;
            let new_end = max_touched_ix + 1;
            Some((index..old_end, index..new_end, false))
        } else {
            // Collapsing: gather expanded children belonging to this fold back into `collapsed_slices`.
            let mut last_removed_ix = index;
            for i in index + 1..self.rows.len() {
                if self
                    .expanded_children
                    .get(&self.rows[i].first().id)
                    .is_some_and(|m| m.snapshot == snapshot && m.fold_anchor_id == first)
                {
                    last_removed_ix = i;
                }
            }
            let mut restored: Vec<ReplayFoldSlice> = Vec::new();
            let mut removed_count = 0usize;
            let mut cursor = index + 1;
            let mut scanned = index;
            while scanned < last_removed_ix {
                scanned += 1;
                let first_id = self.rows[cursor].first().id.clone();
                let belongs = self
                    .expanded_children
                    .get(&first_id)
                    .is_some_and(|m| m.snapshot == snapshot && m.fold_anchor_id == first);
                if belongs {
                    let meta = self.expanded_children.remove(&first_id).unwrap();
                    let child = self.rows.remove(cursor).unwrap();
                    removed_count += 1;
                    if let Some(last_slice) = restored
                        .last_mut()
                        .filter(|s| s.after_visible_id == meta.after_visible_id)
                    {
                        last_slice.rows.push(child);
                    } else {
                        restored.push(ReplayFoldSlice {
                            after_visible_id: meta.after_visible_id,
                            rows: vec![child],
                        });
                    }
                } else {
                    cursor += 1;
                }
            }
            if let ReplayRow::TurnFold {
                collapsed_slices, ..
            } = &mut self.rows[index]
            {
                *collapsed_slices = restored;
            }
            self.rebuild_positions();
            let old_end = last_removed_ix + 1;
            let new_end = old_end - removed_count;
            Some((index..old_end, index..new_end, true))
        }
    }
}

type Photos = HashMap<String, Vec<(usize, PreviewImage)>>;

fn prepare_photos(images: Vec<ReplayImage>) -> Photos {
    let mut photos = Photos::default();
    for image in images.into_iter().take(ReplayImage::MAX_COUNT) {
        if let Some((original, pixels)) = image.preview() {
            let thumb = render_pixels(pixels);
            photos.entry(image.row).or_default().push((image.offset, PreviewImage { original, thumb }));
        }
    }
    photos
}

#[derive(Default)]
pub(super) struct ReplayTimeline {
    binding: Option<ReplayBinding>,
    final_reply: Option<String>,
    photos: Photos,
    pub(super) reply_expired: bool,
    entries: ReplayRows,
    expanded: HashSet<String>,
    earlier: Option<ReplayCursor>,
    pending: Option<ReplayRequest>,
    retry: Option<ReplayPosition>,
    gap: bool,
    unlocated_gap: bool,
    pub(super) disconnected: bool,
    confirmed_empty: bool,
}

impl ReplayTimeline {
    pub(in crate::conversation_view) fn pending_before_autoload(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|req| matches!(req.position, ReplayPosition::Before(_)))
    }

    pub(in crate::conversation_view) fn has_history_binding(&self) -> bool {
        self.pending.is_some()
            || (!self.confirmed_empty
                && self.binding.as_ref().is_some_and(|b| b.read_on_mount))
    }
}

fn replay_text(row: &HistoryRow) -> Option<&str> {
    if row.kind == HistoryItemKind::User && row.payload["noRecordedReply"] == true {
        row.payload["content"].as_str()
    } else {
        row.payload.as_str()
    }
}

impl ReplayTimeline {
    pub(super) fn loaded_messages<'a>(&'a self, locale: matou_native_core::sessions::InterfaceLocale) -> impl Iterator<Item = (HistoryItemKind, Cow<'a, str>)> {
        fn push_child<'a>(child: &'a ReplayRow, out: &mut Vec<&'a HistoryRow>) {
            if let ReplayRow::Plain(r) | ReplayRow::TimelinePlain { row: r, .. } = child {
                out.push(r);
            }
        }
        let mut ordered_rows: Vec<&'a HistoryRow> = Vec::new();
        let mut deferred_after: HashMap<&'a str, Vec<&'a HistoryRow>> = HashMap::new();
        for entry in &self.entries.rows {
            match entry {
                ReplayRow::Plain(row) | ReplayRow::TimelinePlain { row, .. } => {
                    ordered_rows.push(row);
                    if let Some(after_rows) = deferred_after.remove(row.id.as_str()) {
                        ordered_rows.extend(after_rows);
                    }
                }
                ReplayRow::TurnFold {
                    collapsed_slices, ..
                } => {
                    for slice in collapsed_slices {
                        match &slice.after_visible_id {
                            None => {
                                for child in &slice.rows {
                                    push_child(child, &mut ordered_rows);
                                }
                            }
                            Some(after_id) => {
                                let bucket = deferred_after.entry(after_id.as_str()).or_default();
                                for child in &slice.rows {
                                    push_child(child, bucket);
                                }
                            }
                        }
                    }
                }
                ReplayRow::Group { .. } | ReplayRow::TurnTail(_) => {}
            }
        }
        for (_, remaining) in deferred_after {
            ordered_rows.extend(remaining);
        }
        ordered_rows.into_iter().filter_map(move |row| {
            if !matches!(row.kind, HistoryItemKind::User | HistoryItemKind::Assistant) {
                return None;
            }
            let text = match replay_text(row) {
                Some(text) => Cow::Borrowed(text),
                None if row.kind == HistoryItemKind::User => {
                    Cow::Owned(conversation_cards::QuestionReply::from_history(row)?.text(locale))
                }
                None => return None,
            };
            Some((row.kind, text))
        })
    }

    pub(super) fn prompts(&self) -> Vec<(String,String)> {
        self.entries.rows.iter().filter_map(|r|{
            let (ReplayRow::Plain(row) | ReplayRow::TimelinePlain { row, .. }) = r else {
                return None;
            };
            if row.kind!=HistoryItemKind::User {return None;}
            Some((row.id.clone(),replay_text(row)?.to_owned()))
        }).collect()
    }

    pub(super) fn final_reply(&self, provider: ProviderId) -> Option<&str> {
        let binding = self.binding.as_ref()?;
        if self.disconnected || self.reply_expired || binding.provider != provider {
            return None;
        }
        let (ReplayRow::Plain(row) | ReplayRow::TimelinePlain { row, .. }) = self.entries.rows.back()? else {
            return None;
        };
        if row.kind != HistoryItemKind::Assistant || self.final_reply.as_ref()? != &row.id { return None; }
        row.payload.as_str().filter(|s| !s.trim().is_empty())
    }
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
    pub(super) fn reset_history(&mut self) {
        self.composer.clear_reply();
        self.timeline = Timeline::default();
        self.live_rows = LiveRows::default();
        self.latest_worker_event = None;
        self.replay = ReplayTimeline::default();
        self.refresh_local_actions();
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

    pub(super) fn expire_resume_history(&mut self, envelope: &EventEnvelope) {
        if envelope.meta.provider.uses_resume_snapshot()
            && matches!(envelope.event, ConversationEvent::Ready)
            && self.replay.binding.as_ref().is_some_and(|old| {
                // A newer Ready alone cannot replace the bound session. Only
                // HistoryBinding may authorize a change of native identity.
                old.provider == envelope.meta.provider
                    && old.session_id == envelope.meta.session_id
                    && (self.replay.disconnected || old.generation < envelope.meta.generation)
            })
        {
            self.reset_history();
        }
    }

    pub(super) fn bind_history(&mut self, binding: ReplayBinding, cx: &mut Context<Self>) {
        let previous = self.replay.binding.as_ref();
        // A checked DSH resume opens the original root and captures its whole
        // transcript, including turns previously rendered as live events.
        let replaces_history = binding.provider.uses_resume_snapshot()
            || (binding.provider == ProviderId::Dsh && binding.read_on_mount);
        if !self.replay.disconnected && (previous == Some(&binding)
            || (replaces_history
                && self.latest_worker_event.is_some_and(|(generation, _)| generation > binding.generation))
            || previous.is_some_and(|old| replaces_history
                && old.provider == binding.provider && old.generation > binding.generation))
        {
            return;
        }
        let different_history = (replaces_history && previous.is_none()
            && !self.timeline.items().is_empty())
            || self.replay.disconnected
            || previous.is_some_and(|old| {
                old.provider != binding.provider || old.session_id != binding.session_id
                    // A managed resume freezes the whole thread, including prior live turns.
                    || (replaces_history && old.snapshot != binding.snapshot)
            });
        if different_history {
            self.reset_history();
        }

        self.replay.confirmed_empty = false;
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
            self.replay.unlocated_gap = true;
            self.splice_history(old_header, 0, offset);
        } else if binding.read_on_mount {
            self.request_timeline_history(ReplayPosition::Latest, cx);
        }
    }

    pub(crate) fn history_disconnected(&mut self) {
        // A replacement runtime starts its own worker sequence. Bound views
        // reset this watermark when the new history binding arrives.
        if self.replay.binding.is_none() {
            self.latest_worker_event = None;
        }
        if self.replay.binding.is_some() {
            self.replay.disconnected = true;
            self.replay.photos.clear();
            if let Some(read) = self.replay.pending.take() {
                self.replay.retry = Some(read.position);
            }
        }
        if self.history_pending {
            self.history_pending = false;
            self.history_failed = true;
        }
        self.panel_request = None;
        self.refresh_local_actions();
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
        mut result: HistoryResult,
        cx: &mut Context<Self>,
    ) {
        if let HistoryResult::Page(page) = &mut result
            && !page.images.is_empty()
            && self.replay.pending.as_ref() == Some(&read)
            && !self.replay.disconnected
            && self.replay.binding.as_ref().is_some_and(|b|
                b.provider.uses_resume_snapshot() && b.snapshot == page.snapshot)
        {
            // Insert a fully measured row once. The decoder runs off the UI
            // thread and a changed session or cursor discards the result.
            let images = std::mem::take(&mut page.images);
            let job = cx.background_executor().spawn(async move { prepare_photos(images) });
            cx.spawn(async move |this, cx| {
                let photos = job.await;
                let _ = this.update(cx, |view, cx| {
                    view.finish_timeline_history(read, result, photos, cx);
                    cx.notify();
                });
            }).detach();
            return;
        }
        self.finish_timeline_history(read, result, Photos::default(), cx);
    }

    fn finish_timeline_history(
        &mut self,
        read: ReplayRequest,
        result: HistoryResult,
        photos: Photos,
        cx: &mut Context<Self>,
    ) {
        if self.replay.pending.as_ref() != Some(&read) || self.replay.disconnected {
            return;
        }
        let old_header = self.replay.header_len();
        let offset = self.list.logical_scroll_top();
        self.replay.pending = None;
        let mut replaced_front = 0;
        let mut inserted = 0;
        if let HistoryResult::Page(page) = result
            && let Some(binding) = self
                .replay
                .binding
                .as_ref()
                .filter(|binding| binding.snapshot == page.snapshot)
        {
            if matches!(read.position, ReplayPosition::Latest) {
                self.replay.final_reply = page.final_reply;
            }
            let unlocated_gap = has_unlocated_gap(page.gap);
            let truly_unlocated = unlocated_gap
                && page.rows.iter().any(|row| {
                    matches!(row.kind, HistoryItemKind::ToolUse | HistoryItemKind::ToolResult)
                        && row.payload["seamChecked"] != true
                });
            self.replay.photos.extend(photos);
            (replaced_front, inserted) = self.replay.entries.prepend_timeline_page(
                &page.snapshot,
                binding.provider,
                page.rows.into_iter().map(Some),
                unlocated_gap,
                |_| GroupDisclosure::new(cx),
            );
            self.replay.earlier = page.earlier;
            self.replay.gap |= page.gap.is_some();
            self.replay.unlocated_gap |= unlocated_gap || truly_unlocated;
            self.replay.confirmed_empty = matches!(read.position, ReplayPosition::Latest)
                && self.replay.entries.rows.is_empty()
                && self.replay.earlier.is_none()
                && !self.replay.gap;
        } else {
            self.replay.retry = Some(read.position);
        }
        let anchor_offset = if old_header != 0 && offset.item_ix < old_header {
            px(0.)
        } else {
            offset.offset_in_item
        };
        self.splice_history_front(
            old_header,
            replaced_front,
            inserted,
            ListOffset {
                item_ix: offset.item_ix,
                offset_in_item: anchor_offset,
            },
        );
        self.refresh_local_actions();
    }

    pub(super) fn maybe_autoload_earlier(&mut self, top: ListOffset, cx: &mut Context<Self>) {
        if self.follow_tail
            || self.replay.pending.is_some()
            || self.replay.retry.is_some()
            || self.replay.disconnected
        {
            return;
        }
        let Some(cursor) = self.replay.earlier.clone() else {
            return;
        };
        if top.item_ix <= self.replay.header_len() + AUTOLOAD_TOP_ROWS {
            self.request_timeline_history(ReplayPosition::Before(cursor), cx);
        }
    }

    pub(super) fn autoload_earlier_on_upward_wheel(&mut self, cx: &mut Context<Self>) {
        if self.replay.pending.is_some()
            || self.replay.retry.is_some()
            || self.replay.disconnected
        {
            return;
        }
        let Some(cursor) = self.replay.earlier.clone() else {
            return;
        };
        let top = self.list.logical_scroll_top();
        if top.item_ix > self.replay.header_len() + AUTOLOAD_TOP_ROWS {
            return;
        }
        if self.follow_tail {
            let anchor_ix = top.item_ix.max(self.replay.header_len());
            if let Some(anchor) = self.anchor_at(anchor_ix) {
                self.follow_tail = false;
                self.scroll_anchor = Some(anchor);
                self.anchor_offset = px(0.);
            }
        }
        self.request_timeline_history(ReplayPosition::Before(cursor), cx);
    }

    fn splice_history(&mut self, old_header: usize, inserted: usize, offset: ListOffset) {
        self.splice_history_front(old_header, 0, inserted, offset);
    }

    fn splice_history_front(
        &mut self,
        old_header: usize,
        replaced_front: usize,
        inserted: usize,
        offset: ListOffset,
    ) {
        if old_header != self.replay.header_len() || replaced_front != 0 || inserted != 0 {
            let header = (0..self.replay.header_len()).map(|_| None);
            let rows = self
                .replay
                .entries
                .rows
                .iter()
                .take(inserted)
                .map(ReplayRow::focus_scope);
            self.list
                .splice_focusable(0..(old_header + replaced_front), header.chain(rows));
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
                    super::process_group_view::LiveRow::TurnFold(fold, first) => {
                        RowAnchor::TurnFold(*fold, first.clone())
                    }
                    super::process_group_view::LiveRow::TurnTail { closing_id, .. } => {
                        RowAnchor::Live(closing_id.clone())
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
            RowAnchor::TurnFold(fold, first) => self
                .live_rows
                .turn_fold_positions
                .get(fold)
                .or_else(|| self.live_rows.positions.get(first))
                .map(|index| self.replay.prefix_len() + index),
        }
    }

    pub(super) fn scroll_target(&self, offset: Pixels) -> Option<ListOffset> {
        if self.follow_tail {
            Some(ListOffset {
                item_ix: self.row_count(),
                offset_in_item: px(0.),
            })
        } else {
            Some(ListOffset {
                item_ix: self.anchor_index(self.scroll_anchor.as_ref()?)?,
                offset_in_item: offset,
            })
        }
    }

    pub(super) fn restore_scroll(&self, offset: Pixels) {
        if let Some(target) = self.scroll_target(offset) {
            self.list.scroll_to(target);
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
            return row.flow_kind();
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
        if let Some(replay_index) = index.checked_sub(self.replay.header_len())
            && let Some(row) = self.replay.entries.rows.get(replay_index)
        {
            let is_latest = self.live_rows.rows.is_empty()
                && self.replay.entries.latest_action_index() == Some(replay_index);
            let next_is_compaction = if let Some(next_row) =
                self.replay.entries.rows.get(replay_index + 1)
            {
                matches!(
                    next_row,
                    ReplayRow::Plain(r) | ReplayRow::TimelinePlain { row: r, .. }
                        if r.kind == HistoryItemKind::Compaction
                )
            } else {
                self.live_rows.rows.first().is_some_and(|next_live| {
                    matches!(
                        next_live,
                        super::process_group_view::LiveRow::Item(next_id)
                            if matches!(
                                self.timeline.item(next_id).map(|it| &it.kind),
                                Some(TimelineKind::CompactionBoundary)
                            )
                    )
                })
            };
            return self.render_timeline_replay_row(
                row,
                is_latest,
                !next_is_compaction,
                window,
                cx,
            );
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
                self.render_history_content(surface, row, None, None, false, window, cx)
            }
            ReplayRow::TimelinePlain { row, action_bar } => {
                self.render_history_content(surface, row, None, *action_bar, false, window, cx)
            }
            ReplayRow::Group {
                snapshot,
                group,
                disclosure,
            } => self.render_history_group(surface, snapshot, group, disclosure, window, cx),
            ReplayRow::TurnFold {
                snapshot,
                anchor_row,
                stats,
                disclosure,
                ..
            } => self.render_history_turn_fold(
                surface,
                snapshot,
                &anchor_row.id,
                *stats,
                disclosure,
                true,
                cx,
            ),
            ReplayRow::TurnTail(tail) => self.render_history_turn_tail(tail, false, cx),
        }
    }

    fn render_timeline_replay_row(
        &self,
        row: &ReplayRow,
        is_latest: bool,
        show_fold_bottom_border: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        match row {
            ReplayRow::Plain(row) => self.render_history_content(
                HistorySurface::Timeline,
                row,
                None,
                None,
                false,
                window,
                cx,
            ),
            ReplayRow::TimelinePlain { row, action_bar } => self.render_history_content(
                HistorySurface::Timeline,
                row,
                None,
                *action_bar,
                is_latest,
                window,
                cx,
            ),
            ReplayRow::Group {
                snapshot,
                group,
                disclosure,
            } => self.render_history_group(
                HistorySurface::Timeline,
                snapshot,
                group,
                disclosure,
                window,
                cx,
            ),
            ReplayRow::TurnFold {
                snapshot,
                anchor_row,
                stats,
                disclosure,
                ..
            } => self.render_history_turn_fold(
                HistorySurface::Timeline,
                snapshot,
                &anchor_row.id,
                *stats,
                disclosure,
                show_fold_bottom_border,
                cx,
            ),
            ReplayRow::TurnTail(tail) => self.render_history_turn_tail(tail, is_latest, cx),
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
                                row,
                                Some(scroll),
                                None,
                                false,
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

    #[allow(clippy::too_many_arguments)]
    fn render_history_turn_fold(
        &self,
        surface: HistorySurface,
        snapshot: &str,
        anchor_id: &str,
        stats: TurnFoldStats,
        disclosure: &GroupDisclosure,
        show_bottom_border: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let first = anchor_id.to_owned();
        let selector_suffix = anchor_id.strip_prefix("turn-fold:").unwrap_or(anchor_id);
        let selector = format!("conversation-history-turn-fold-head-{selector_suffix}");
        let snapshot = snapshot.to_owned();
        self.render_turn_fold_header(
            format!("history-turn-fold:{surface:?}:{snapshot}:{first}").into(),
            selector,
            stats,
            disclosure,
            show_bottom_border,
            move |view, window, cx| match surface {
                HistorySurface::Timeline => {
                    view.toggle_history_group(&snapshot, &first, window, cx)
                }
                HistorySurface::Panel => view.toggle_panel_group(&snapshot, &first, window, cx),
            },
            cx,
        )
    }

    fn render_history_turn_tail(
        &self,
        tail: &TimelineTurnTail,
        is_latest: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let style = ConversationStyle::resolve(&self.skin);
        let key = SharedString::from(format!(
            "timeline-history:{:?}:{}:tail",
            cx.entity_id(),
            tail.closing_assistant_id
        ));
        let copied = self.copied_message.as_ref().is_some_and(|(id, _)| id == &key);
        let selector_id = tail.closing_assistant_id.clone();
        let bar = self
            .turn_tail_actions(
                key,
                tail.timestamp_ms,
                tail.closing_assistant_id.clone(),
                tail.meta.branch_unavailable,
                tail.copy_text.clone(),
                style,
                cx,
            )
            .debug_selector(move || format!("conversation-history-turn-tail-{selector_id}"))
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

    fn toggle_history_group(
        &mut self,
        snapshot: &str,
        first: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let header = self.replay.header_len();
        let mut offset = self.list.logical_scroll_top();
        let pre_anchor = self.anchor_at(offset.item_ix);
        let top_belongs_to_collapsing_fold = offset
            .item_ix
            .checked_sub(header)
            .is_some_and(|local_ix| {
                self.replay
                    .entries
                    .owns_expanded_child_of_fold(local_ix, snapshot, first)
            });
        let Some((old_range, new_range, closed)) =
            self.replay.entries.toggle_timeline(snapshot, first, window, cx)
        else {
            return;
        };
        if old_range.len() == 1 && new_range.len() == 1 && old_range == new_range {
            if let Some(scope) = self.replay.entries.rows[new_range.start].focus_scope() {
                self.refresh_process_row(header + new_range.start, scope, closed, cx);
            }
            return;
        }
        if closed {
            if top_belongs_to_collapsing_fold {
                offset.item_ix = header + new_range.start;
                offset.offset_in_item = px(0.);
            } else if offset.item_ix == header + new_range.start && offset.offset_in_item > px(24.)
            {
                offset.offset_in_item = px(0.);
            }
        }
        let anchor = if closed && top_belongs_to_collapsing_fold {
            self.anchor_at(header + new_range.start)
        } else {
            pre_anchor
        };
        let focusables: Vec<Option<FocusHandle>> = self
            .replay
            .entries
            .rows
            .range(new_range.clone())
            .map(ReplayRow::focus_scope)
            .collect();
        self.list
            .splice_focusable((header + old_range.start)..(header + old_range.end), focusables);
        self.follow_tail = false;
        self.anchor_offset = offset.offset_in_item;
        self.scroll_anchor = anchor.or_else(|| self.scroll_anchor.clone());
        self.restore_scroll(offset.offset_in_item);
        cx.notify();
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
            let show_gap_notice = self.replay.retry.is_some()
                || self.replay.unlocated_gap
                || (self.replay.gap && self.replay.earlier.is_none());
            if show_gap_notice {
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

fn history_tool_has_details(payload: &serde_json::Value, codex_result: bool) -> bool {
    if payload["matchedCall"] == true {
        return false;
    }
    if codex_result {
        return true;
    }
    if payload.as_str().is_some_and(|s| !s.trim().is_empty()) {
        return true;
    }
    let has_input = payload.get("input").is_some_and(|v| !v.is_null());
    let has_output = payload.get("output").is_some_and(|v| !v.is_null());
    let has_content = payload
        .get("content")
        .is_some_and(|v| !v.is_null() && v.as_str().is_none_or(|s| !s.trim().is_empty()));
    let has_stream = payload["stream"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    has_input || has_output || has_content || has_stream
}

impl ConversationView {
    fn history_detail_expanded(&self, surface: HistorySurface, id: &str) -> bool {
        match surface {
            HistorySurface::Timeline => self.replay.expanded.contains(id),
            HistorySurface::Panel => self.history_detail.as_deref() == Some(id),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_history_content(
        &self,
        surface: HistorySurface,
        row: &HistoryRow,
        details_scroll: Option<[ScrollHandle; 2]>,
        assistant_action_bar: Option<ActionBarMeta>,
        is_latest_turn: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (kind, id, payload) = (row.kind, row.id.as_str(), &row.payload);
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
        if kind == HistoryItemKind::Approval && !legacy_panel
            && let Some(decision @ ("deny" | "cancel")) = payload["decision"].as_str()
        {
            let result = if decision == "cancel" {
                self.strip_locale.text("已取消", "Cancelled")
            } else {
                self.strip_locale.text("已拒绝", "Denied")
            };
            let tool = payload["name"].as_str().unwrap_or_default();
            let row = conversation_cards::approval_summary(&style, result, tool);
            return if inline {
                message_row(&style).child(message_column(&style).child(row))
            } else {
                row
            };
        }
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
                .unwrap_or_else(|| {
                    if inline && kind == HistoryItemKind::ToolResult {
                        self.strip_locale.text("工具调用", "Tool call")
                    } else {
                        label
                    }
                });
            let status = history_tool_status(kind, payload);
            let locale = self.strip_locale;
            let codex = self.provider.is_some_and(|p| p.id() == ProviderId::Codex);
            if codex && name == "review" && matches!(status, Some(ToolStatus::Cancelled | ToolStatus::Failed)) {
                let title = if status == Some(ToolStatus::Cancelled) {
                    locale.text("审查已停止", "Review stopped")
                } else {
                    locale.text("审查失败", "Review failed")
                };
                let note = conversation_text(title).text_color(rgba(colors.muted));
                return if inline { message_row(&style).child(message_column(&style).child(note)) }
                    else { framed_panel(colors).child(note) };
            }
            let codex_result = codex && payload["turnIndex"].is_u64();
            let name = match (codex_result, name) {
                (true, "commandExecution") => locale.text("执行命令", "Command"),
                (true, "fileChange") => locale.text("修改文件", "File change"),
                (true, "mcpToolCall") => locale.text("调用 MCP 工具", "MCP tool"),
                (true, "dynamicToolCall") => locale.text("调用工具", "Tool call"),
                _ => name,
            };
            // An unmarked historical result uses the shared dash glyph at
            // display time. Its recorded status is still unknown.
            let display_status =
                status.or((kind == HistoryItemKind::ToolResult).then_some(ToolStatus::Cancelled));
            let content = payload
                .as_str()
                .or_else(|| payload["content"].as_str())
                .unwrap_or("");
            let summary = if codex_result {
                let label = match status {
                    Some(ToolStatus::Succeeded) => locale.text("成功", "Succeeded"),
                    Some(ToolStatus::Failed) => locale.text("失败", "Failed"),
                    Some(ToolStatus::Cancelled) => locale.text("已取消", "Cancelled"),
                    _ => locale.text("状态未知", "Unknown status"),
                };
                payload["exitCode"].as_i64().map_or_else(|| label.to_owned(), |exit| {
                    format!("{label} · {} {exit}", locale.text("退出码", "Exit code"))
                })
            } else if kind == HistoryItemKind::ToolUse || payload.get("input").is_some() {
                payload
                    .get("input")
                    .map(|input| conversation_cards::visible_arguments(input, locale))
                    .unwrap_or_default()
            } else if payload["matchedCall"] == true {
                payload["summary"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            } else {
                content
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or_default()
                    .to_owned()
            };
            let summary = if summary.trim().is_empty() {
                // Some history sources deliberately retain only name and
                // outcome. Do not echo the name twice or infer hidden arguments.
                match status {
                    Some(ToolStatus::Succeeded) => locale.text("已完成", "Completed"),
                    Some(ToolStatus::Failed) => locale.text("未完成", "Failed"),
                    Some(ToolStatus::Cancelled) => locale.text("已取消", "Cancelled"),
                    None => locale.text("状态未知", "Status unknown"),
                }.to_owned()
            } else {
                summary
            };
            if !history_tool_has_details(payload, codex_result) {
                // This record retains only the tool name, outcome, and optional
                // redacted single-line summary. Omit the disclosure chevron so
                // clicking never reveals an empty or metadata-only drawer.
                let (glyph, color) = self.tool_glyph(&style, display_status);
                let row = div()
                    .debug_selector(move || format!("conversation-history-tool-{id}"))
                    .w_full()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .h(px(style.tool_row_height))
                    .text_size(px(13.))
                    .line_height(px(24.))
                    .text_color(rgba(style.secondary))
                    .child(
                        div()
                            .debug_selector(|| format!("conversation-tool-icon-{glyph}"))
                            .flex_none()
                            .w(px(16.))
                            .mr(px(6.))
                            .text_center()
                            .text_color(rgba(color))
                            .child(glyph),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conversation-tool-title".into())
                            .flex_none()
                            .max_w(relative(0.45))
                            .truncate()
                            .child(SharedString::from(name.to_owned())),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conversation-tool-separator".into())
                            .mx(px(8.))
                            .size(px(2.))
                            .flex_none()
                            .rounded_full()
                            .bg(rgba(style.caption)),
                    )
                    .child(
                        div()
                            .debug_selector(|| "conversation-tool-summary".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(summary)),
                    );
                return if inline && !grouped {
                    message_row(&style).child(message_column(&style).child(row))
                } else {
                    row
                };
            }
            let body = if expanded {
                let details = codex_result.then(|| serde_json::Value::String(summary.clone()));
                let output = details.as_ref().or_else(|| payload.get("output").filter(|v| !v.is_null()))
                    .or_else(|| payload.get("content"))
                    .or_else(|| (kind == HistoryItemKind::ToolResult).then_some(payload));
                conversation_cards::format_tool_details(
                    payload.get("input"),
                    payload["stream"].as_str().unwrap_or_default(),
                    output,
                )
            } else {
                conversation_cards::ToolDetails::default()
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
        if kind == HistoryItemKind::Compaction && (inline || payload["unconfirmedTask"] == true) {
            let marker = self.compaction_marker(&style, payload["unconfirmedTask"] == true);
            return if inline {
                message_row(&style).child(message_column(&style).child(marker))
            } else { marker };
        }
        if kind == HistoryItemKind::User && !legacy_panel
            && let Some(reply) = conversation_cards::QuestionReply::from_history(row)
        {
            return if inline {
                message_row(&style).child(self.question_reply(message_column(&style), style, key, &reply, window, cx))
            } else {
                framed().child(selectable_text(key, &reply.text(self.strip_locale), window, cx))
            };
        }
        if let Some(text) = replay_text(row) {
            if kind == HistoryItemKind::Assistant {
                let markdown = conversation_skin::assistant_markdown(
                    key.clone(),
                    text,
                    &self.skin,
                    Some(&self.markdown_hscroll),
                    Some(self.markdown_link_handler(cx)),
                    window,
                    cx,
                );
                return if inline {
                    let hover_group = SharedString::from(format!("{key}:assistant-group"));
                    let copied = self.copied_message.as_ref().is_some_and(|(id, _)| id == &key);
                    let content = div()
                        .id(SharedString::from(format!("{key}:assistant-wrap")))
                        .group(hover_group.clone())
                        .w_full()
                        .min_w_0()
                        .child(markdown)
                        .when_some(assistant_action_bar, |container, meta| {
                            let rest_opacity = if copied {
                                1.
                            } else if is_latest_turn {
                                0.72
                            } else {
                                0.
                            };
                            container.child(
                                self.turn_tail_actions(
                                    key,
                                    row.timestamp_ms,
                                    id.to_owned(),
                                    meta.branch_unavailable,
                                    text.into(),
                                    style,
                                    cx,
                                )
                                .opacity(rest_opacity)
                                .group_hover(hover_group, |bar| bar.opacity(1.)),
                            )
                        });
                    message_row(&style).child(assistant_row(
                        message_column(&style),
                        style,
                        content,
                    ))
                } else {
                    framed().child(assistant_row(div().w_full().min_w_0(), style, markdown))
                };
            }
            let missing = kind == HistoryItemKind::User && payload["noRecordedReply"] == true;
            if inline && kind == HistoryItemKind::User {
                if let Some(photos) = self.replay.photos.get(id)
                    && let Some(body) = photo_body(text, photos.iter().map(|(offset, _)| *offset))
                {
                    let images = photos.iter().map(|(_, image)| image.clone()).collect();
                    return message_row(&style).child(self.user_message(
                        style, key, &body, id.to_owned(), images, row.timestamp_ms, missing, window, cx,
                    ));
                }
                return message_row(&style).child(self.user_message(
                    style, key, text, id.to_owned(), Vec::new(), row.timestamp_ms, missing, window, cx,
                ));
            }
            let frame = framed().when(missing, |f| f.child(self.missing_reply_note(&style)));
            return if legacy_panel {
                frame.child(conversation_text(text))
            } else {
                frame.child(selectable_text(key, text, window, cx))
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
    // A <br> in a paragraph is parsed as a detached, empty node here.
    // Keep literal line breaks and indentation in the selectable text run.
    let escaped = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    TextView::html(key, format!("<pre>{escaped}</pre>"), window, cx)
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
            final_reply: None,
            snapshot: snapshot.into(),
            images: vec![],
            rows: (from..to)
                .map(|id| HistoryRow {
                    timestamp_ms: None,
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
    fn tool_layout_across_widths() {
        for width in [360., 520., 952.] {
            for history in [true, false] {
                let mut cx = TestAppContext::single();
                let host = cx.add_window(|_, cx| view(cx));
                let mut visual = VisualTestContext::from_window(host.into(), &cx);
                visual.simulate_resize(size(px(width), px(720.)));
                host.update(&mut cx, |view, _, cx| {
                    let input = json!({"summary": format!("{} +12", "very long summary ".repeat(20)),
                        "items": (0..80).collect::<Vec<_>>()});
                    let output = "result line\n".repeat(80);
                    if history {
                        view.bind_history(binding("tools", "session", 5), cx);
                        let mut saved = page("tools", 0, 16, false);
                        let tool = &mut saved.rows[15];
                        tool.kind = HistoryItemKind::ToolResult;
                        tool.payload = json!({"name":"Read","input":input,"content":output,"isError":true});
                        deliver(view, saved, cx);
                    } else {
                        let mut start = live(1, "read", "");
                        start.event = ConversationEvent::ToolStarted {
                            activity: None, tool_id: "read".into(), item_id: "read".into(),
                            name: "Read".into(), input,
                        };
                        view.apply(start, cx);
                        let mut end = live(2, "read", "");
                        end.event = ConversationEvent::ToolEnded {
                            tool_id: "read".into(), status: ToolStatus::Failed, output: Some(json!(output)),
                        };
                        view.apply(end, cx);
                    }
                }).unwrap();
                let draw = |visual: &mut VisualTestContext| {
                    for _ in 0..2 {
                        visual.update(|window, cx| window.draw(cx).clear());
                    }
                };
                draw(&mut visual);
                if history {
                    // A single standalone historical tool renders flat without a group wrapper.
                    assert!(
                        visual
                            .debug_bounds("conversation-history-process-head-saved:15")
                            .is_none()
                    );
                } else {
                    let head = visual.debug_bounds("conversation-process-head-1").unwrap();
                    visual.simulate_click(head.center(), Modifiers::none());
                    draw(&mut visual);
                }
                let row = visual.debug_bounds("conversation-tool-summary-row").unwrap();
                let summary = visual.debug_bounds("conversation-tool-summary").unwrap();
                eprintln!("width={width} history={history} row={row:?} summary={summary:?}");
                assert_eq!(row.size.height, px(24.));
                assert!(visual.debug_bounds("conversation-tool-icon-✕").is_some());
                assert!(visual.debug_bounds("conversation-tool-detail-card").is_none());
                let count = visual.debug_bounds("conversation-tool-count").unwrap();
                let arrow = visual.debug_bounds("conversation-tool-arrow").unwrap();
                eprintln!("count={count:?} arrow={arrow:?}");
                assert!(summary.right() <= count.left() && count.right() <= arrow.left());
                assert!(arrow.right() <= row.right() && count.size.height == px(24.));
                visual.simulate_click(row.center(), Modifiers::none());
                draw(&mut visual);
                if history {
                    // The group preserves its header anchor when opened near the bottom.
                    host.update(&mut cx, |view, _, _| view.list.scroll_to_reveal_item(15)).unwrap();
                    draw(&mut visual);
                }
                let card = visual.debug_bounds("conversation-tool-detail-card").unwrap();
                eprintln!("card={card:?}");
                let input = visual.debug_bounds("conversation-tool-IN").unwrap();
                let output = visual.debug_bounds("conversation-tool-OUT").unwrap();
                eprintln!("IN={input:?} OUT={output:?}");
                assert_eq!(card.left() - row.left(), px(4.));
                assert_eq!(input.size.height, px(150.));
                assert_eq!(output.size.height, px(150.));
                assert!(input.bottom() <= output.top());
                let outer = host.update(&mut cx, |view, _, _| view.list.logical_scroll_top()).unwrap();
                for (section, moving, fixed) in [
                    (input, "conversation-tool-IN-text", "conversation-tool-OUT-text"),
                    (output, "conversation-tool-OUT-text", "conversation-tool-IN-text"),
                ] {
                    let before = visual.debug_bounds(moving).unwrap();
                    let other = visual.debug_bounds(fixed).unwrap();
                    visual.simulate_event(ScrollWheelEvent {
                        position: section.center(),
                        delta: ScrollDelta::Pixels(point(px(0.), px(-48.))),
                        ..Default::default()
                    });
                    draw(&mut visual);
                    let after = visual.debug_bounds(moving).unwrap();
                    eprintln!("{moving} before={before:?} after={after:?}");
                    assert_eq!(before.top() - after.top(), px(48.));
                    assert_eq!(visual.debug_bounds(fixed).unwrap(), other);
                    assert_eq!(visual.debug_bounds("conversation-tool-detail-card").unwrap(), card);
                    host.update(&mut cx, |view, _, _| {
                        let now = view.list.logical_scroll_top();
                        assert_eq!(now.item_ix, outer.item_ix);
                        assert_eq!(now.offset_in_item, outer.offset_in_item);
                    }).unwrap();
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn standalone_output_scroll_does_not_move_messages() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(520.), px(600.)));
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("output", "session", 5), cx);
            let mut saved = page("output", 0, 24, false);
            saved.rows[12].kind = HistoryItemKind::ToolResult;
            saved.rows[12].payload = json!({"content":"line\n".repeat(100)});
            deliver(view, saved, cx);
            view.replay.expanded.insert("saved:12".into());
            view.follow_tail = false;
            view.list.scroll_to(ListOffset { item_ix: 12, offset_in_item: px(0.) });
        }).unwrap();
        for _ in 0..2 {
            visual.update(|window, cx| window.draw(cx).clear());
        }
        assert!(visual.debug_bounds("conversation-tool-IN").is_none());
        let section = visual.debug_bounds("conversation-tool-OUT").unwrap();
        let text = visual.debug_bounds("conversation-tool-OUT-text").unwrap();
        for delta in [-48., 48.] {
            visual.simulate_event(ScrollWheelEvent {
                position: section.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(delta))),
                ..Default::default()
            });
            visual.update(|window, cx| window.draw(cx).clear());
            let moved = visual.debug_bounds("conversation-tool-OUT-text").unwrap();
            eprintln!("standalone section={section:?} delta={delta} text={moved:?}");
            assert_eq!(visual.debug_bounds("conversation-tool-OUT").unwrap(), section);
            assert_eq!(moved.top(), text.top() + px(delta.min(0.)));
        }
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
            let mut older = page("groups", 0, 2, true);
            older.rows[0].kind = HistoryItemKind::ToolResult;
            older.rows[0].payload = json!({
                "name": "bash",
                "input": {"command": "exit 1"},
                "is_error": true,
            });
            older.rows[1].kind = HistoryItemKind::ToolResult;
            older.rows[1].payload = json!({
                "name": "read",
                "input": {"file_path": "manifest.toml"},
                "is_error": false,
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
    fn resumed_dsh_replaces_old_and_live_rows_without_a_spurious_gap() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("before", "session", 5), cx);
            deliver(view, page("before", 0, 1, false), cx);
            view.apply(live(1, "first-live", "实时"), cx);
            view.bind_history(binding("resumed", "session", 6), cx);
            deliver(view, page("resumed", 0, 2, false), cx);
            view.bind_history(binding("before", "session", 5), cx);
            assert!(!view.replay.gap && view.replay.pending.is_none());
            assert_eq!(view.row_count(), 2);
        }).unwrap();
    }

    #[::core::prelude::v1::test]
    fn resume_replaces_previous_turns_without_duplicating_live_rows() {
        for provider in [ProviderId::Codex, ProviderId::Claude, ProviderId::Antigravity] {
            let mut cx = TestAppContext::single();
            let host = cx.add_window(|_, cx| view(cx));
            host.update(&mut cx, |view, _, cx| {
                let snapshot_for = |snapshot, generation| ReplayBinding {
                    provider, ..binding(snapshot, "session", generation)
                };
                view.bind_history(snapshot_for("first", 5), cx);
                deliver(view, page("first", 0, 2, false), cx);
                view.bind_history(snapshot_for("second", 7), cx);
                assert!(view.replay.pending.is_some());
                deliver(view, page("second", 0, 4, false), cx);
                assert_eq!(view.row_count(), 4);
                view.bind_history(snapshot_for("second", 7), cx);
                assert!(view.replay.pending.is_none());
                view.bind_history(snapshot_for("first", 5), cx);
                assert_eq!(view.row_count(), 4, "a stale binding must not replace a newer page");
                let mut ready = live(1, "", "");
                ready.meta.provider = provider;
                ready.meta.generation = 8;
                ready.event = ConversationEvent::Ready;
                view.apply(ready, cx);
                assert!(view.replay.binding.is_none());
                assert_eq!(view.row_count(), 0);
            }).unwrap();
        }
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

    #[::core::prelude::v1::test]
    fn replay_assistant_table_does_not_overlap_following_paragraph_across_widths() {
        let reply_md = "已实现 `GET /api/tasks`、优先级筛选、逐项 `riskLevel` 分级及安全实时请求日志。\n\n- **测试全绿**：3 项原统计测试、15 个分级边界用例、14 次回环 HTTP 请求，以及数据不变性检查全部通过。测试监听已关闭。\n- **风险分布**：`high` 1 条、`medium` 1 条、`low` 4 条、`null` 0 条。活动逾期仍为 9 小时。\n- **启动命令**：`node src/server.js`，默认监听 `127.0.0.1:4100`，支持 `PORT` 环境变量。\n\n本次仅改动四个白名单文件：\n\n| 文件 | 改动 |\n|---|---|\n| `src/server.js` | 新增任务路由与请求日志 |\n| `src/risk.js` | 新增风险分级模块 |\n| `test.js` | 增补测试，保留原断言 |\n| `docs/02-API-CONTRACT.md` | 新增中文接口契约 |\n\n已核对 Git 差异及未跟踪文件，`git diff --check` 通过，阶段一成果完整保留，其他文件未改动。未提交、未安装依赖、未访问外网。";
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("table-snap", "session", 5), cx);
            let mut saved = page("table-snap", 0, 1, false);
            saved.rows[0].kind = HistoryItemKind::Assistant;
            saved.rows[0].payload = json!(reply_md);
            deliver(view, saved, cx);
        })
        .unwrap();

        let table_offset = reply_md.find("| 文件").expect("table offset");
        let after_offset = reply_md.find("已核对 Git").expect("after offset");
        let tb_sel: &'static str =
            Box::leak(format!("conversation-md-table-{table_offset}").into_boxed_str());
        let r4_sel: &'static str =
            Box::leak(format!("conversation-md-table-{table_offset}-r4").into_boxed_str());
        let pb_sel: &'static str =
            Box::leak(format!("conversation-md-block-{after_offset}").into_boxed_str());

        for w in [380.0_f32, 760.0_f32, 400.0_f32, 820.0_f32] {
            visual.simulate_resize(size(px(w), px(1200.)));
            visual.update(|window, cx| window.draw(cx).clear());
            let tb = visual.debug_bounds(tb_sel).expect("table bounds");
            let r4 = visual.debug_bounds(r4_sel).expect("r4 bounds");
            let pb = visual.debug_bounds(pb_sel).expect("after bounds");
            assert!(
                (tb.size.width - pb.size.width).abs() <= px(1.0),
                "replay width={w}: table width {:?} != paragraph width {:?}",
                tb.size.width,
                pb.size.width
            );
            assert!(
                r4.bottom() <= tb.bottom() + px(1.0) && tb.bottom() <= pb.top() + px(0.5),
                "replay width={w}: r4={r4:?} table={tb:?} overlapped after={pb:?}",
            );
        }
    }

    #[::core::prelude::v1::test]
    fn truncated_backfill_still_collapses_claude_tool_runs_and_preserves_summaries() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(520.), px(520.)));

        host.update(&mut cx, |view, _, cx| {
            view.bind_history(
                ReplayBinding {
                    provider: ProviderId::Claude,
                    ..binding("claude-heavy", "session", 5)
                },
                cx,
            );
            let mut heavy = page("claude-heavy", 10, 41, true);
            heavy.gap = Some(HistoryGapKind::TruncatedBackfill);
            for (idx, row) in heavy.rows[..30].iter_mut().enumerate() {
                row.kind = HistoryItemKind::ToolResult;
                let (name, summary) = match idx % 3 {
                    0 => ("Read", "replay.rs"),
                    1 => ("Bash", "Run desktop tests"),
                    _ => ("Edit", "claude.rs"),
                };
                row.payload = json!({
                    "name": name,
                    "matchedCall": true,
                    "status": "Succeeded",
                    "summary": summary,
                });
            }
            heavy.rows[30].kind = HistoryItemKind::Assistant;
            heavy.rows[30].payload = json!("已完成全部修复并验证通过。");
            deliver(view, heavy, cx);

            // 1 header + 1 collapsed turn fold + 1 assistant reply = 3 rows.
            assert_eq!(view.row_count(), 3);
            assert!(matches!(
                view.replay.entries.rows.front(),
                Some(ReplayRow::TurnFold { collapsed_slices, .. })
                    if collapsed_slices.len() == 1
                        && matches!(
                            collapsed_slices[0].rows.as_slice(),
                            [ReplayRow::Group { group, .. }] if group.members.len() == 30
                        )
            ));
        })
        .unwrap();

        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-history-turn-fold-head-saved:10")
                .is_some(),
            "30 consecutive Claude tools before an assistant reply fold under a turn-fold header"
        );
        assert!(
            visual
                .debug_bounds("conversation-history-tool-saved:10")
                .is_none(),
            "member tools must stay folded by default"
        );

        // Layer 1: clicking the TurnFold header reveals the collapsed inner ProcessGroup inline.
        let fold_head = visual
            .debug_bounds("conversation-history-turn-fold-head-saved:10")
            .unwrap();
        visual.simulate_click(fold_head.center(), Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());
        let group_head = visual
            .debug_bounds("conversation-history-process-head-saved:10")
            .expect("expanding turn fold reveals the inner collapsed tool group");
        assert!(
            visual
                .debug_bounds("conversation-history-tool-saved:10")
                .is_none(),
            "inner tool group starts collapsed until clicked"
        );

        // Layer 2: clicking the inner ProcessGroup header expands the 30 member tool rows.
        visual.simulate_click(group_head.center(), Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-history-tool-saved:10")
                .is_some(),
            "clicking the inner tool group header expands member tool rows"
        );
    }

    #[::core::prelude::v1::test]
    fn scrolling_near_top_autoloads_earlier_history_without_jumping_anchor_or_looping_on_error() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(300.)));

        host.update(&mut cx, |view, _, cx| {
            view.bind_history(binding("auto", "session", 5), cx);
            deliver(view, page("auto", 20, 40, true), cx);
            // Initial mount follows tail and must not eagerly trigger earlier pages.
            assert!(view.follow_tail);
            assert!(view.replay.pending.is_none());
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());

        // Scroll partway upward (still far from top): must NOT prematurely trigger.
        let scroll_up = |visual: &mut VisualTestContext, dy: f32| {
            visual.simulate_event(ScrollWheelEvent {
                position: point(px(160.), px(140.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                ..Default::default()
            });
            visual.update(|window, cx| window.draw(cx).clear());
        };
        scroll_up(&mut visual, 260.0);
        host.update(&mut cx, |view, _, _| {
            assert!(!view.follow_tail);
            assert!(
                view.list.logical_scroll_top().item_ix > view.replay.header_len() + AUTOLOAD_TOP_ROWS,
                "mid-list scroll should still be away from top"
            );
            assert!(
                view.replay.pending.is_none(),
                "mid-list scroll must not trigger earlier history prematurely"
            );
        })
        .unwrap();

        // Keep scrolling upward until near the top: must auto-trigger Before(earlier).
        for _ in 0..12 {
            let triggered = host
                .update(&mut cx, |view, _, _| view.replay.pending.is_some())
                .unwrap();
            if triggered {
                break;
            }
            scroll_up(&mut visual, 420.0);
        }

        host.update(&mut cx, |view, _, cx| {
            assert!(!view.follow_tail);
            let pending = view
                .replay
                .pending
                .clone()
                .expect("scrolling near top must auto-trigger earlier history fetch");
            assert!(matches!(pending.position, ReplayPosition::Before(_)));

            let anchor = view.scroll_anchor.clone().expect("scroll anchor recorded");
            deliver(view, page("auto", 10, 20, true), cx);
            assert!(view.replay.pending.is_none());
            assert_eq!(view.replay.entries.rows.len(), 30);
            assert_eq!(view.scroll_anchor.as_ref(), Some(&anchor));
            assert_eq!(
                view.list.logical_scroll_top().item_ix,
                view.anchor_index(&anchor).unwrap(),
                "prepending earlier rows must keep viewport anchored on the same row"
            );
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());

        // Scroll to the new top -> auto-triggers again; if it fails, further scrolls must NOT loop.
        for _ in 0..12 {
            let triggered = host
                .update(&mut cx, |view, _, _| view.replay.pending.is_some())
                .unwrap();
            if triggered {
                break;
            }
            scroll_up(&mut visual, 420.0);
        }

        host.update(&mut cx, |view, _, cx| {
            let pending = view
                .replay
                .pending
                .clone()
                .expect("second scroll to top auto-triggers next earlier page");
            view.handle_runtime_update(
                ConversationUpdate::HistoryResult {
                    request: pending,
                    result: HistoryResult::Failed(HistoryGapKind::UnreadableTranscript),
                },
                cx,
            );
            assert!(view.replay.retry.is_some());
            assert!(view.replay.pending.is_none());
        })
        .unwrap();

        scroll_up(&mut visual, 400.0);
        host.update(&mut cx, |view, _, _| {
            assert!(
                view.replay.pending.is_none(),
                "must not auto-loop when retry is already pending manual action"
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn upward_wheel_autoloads_earlier_page_even_when_folded_turn_is_shorter_than_viewport() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(640.), px(720.)));

        host.update(&mut cx, |view, _, cx| {
            view.bind_history(
                ReplayBinding {
                    provider: ProviderId::Codex,
                    ..binding("short-folded", "session", 5)
                },
                cx,
            );
            // 95 tool rows + 1 short reply collapse into 2 short rows (<120px inside 720px viewport).
            let mut latest_page = page("short-folded", 100, 196, true);
            for row in &mut latest_page.rows[..95] {
                row.kind = HistoryItemKind::ToolResult;
                row.payload = json!({
                    "name": "commandExecution",
                    "turnIndex": 2,
                    "status": "Succeeded",
                    "content": "成功",
                });
            }
            latest_page.rows[95].kind = HistoryItemKind::Assistant;
            latest_page.rows[95].payload = json!("全部验证通过。");
            deliver(view, latest_page, cx);

            assert_eq!(view.row_count(), 3);
            assert!(view.follow_tail);
            assert!(view.replay.pending.is_none());
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());

        // Scroll upward once: even though content does not overflow the 720px viewport,
        // upward wheel must disengage follow_tail and autoload Before(earlier).
        visual.simulate_event(ScrollWheelEvent {
            position: point(px(240.), px(200.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(120.))),
            ..Default::default()
        });
        visual.update(|window, cx| window.draw(cx).clear());

        host.update(&mut cx, |view, _, cx| {
            assert!(!view.follow_tail);
            let pending = view
                .replay
                .pending
                .clone()
                .expect("upward wheel on short folded viewport must autoload earlier history");
            assert!(matches!(pending.position, ReplayPosition::Before(_)));

            let mut older = page("short-folded", 98, 100, false);
            older.rows[0].kind = HistoryItemKind::User;
            older.rows[0].payload = json!("更早的一轮提问");
            older.rows[1].kind = HistoryItemKind::Assistant;
            older.rows[1].payload = json!("更早的一轮答复");
            deliver(view, older, cx);
            assert_eq!(view.replay.entries.rows.len(), 4);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn settled_turn_folds_interim_notes_and_tools_with_hybrid_summary_and_localized_gap() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(740.), px(640.)));

        host.update(&mut cx, |view, _, cx| {
            view.enable_branch_actions_for_test(ProviderId::Claude);
            view.bind_history(
                ReplayBinding {
                    provider: ProviderId::Claude,
                    ..binding("hybrid-fold", "session", 5)
                },
                cx,
            );
            let mut rows = Vec::new();
            rows.push(HistoryRow {
                id: "u1".into(),
                kind: HistoryItemKind::User,
                payload: json!("核对菜单文案与环境变量是否一致，顺便跑一下基线测试"),
                timestamp_ms: Some(1_000_000),
            });
            rows.push(HistoryRow {
                id: "a-interim-1".into(),
                kind: HistoryItemKind::Assistant,
                payload: json!("启动环境已就绪，开始检查本轮改动范围。"),
                timestamp_ms: Some(1_001_000),
            });
            for idx in 0..11 {
                let payload = if idx == 6 {
                    // Metadata-only unmatched result: must count in turn work and omit fake chevron.
                    json!({"status": "Succeeded", "seamChecked": true})
                } else if idx == 8 {
                    json!({
                        "name": "Bash",
                        "matchedCall": true,
                        "status": "Failed",
                        "summary": "补齐终端库后再次复跑基线测试",
                        "seamChecked": true,
                    })
                } else {
                    json!({
                        "name": "Bash",
                        "matchedCall": true,
                        "status": "Succeeded",
                        "summary": format!("执行检查步骤 {idx}"),
                        "seamChecked": true,
                    })
                };
                rows.push(HistoryRow {
                    id: format!("tool-batch-{idx}"),
                    kind: HistoryItemKind::ToolResult,
                    payload,
                    timestamp_ms: Some(1_002_000 + idx as u64 * 1_000),
                });
            }
            rows.push(HistoryRow {
                id: "a-interim-2".into(),
                kind: HistoryItemKind::Assistant,
                payload: json!("基线也复现了同一个缓存测试失败，说明它是仓库里既有的问题，不是这次菜单改动引入的。继续核对菜单实现。"),
                timestamp_ms: Some(1_015_000),
            });
            rows.push(HistoryRow {
                id: "tool-final".into(),
                kind: HistoryItemKind::ToolResult,
                payload: json!({
                    "name": "Bash",
                    "matchedCall": true,
                    "status": "Succeeded",
                    "summary": "查看更新后的启动配置断言",
                    "seamChecked": true,
                }),
                timestamp_ms: Some(1_017_000),
            });
            rows.push(HistoryRow {
                id: "a-final".into(),
                kind: HistoryItemKind::Assistant,
                payload: json!("已核对完毕，菜单文案与启动配置完全一致，基线缓存失败确认为既有待修项。"),
                timestamp_ms: Some(1_018_000),
            });

            deliver(
                view,
                ReplayPage {
                    snapshot: "hybrid-fold".into(),
                    final_reply: Some("a-final".into()),
                    rows,
                    images: vec![],
                    earlier: None,
                    later: None,
                    oldest: None,
                    // Earlier oversized record outside this turn must not break verified grouping.
                    gap: Some(HistoryGapKind::OversizedRecord),
                },
                cx,
            );

            // 1 gap header + 1 user + 1 turn fold + 1 final assistant = 4 rows when collapsed.
            assert_eq!(view.row_count(), 4);
            assert_eq!(
                view.replay
                    .entries
                    .rows
                    .iter()
                    .filter(|r| r.carries_turn_action_bar())
                    .count(),
                1,
                "only the closing reply may carry an assistant action bar"
            );
            let Some(ReplayRow::TurnFold {
                stats,
                collapsed_slices,
                ..
            }) = view.replay.entries.rows.get(1)
            else {
                panic!("expected TurnFold row after user prompt");
            };
            assert_eq!(stats.duration_ms, Some(18_000));
            assert!(!stats.interrupted);
            assert_eq!(collapsed_slices.len(), 1);
            // Expected inner two-layer structure:
            // [0] Plain(a-interim-1)
            // [1] Group(tool-batch-0..=10: 11 consecutive tools)
            // [2] Plain(a-interim-2)
            // [3] Plain(tool-final: single unwrapped tool)
            assert_eq!(collapsed_slices[0].rows.len(), 4);
            assert!(matches!(&collapsed_slices[0].rows[0], ReplayRow::Plain(r) if r.id == "a-interim-1"));
            assert!(matches!(&collapsed_slices[0].rows[1], ReplayRow::Group { group, .. } if group.members.len() == 11));
            assert!(matches!(&collapsed_slices[0].rows[2], ReplayRow::Plain(r) if r.id == "a-interim-2"));
            assert!(matches!(&collapsed_slices[0].rows[3], ReplayRow::Plain(r) if r.id == "tool-final"));
        })
        .unwrap();

        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-turn-fold-label:已工作 18s")
                .is_some(),
            "turn fold header must display clean Worked-for duration without tool/interim counts"
        );
        assert!(
            visual.debug_bounds("message-branch").is_some(),
            "closing reply must expose branch button"
        );

        let head = visual
            .debug_bounds("conversation-history-turn-fold-head-a-interim-1")
            .expect("turn fold header");
        visual.simulate_click(head.center(), Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());

        // Expanded TurnFold splices the 4 inner rows directly into the main virtualized list
        // (1 gap header + 1 user + 1 turn fold + 4 inner rows + 1 final assistant = 8 rows),
        // with commentary rendered as normal assistant prose (not grey folded-note quotes),
        // consecutive tool bursts collapsed into a ProcessGroup, and lone tools flat!
        host.update(&mut cx, |view, _, _| {
            assert_eq!(view.row_count(), 8);
            assert_eq!(
                view.replay
                    .entries
                    .rows
                    .iter()
                    .filter(|r| r.carries_turn_action_bar())
                    .count(),
                1,
                "expanded interim commentary must carry no action bar"
            );
        })
        .unwrap();
        let group1 = visual
            .debug_bounds("conversation-history-process-head-tool-batch-0")
            .expect("consecutive tool burst must render as a collapsed process group");
        assert!(
            visual
                .debug_bounds("conversation-history-tool-tool-final")
                .is_some(),
            "single tool between commentary and final reply must render flat without a group wrapper"
        );

        // Clicking the first inner ProcessGroup reveals the unmatched metadata-only result row.
        visual.simulate_click(group1.center(), Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-history-tool-tool-batch-6")
                .is_some(),
            "unmatched metadata-only result row renders inside expanded inner tool group"
        );
        assert!(
            visual
                .debug_bounds("conversation-history-details-tool-batch-6")
                .is_none(),
            "metadata-only unmatched result must not render a fake disclosure chevron"
        );
    }

    #[::core::prelude::v1::test]
    fn substantive_mid_turn_reply_stays_visible_and_trailing_tool_relocates_turn_tail_bar() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(740.), px(640.)));

        host.update(&mut cx, |view, _, cx| {
            view.enable_branch_actions_for_test(ProviderId::Claude);
            view.bind_history(
                ReplayBinding {
                    provider: ProviderId::Claude,
                    ..binding("trailing-tool", "session", 5)
                },
                cx,
            );
            let rows = vec![
                HistoryRow {
                    id: "u2".into(),
                    kind: HistoryItemKind::User,
                    payload: json!("把核对结论补进说明并跑门禁确认"),
                    timestamp_ms: Some(2_000_000),
                },
                HistoryRow {
                    id: "a2-deliverable".into(),
                    kind: HistoryItemKind::Assistant,
                    payload: json!(
                        "## 核对结论\n\n- 菜单显示与环境变量完全一致\n- 契约单测 4/4 通过"
                    ),
                    timestamp_ms: Some(2_006_000),
                },
                HistoryRow {
                    id: "t2-trailing".into(),
                    kind: HistoryItemKind::ToolResult,
                    payload: json!({
                        "name": "Bash",
                        "matchedCall": true,
                        "status": "Succeeded",
                        "summary": "执行标识符门禁扫描",
                    }),
                    timestamp_ms: Some(2_008_000),
                },
            ];
            deliver(
                view,
                ReplayPage {
                    snapshot: "trailing-tool".into(),
                    final_reply: None,
                    rows,
                    images: vec![],
                    earlier: None,
                    later: None,
                    oldest: None,
                    gap: None,
                },
                cx,
            );

            // 1 user + 1 visible substantive assistant + 1 unwrapped trailing tool + 1 turn-tail bar = 4 rows.
            assert_eq!(view.row_count(), 4);
            assert!(matches!(
                view.replay.entries.rows.get(2),
                Some(ReplayRow::Plain(row)) if row.id == "t2-trailing"
            ));
            assert!(matches!(
                view.replay.entries.rows.get(3),
                Some(ReplayRow::TurnTail(_))
            ));
        })
        .unwrap();

        visual.update(|window, cx| window.draw(cx).clear());
        let tool_bounds = visual
            .debug_bounds("conversation-history-tool-t2-trailing")
            .expect("single trailing tool must render unwrapped");
        assert!(
            visual
                .debug_bounds("conversation-history-process-head-t2-trailing")
                .is_none(),
            "single trailing tool must not be wrapped in a 1-tool process group"
        );
        let tail_bounds = visual
            .debug_bounds("conversation-history-turn-tail-a2-deliverable")
            .expect("relocated turn-tail action bar");
        assert!(
            tail_bounds.top() >= tool_bounds.bottom(),
            "turn-tail action bar must sit below trailing tool: tool={tool_bounds:?} tail={tail_bounds:?}"
        );
        assert!(
            visual.debug_bounds("message-branch-unavailable").is_some(),
            "non-clean turn tail ending on trailing tool must mark branch unavailable"
        );
    }

    #[::core::prelude::v1::test]
    fn live_turn_hides_actions_while_running_and_folds_with_single_tail_bar_on_settlement() {
        use matou_native_runtime::conversation::{MessageRole, TurnEndReason};

        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(740.), px(600.)));

        let mk = |sequence: u64, event: ConversationEvent| EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Dsh,
                card_id: "card".into(),
                session_id: "session".into(),
                generation: 5,
                sequence,
            },
            event,
        };

        host.update(&mut cx, |view, _, cx| {
            view.enable_branch_actions_for_test(ProviderId::Dsh);
            view.apply(
                mk(
                    1,
                    ConversationEvent::TurnStarted {
                        turn_id: "t-live".into(),
                    },
                ),
                cx,
            );
            view.apply(
                mk(
                    2,
                    ConversationEvent::MessageDone {
                        turn_id: "t-live".into(),
                        item_id: "interim".into(),
                        role: MessageRole::Assistant,
                        text: "先检查两个配置项。".into(),
                    },
                ),
                cx,
            );
            view.apply(
                mk(
                    3,
                    ConversationEvent::ToolStarted {
                        tool_id: "c1".into(),
                        item_id: "c1".into(),
                        name: "read".into(),
                        input: json!({"file_path": "a.toml"}),
                        activity: None,
                    },
                ),
                cx,
            );
            view.apply(
                mk(
                    4,
                    ConversationEvent::ToolEnded {
                        tool_id: "c1".into(),
                        status: ToolStatus::Succeeded,
                        output: Some(json!("ok")),
                    },
                ),
                cx,
            );
            view.apply(
                mk(
                    5,
                    ConversationEvent::ToolStarted {
                        tool_id: "c2".into(),
                        item_id: "c2".into(),
                        name: "bash".into(),
                        input: json!({"command": "cargo check"}),
                        activity: None,
                    },
                ),
                cx,
            );
            view.apply(
                mk(
                    6,
                    ConversationEvent::ToolEnded {
                        tool_id: "c2".into(),
                        status: ToolStatus::Succeeded,
                        output: Some(json!("ok")),
                    },
                ),
                cx,
            );
            view.apply(
                mk(
                    7,
                    ConversationEvent::MessageDone {
                        turn_id: "t-live".into(),
                        item_id: "closing".into(),
                        role: MessageRole::Assistant,
                        text: "配置检查与编译验证均已通过。".into(),
                    },
                ),
                cx,
            );
        })
        .unwrap();

        visual.update(|window, cx| window.draw(cx).clear());
        // While running: interim text is open, and NO assistant action bar is painted.
        assert!(visual.debug_bounds("conversation-assistant-2").is_some());
        assert!(visual.debug_bounds("conversation-message-copy").is_none());
        assert!(visual.debug_bounds("message-branch").is_none());

        // Settle the turn.
        host.update(&mut cx, |view, _, cx| {
            view.apply(
                mk(
                    8,
                    ConversationEvent::TurnEnded {
                        turn_id: "t-live".into(),
                        reason: TurnEndReason::Completed,
                        detail: None,
                    },
                ),
                cx,
            );
            // Folded process row + closing assistant row = 2 live rows.
            assert_eq!(view.row_count(), 2);
        })
        .unwrap();

        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-turn-fold-label:已工作")
                .is_some(),
            "settled live turn must fold interim note + tools under clean Worked header"
        );
        host.update(&mut cx, |view, _, _| {
            assert!(
                !view
                    .live_rows
                    .rows
                    .iter()
                    .any(|row| matches!(
                        row,
                        super::process_group_view::LiveRow::Item(id) if id.native_id == "interim"
                    )),
                "settled live turn must remove interim commentary from top-level live rows while collapsed"
            );
        })
        .unwrap();
        let fold_row = visual
            .debug_bounds("conversation-turn-fold-head-2-row")
            .expect("settled turn fold row");
        let closing_collapsed = visual
            .debug_bounds("conversation-assistant-7")
            .expect("closing assistant row");
        assert_eq!(
            closing_collapsed.top() - fold_row.bottom(),
            px(12.),
            "closing reply must sit directly below the collapsed turn fold header"
        );
        assert!(visual.debug_bounds("conversation-message-copy").is_some());
        assert!(visual.debug_bounds("message-branch").is_some());

        // Expanding the settled live TurnFold restores interim commentary inline
        // as a normal assistant message alongside the collapsed inner ProcessGroup.
        let fold_head = visual
            .debug_bounds("conversation-turn-fold-head-2")
            .expect("live turn fold header");
        visual.simulate_click(fold_head.center(), Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());
        let interim = visual
            .debug_bounds("conversation-assistant-2")
            .expect("expanded interim commentary");
        let inner_group = visual
            .debug_bounds("conversation-process-head-3")
            .expect("expanded inner process group");
        let closing_expanded = visual
            .debug_bounds("conversation-assistant-7")
            .expect("closing assistant row after expand");
        assert!(
            interim.top() > fold_row.bottom()
                && inner_group.top() > interim.bottom()
                && closing_expanded.top() > inner_group.bottom()
        );
    }

    #[::core::prelude::v1::test]
    fn cross_page_codex_turn_with_mid_turn_steers_stitches_into_single_folds_with_full_duration() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| view(cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(640.), px(720.)));

        let codex_binding = ReplayBinding {
            snapshot: "codex-snap".into(),
            provider: ProviderId::Codex,
            session_id: "codex-session".into(),
            generation: 1,
            read_on_mount: true,
        };

        // Page 1 (newest slice of Turn 21): cuts right inside Steer #1's work segment!
        // Contains items 110..579: commentary + tools -> compaction -> Steer #2 -> work -> final_answer.
        host.update(&mut cx, |view, _, cx| {
            view.bind_history(codex_binding.clone(), cx);
            deliver(
                view,
                ReplayPage {
                    snapshot: "codex-snap".into(),
                    rows: vec![
                        HistoryRow {
                            id: "resume:21:110:commentary".into(),
                            kind: HistoryItemKind::Assistant,
                            payload: json!("正在核验中间草稿状态。"),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:131".into(),
                            kind: HistoryItemKind::ToolResult,
                            payload: json!({"name": "commandExecution", "turnIndex": 21, "status": "Succeeded"}),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:139".into(),
                            kind: HistoryItemKind::Compaction,
                            payload: json!("对话已压缩"),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:140".into(),
                            kind: HistoryItemKind::User,
                            payload: json!("不止如此 验收的时候还有设置里各档位的切换"),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:200".into(),
                            kind: HistoryItemKind::ToolResult,
                            payload: json!({"name": "mcpToolCall", "turnIndex": 21, "status": "Succeeded"}),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:579:final".into(),
                            kind: HistoryItemKind::Assistant,
                            payload: json!("已完成开发并通过三轮独立审查。"),
                            timestamp_ms: Some(1_797_407_134_000 + 3_157_295),
                        },
                    ],
                    images: Vec::new(),
                    final_reply: Some("resume:21:579:final".into()),
                    earlier: Some(cursor("codex-snap", 110)),
                    later: None,
                    oldest: None,
                    gap: None,
                },
                cx,
            );
        })
        .unwrap();

        // Page 2 (older slice of Turn 21): brings Opening Prompt (with startedAt), pre-steer commentary + tools,
        // Steer #1, and earlier tools of Steer #1's segment (items 0..109) across the page seam!
        host.update(&mut cx, |view, _, cx| {
            let earlier = view.replay.earlier.clone().unwrap();
            view.request_timeline_history(ReplayPosition::Before(earlier), cx);
            deliver(
                view,
                ReplayPage {
                    snapshot: "codex-snap".into(),
                    rows: vec![
                        HistoryRow {
                            id: "resume:21:0".into(),
                            kind: HistoryItemKind::User,
                            payload: json!("按这个方案开发 完成后交给反重力审查"),
                            timestamp_ms: Some(1_797_407_134_000),
                        },
                        HistoryRow {
                            id: "resume:21:81:commentary".into(),
                            kind: HistoryItemKind::Assistant,
                            payload: json!("我会用连续切换检查是否还有中间画面漏出来。"),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:82".into(),
                            kind: HistoryItemKind::ToolResult,
                            payload: json!({"name": "commandExecution", "turnIndex": 21, "status": "Succeeded"}),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:87".into(),
                            kind: HistoryItemKind::User,
                            payload: json!("完成后 让反重力模拟真实用户进行试用"),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:89:commentary".into(),
                            kind: HistoryItemKind::Assistant,
                            payload: json!("收到，会在开发完成后启动真实用户试用。"),
                            timestamp_ms: None,
                        },
                        HistoryRow {
                            id: "resume:21:90".into(),
                            kind: HistoryItemKind::ToolResult,
                            payload: json!({"name": "commandExecution", "turnIndex": 21, "status": "Succeeded"}),
                            timestamp_ms: None,
                        },
                    ],
                    images: Vec::new(),
                    final_reply: None,
                    earlier: None,
                    later: None,
                    oldest: None,
                    gap: None,
                },
                cx,
            );

            // Verify stitched replay rows:
            // [0] resume:21:0 (Opening user)
            // [1] TurnFold ("已工作 52m 37s", duration_ms = 3_157_295, continued = false)
            // [2] resume:21:87 (Steer #1)
            // [3] SINGLE TurnFold ("继续工作", continued = true) — NO duplicate back-to-back TurnFolds across the page seam!
            // [4] resume:21:139 (Compaction)
            // [5] resume:21:140 (Steer #2)
            // [6] SINGLE TurnFold ("继续工作", continued = true)
            // [7] resume:21:579:final (Closing answer with action bar)
            assert_eq!(view.replay.entries.rows.len(), 8);
            assert!(matches!(
                &view.replay.entries.rows[1],
                ReplayRow::TurnFold { stats, .. }
                    if stats.duration_ms == Some(3_157_295) && !stats.continued
            ));
            assert!(matches!(
                &view.replay.entries.rows[3],
                ReplayRow::TurnFold { stats, .. } if stats.continued
            ));
            assert!(matches!(
                &view.replay.entries.rows[6],
                ReplayRow::TurnFold { stats, .. } if stats.continued
            ));
        })
        .unwrap();

        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual
                .debug_bounds("conversation-turn-fold-label:已工作 52m 37s")
                .is_some(),
            "stitched cross-page turn must compute full 52m 37s duration on top fold"
        );
        assert!(
            visual
                .debug_bounds("conversation-turn-fold-label:继续工作")
                .is_some(),
            "post-steer work must render under clean Continued fold header"
        );
    }
}
