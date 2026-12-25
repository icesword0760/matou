use std::collections::HashSet;

use matou_native_runtime::conversation::{
    AssistantMessagePhase, ProcessGroupStatus, ProviderId,
    history::{HistoryItemKind, HistoryRow},
};

use super::{
    process_group::{GroupActivity, historical_category},
    turn_fold::{
        ActionBarMeta, TurnFoldReplyEntry, TurnFoldStats, bounded_turn_duration,
        is_error_reply_text, select_retained_turn_fold_assistant_ids, sum_turn_span_durations,
    },
};

pub(super) enum HistoryEntry {
    Row(HistoryRow),
    Group(HistoryProcessGroup),
}

pub(super) struct HistoryProcessGroup {
    pub(super) members: Vec<HistoryRow>,
    pub(super) activity: GroupActivity,
    pub(super) status: ProcessGroupStatus,
}

pub(super) enum TimelineFoldMember {
    Row(HistoryRow),
    Group(HistoryProcessGroup),
}

pub(super) struct TimelineTurnFoldSlice {
    pub(super) after_visible_id: Option<String>,
    pub(super) members: Vec<TimelineFoldMember>,
}

pub(super) struct TimelineTurnFold {
    pub(super) anchor_row: HistoryRow,
    pub(super) stats: TurnFoldStats,
    pub(super) slices: Vec<TimelineTurnFoldSlice>,
}

impl TimelineTurnFold {
    pub(super) fn raw_rows(&self) -> impl Iterator<Item = &HistoryRow> {
        self.slices.iter().flat_map(|slice| {
            slice.members.iter().flat_map(|member| match member {
                TimelineFoldMember::Row(row) => std::slice::from_ref(row).iter(),
                TimelineFoldMember::Group(group) => group.members.iter(),
            })
        })
    }
}

pub(super) struct TimelineTurnTail {
    pub(super) synthetic_row: HistoryRow,
    pub(super) closing_assistant_id: String,
    pub(super) copy_text: String,
    pub(super) timestamp_ms: Option<u64>,
    pub(super) meta: ActionBarMeta,
}

pub(super) enum TimelineEntry {
    Row {
        row: HistoryRow,
        action_bar: Option<ActionBarMeta>,
    },
    Group(HistoryProcessGroup),
    TurnFold(TimelineTurnFold),
    TurnTail(TimelineTurnTail),
}

pub(super) fn blank_assistant(row: &HistoryRow) -> bool {
    row.kind == HistoryItemKind::Assistant
        && row
            .payload
            .as_str()
            .is_some_and(|text| text.trim().is_empty())
}

/// Project one page. A missing row stands for a previously loaded record and
/// ends the run, just like the seam between two pages.
pub(super) fn project_page(
    provider: ProviderId,
    rows: impl IntoIterator<Item = Option<HistoryRow>>,
) -> Vec<HistoryEntry> {
    let mut entries = Vec::new();
    let mut run: Vec<HistoryRow> = Vec::new();
    for row in rows {
        let Some(row) = row else {
            append_run(provider, &mut run, &mut entries);
            continue;
        };
        if blank_assistant(&row) {
            continue;
        }
        if matches!(
            row.kind,
            HistoryItemKind::ToolUse | HistoryItemKind::ToolResult
        ) && row.payload.get("taskId").is_none()
        {
            if provider == ProviderId::Codex && run.last().is_some_and(|last|
                row.payload["turnIndex"].is_null() || last.payload["turnIndex"] != row.payload["turnIndex"])
            {
                append_run(provider, &mut run, &mut entries);
            }
            run.push(row);
        } else {
            append_run(provider, &mut run, &mut entries);
            entries.push(HistoryEntry::Row(row));
        }
    }
    append_run(provider, &mut run, &mut entries);
    entries
}

fn append_run(provider: ProviderId, run: &mut Vec<HistoryRow>, entries: &mut Vec<HistoryEntry>) {
    let calls: Vec<_> = run
        .iter()
        .filter(|row| row.kind == HistoryItemKind::ToolUse || combined_call(provider, row))
        .collect();
    if calls.is_empty() || (provider == ProviderId::Claude && run.len() == 1
        && run[0].payload["matchedCall"] == true)
    {
        entries.extend(run.drain(..).map(HistoryEntry::Row));
        return;
    }
    let mut seen_calls = HashSet::new();
    let activity = GroupActivity::completed(
        calls
            .iter()
            .filter(|row| call_id(row).is_none_or(|id| seen_calls.insert(id)))
            .map(|row| {
                historical_category(
                    provider,
                    row.payload["name"].as_str().unwrap_or_default(),
                    &row.payload["input"],
                )
            }),
    );
    let status = group_status(provider, run, &calls);
    entries.push(HistoryEntry::Group(HistoryProcessGroup {
        members: std::mem::take(run),
        activity,
        status,
    }));
}

fn combined_call(provider: ProviderId, row: &HistoryRow) -> bool {
    // The DSH replay reader attaches input only when it finds the original call.
    row.kind == HistoryItemKind::ToolResult && match provider {
        ProviderId::Dsh => !row.payload["input"].is_null(),
        ProviderId::Codex => row.payload["turnIndex"].is_u64(),
        ProviderId::Claude => row.payload["matchedCall"] == true,
        _ => false,
    }
}

fn call_id(row: &HistoryRow) -> Option<&str> {
    let keys = if row.kind == HistoryItemKind::ToolUse {
        ["id", "toolCallId", "callId"]
    } else {
        ["tool_use_id", "toolCallId", "callId"]
    };
    keys.into_iter()
        .filter_map(|key| row.payload[key].as_str())
        .find(|id| !id.is_empty())
}

fn explicit_success(row: &HistoryRow) -> bool {
    row.payload["status"] == "Succeeded"
        || (row.kind == HistoryItemKind::ToolResult
            && row.payload["status"] != "Cancelled"
            && (row.payload["is_error"] == false || row.payload["isError"] == false))
}

fn group_status(
    provider: ProviderId,
    run: &[HistoryRow],
    calls: &[&HistoryRow],
) -> ProcessGroupStatus {
    if run.iter().any(|row| {
        row.payload["status"] == "Failed"
            || row.payload["is_error"] == true
            || row.payload["isError"] == true
    }) {
        return ProcessGroupStatus::Failed;
    }

    let mut confirmed = HashSet::new();
    let mut paired = HashSet::new();
    for row in run {
        if let Some(id) = call_id(row) {
            if explicit_success(row) {
                confirmed.insert(id);
            } else if row.kind == HistoryItemKind::ToolResult
                && row.payload["status"] != "Cancelled"
                && !combined_call(provider, row)
            {
                paired.insert(id);
            }
        }
    }
    let settled = calls.iter().all(|row| {
        row.payload["status"] != "Cancelled"
            && (explicit_success(row)
                || call_id(row).is_some_and(|id| {
                    confirmed.contains(id)
                        || (row.kind == HistoryItemKind::ToolUse && paired.contains(id))
                }))
    });
    if settled {
        ProcessGroupStatus::Completed
    } else {
        ProcessGroupStatus::Unknown
    }
}

fn is_timeline_tool(row: &HistoryRow) -> bool {
    matches!(row.kind, HistoryItemKind::ToolUse | HistoryItemKind::ToolResult)
        && row.payload.get("taskId").is_none()
}

fn assistant_plain_text(row: &HistoryRow) -> Option<&str> {
    (row.kind == HistoryItemKind::Assistant)
        .then(|| row.payload.as_str())
        .flatten()
}

fn is_error_assistant(row: &HistoryRow) -> bool {
    assistant_plain_text(row).is_some_and(is_error_reply_text)
}

fn is_explicit_turn_end_assistant(row: &HistoryRow) -> bool {
    row.kind == HistoryItemKind::Assistant
        && (row.id.ends_with(":end") || row.id.ends_with(":final"))
}

fn is_known_mid_turn_assistant(provider: ProviderId, row: &HistoryRow) -> bool {
    row.kind == HistoryItemKind::Assistant
        && match provider {
            ProviderId::Claude => row.id.starts_with("history:") && !row.id.ends_with(":end"),
            ProviderId::Codex => row.id.ends_with(":commentary"),
            ProviderId::Antigravity => row.id.ends_with(":mid"),
            _ => false,
        }
}

fn assistant_phase_and_delivery(
    provider: ProviderId,
    row: &HistoryRow,
) -> (Option<AssistantMessagePhase>, bool) {
    if provider != ProviderId::Codex || row.kind != HistoryItemKind::Assistant {
        return (None, false);
    }
    if row.id.ends_with(":async") {
        (None, true)
    } else if row.id.ends_with(":commentary") {
        (Some(AssistantMessagePhase::Commentary), false)
    } else if row.id.ends_with(":final") {
        (Some(AssistantMessagePhase::FinalAnswer), false)
    } else {
        (None, false)
    }
}

pub(super) struct ProjectedTimelineTurn {
    pub(super) raw_rows: Vec<Option<HistoryRow>>,
    pub(super) entries: Vec<TimelineEntry>,
}

pub(super) fn codex_turn_index_of_row(provider: ProviderId, row: &HistoryRow) -> Option<u64> {
    if provider != ProviderId::Codex {
        return None;
    }
    if let Some(idx) = row.payload["turnIndex"].as_u64() {
        return Some(idx);
    }
    row.id
        .strip_prefix("resume:")
        .and_then(|rest| rest.split(':').next())
        .and_then(|digits| digits.parse::<u64>().ok())
}

/// Project one page of the main card conversation timeline with turn-level
/// process folding, single-tool unwrapping, and turn-tail-only action bars.
pub(super) fn project_timeline_page(
    provider: ProviderId,
    rows: impl IntoIterator<Item = Option<HistoryRow>>,
) -> Vec<TimelineEntry> {
    project_timeline_page_with_tail(provider, rows, false, false)
}

pub(super) fn project_timeline_turns(
    provider: ProviderId,
    rows: impl IntoIterator<Item = Option<HistoryRow>>,
) -> Vec<ProjectedTimelineTurn> {
    project_timeline_turns_with_tail(provider, rows, false, false)
}

pub(super) fn project_timeline_page_with_tail(
    provider: ProviderId,
    rows: impl IntoIterator<Item = Option<HistoryRow>>,
    tail_continues_turn: bool,
    tail_newer_has_tools: bool,
) -> Vec<TimelineEntry> {
    project_timeline_turns_with_tail(provider, rows, tail_continues_turn, tail_newer_has_tools)
        .into_iter()
        .flat_map(|turn| turn.entries)
        .collect()
}

fn project_timeline_turns_with_tail(
    provider: ProviderId,
    rows: impl IntoIterator<Item = Option<HistoryRow>>,
    tail_continues_turn: bool,
    tail_newer_has_tools: bool,
) -> Vec<ProjectedTimelineTurn> {
    let mut turns_out: Vec<ProjectedTimelineTurn> = Vec::new();
    let mut current_raw: Vec<Option<HistoryRow>> = Vec::new();
    let mut current_entries: Vec<TimelineEntry> = Vec::new();
    let mut opening_user_ts: Option<u64> = None;
    let mut has_opening_user = false;
    let mut codex_turn: Option<u64> = None;
    let mut turn_items: Vec<HistoryRow> = Vec::new();

    let flush_turn = |opening_ts: &mut Option<u64>,
                      has_user: &mut bool,
                      codex_idx: &mut Option<u64>,
                      raw_buf: &mut Vec<Option<HistoryRow>>,
                      entry_buf: &mut Vec<TimelineEntry>,
                      items: &mut Vec<HistoryRow>,
                      cut_by_gap: bool,
                      continues_turn: bool,
                      after_has_tools: bool,
                      out: &mut Vec<ProjectedTimelineTurn>| {
        if !items.is_empty() {
            let body = std::mem::take(items);
            project_turn_body(
                provider,
                *opening_ts,
                *has_user,
                body,
                cut_by_gap,
                continues_turn,
                after_has_tools,
                entry_buf,
            );
        }
        if !raw_buf.is_empty() || !entry_buf.is_empty() {
            out.push(ProjectedTimelineTurn {
                raw_rows: std::mem::take(raw_buf),
                entries: std::mem::take(entry_buf),
            });
        }
        *opening_ts = None;
        *has_user = false;
        *codex_idx = None;
    };

    for maybe_row in rows {
        let Some(row) = maybe_row else {
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut current_raw,
                &mut current_entries,
                &mut turn_items,
                true,
                false,
                false,
                &mut turns_out,
            );
            turns_out.push(ProjectedTimelineTurn {
                raw_rows: vec![None],
                entries: Vec::new(),
            });
            continue;
        };
        if blank_assistant(&row) {
            continue;
        }
        let row_codex_turn = codex_turn_index_of_row(provider, &row);
        if matches!(
            row.kind,
            HistoryItemKind::Compaction | HistoryItemKind::CompactionSummary
        ) {
            let same_codex_turn = codex_turn.is_some() && row_codex_turn == codex_turn;
            let mid_turn_compaction = (!turn_items.is_empty() || same_codex_turn)
                && (same_codex_turn
                    || turn_items
                        .last()
                        .is_some_and(|r| r.kind != HistoryItemKind::Assistant)
                    || turn_items
                        .iter()
                        .rfind(|r| r.kind == HistoryItemKind::Assistant)
                        .is_some_and(|r| is_known_mid_turn_assistant(provider, r)));
            if mid_turn_compaction {
                current_raw.push(Some(row.clone()));
                turn_items.push(row);
                continue;
            }
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut current_raw,
                &mut current_entries,
                &mut turn_items,
                false,
                false,
                false,
                &mut turns_out,
            );
            turns_out.push(ProjectedTimelineTurn {
                raw_rows: vec![Some(row.clone())],
                entries: vec![TimelineEntry::Row {
                    row,
                    action_bar: None,
                }],
            });
            continue;
        }
        if row.kind == HistoryItemKind::User {
            if row.payload.get("questionReply").is_some() {
                // In-turn answer to AskUserQuestion stays inside the active user
                // turn as a visible milestone rather than splitting a fake turn.
                current_raw.push(Some(row.clone()));
                turn_items.push(row);
                continue;
            }
            if row_codex_turn.is_some() && row_codex_turn == codex_turn {
                current_raw.push(Some(row.clone()));
                if turn_items.is_empty() {
                    if opening_user_ts.is_none() {
                        opening_user_ts = row.timestamp_ms;
                    }
                    has_opening_user = true;
                    current_entries.push(TimelineEntry::Row {
                        row,
                        action_bar: None,
                    });
                } else {
                    // Mid-turn user steer inside an active native turn stays within
                    // the turn so pre-steer work folds cleanly and post-steer work
                    // folds under its own "Continued" segment row.
                    turn_items.push(row);
                }
                continue;
            }
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut current_raw,
                &mut current_entries,
                &mut turn_items,
                false,
                false,
                false,
                &mut turns_out,
            );
            current_raw.push(Some(row.clone()));
            opening_user_ts = row.timestamp_ms;
            has_opening_user = true;
            codex_turn = row_codex_turn;
            current_entries.push(TimelineEntry::Row {
                row,
                action_bar: None,
            });
            continue;
        }
        let pure_dialogue_settled_before_new_codex_turn = provider == ProviderId::Codex
            && row_codex_turn != codex_turn
            && !turn_items.iter().any(is_timeline_tool)
            && turn_items.iter().any(|r| {
                r.kind == HistoryItemKind::Assistant && !is_known_mid_turn_assistant(provider, r)
            });
        if provider == ProviderId::Codex
            && (pure_dialogue_settled_before_new_codex_turn
                || (!has_opening_user
                    && row_codex_turn
                        .is_some_and(|turn_idx| codex_turn.is_some_and(|prev| prev != turn_idx))))
        {
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut current_raw,
                &mut current_entries,
                &mut turn_items,
                false,
                false,
                false,
                &mut turns_out,
            );
        }
        let same_codex_turn = row_codex_turn.is_some() && row_codex_turn == codex_turn;
        if let Some(turn_idx) = row_codex_turn {
            codex_turn = Some(turn_idx);
        }
        // Adjacent assistant rows with no tools between them in a promptless
        // slice belong to separate turns rather than pre-tool commentary,
        // unless they belong to the same native turn or follow mid-turn commentary.
        if row.kind == HistoryItemKind::Assistant
            && !has_opening_user
            && !same_codex_turn
            && turn_items.last().is_some_and(|prev| {
                prev.kind == HistoryItemKind::Assistant
                    && !is_known_mid_turn_assistant(provider, prev)
            })
        {
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut current_raw,
                &mut current_entries,
                &mut turn_items,
                false,
                false,
                false,
                &mut turns_out,
            );
            codex_turn = row_codex_turn;
        }
        current_raw.push(Some(row.clone()));
        turn_items.push(row);
    }

    flush_turn(
        &mut opening_user_ts,
        &mut has_opening_user,
        &mut codex_turn,
        &mut current_raw,
        &mut current_entries,
        &mut turn_items,
        false,
        tail_continues_turn,
        tail_newer_has_tools,
        &mut turns_out,
    );
    turns_out
}

#[allow(clippy::too_many_arguments)]
fn project_turn_body(
    provider: ProviderId,
    opening_user_ts: Option<u64>,
    has_opening_user: bool,
    items: Vec<HistoryRow>,
    cut_by_gap: bool,
    continues_turn: bool,
    after_has_tools: bool,
    entries: &mut Vec<TimelineEntry>,
) {
    let any_assistant = items
        .iter()
        .any(|row| row.kind == HistoryItemKind::Assistant);
    let is_verified_tool = |row: &HistoryRow| {
        is_timeline_tool(row)
            && (row.kind == HistoryItemKind::ToolUse || combined_call(provider, row))
    };
    let has_verified_tools =
        items.iter().any(is_verified_tool) || (continues_turn && after_has_tools);

    let is_steer_user = |row: &HistoryRow| {
        row.kind == HistoryItemKind::User && row.payload.get("questionReply").is_none()
    };
    let has_steer_user = items.iter().any(&is_steer_user);

    // Tool-only slices without an opening user prompt, assistant row, or mid-turn
    // steer keep per-page process groups (e.g. truncated tool prefix pages).
    if !any_assistant && !has_opening_user && !has_steer_user {
        append_timeline_tool_runs(provider, items, entries);
        return;
    }

    let last_steer_idx = items.iter().rposition(&is_steer_user);
    let last_non_async_asst_idx = items.iter().rposition(|row| {
        if row.kind != HistoryItemKind::Assistant {
            return false;
        }
        let (phase, async_delivery) = assistant_phase_and_delivery(provider, row);
        !async_delivery && phase != Some(AssistantMessagePhase::Commentary)
    });
    let terminal_asst_idx = (!continues_turn)
        .then_some(last_non_async_asst_idx)
        .flatten()
        .filter(|&idx| last_steer_idx.is_none_or(|steer_idx| idx > steer_idx));

    let has_commentary_assistant = items
        .iter()
        .any(|row| is_known_mid_turn_assistant(provider, row));

    if !has_verified_tools && !has_commentary_assistant {
        // Pure dialogue or orphaned output-only fixtures: do not fold into a
        // work summary; attach action bars only on turn-ending assistant rows.
        let total_len = items.len();
        for (idx, row) in items.into_iter().enumerate() {
            let is_turn_end_assistant = row.kind == HistoryItemKind::Assistant
                && (Some(idx) == terminal_asst_idx
                    || (!has_opening_user && !continues_turn && last_non_async_asst_idx.is_some()))
                && !continues_turn
                && !is_known_mid_turn_assistant(provider, &row)
                && !assistant_phase_and_delivery(provider, &row).1;
            let has_trailing = Some(idx) == terminal_asst_idx && idx + 1 < total_len;
            let action_bar = (is_turn_end_assistant && !has_trailing).then(|| ActionBarMeta {
                branch_unavailable: (is_error_assistant(&row) || cut_by_gap)
                    && !is_explicit_turn_end_assistant(&row),
            });
            entries.push(TimelineEntry::Row { row, action_bar });
        }
        return;
    }

    let fold_cutoff_exclusive = terminal_asst_idx.map_or(items.len(), |idx| idx + 1);
    let visible_compaction_idx = items.iter().rposition(|row| {
        matches!(
            row.kind,
            HistoryItemKind::Compaction | HistoryItemKind::CompactionSummary
        )
    });

    // Build reduced turn sequence for 1:1 retained-reply classification and
    // record active sub-turn wake boundaries so idle wait gaps do not inflate
    // "Worked for X".
    let mut reply_entries: Vec<TurnFoldReplyEntry<'_>> = Vec::new();
    let mut wake_split_indices: Vec<usize> = Vec::new();
    let mut last_codex_turn: Option<u64> = None;
    let mut pending_wake_after_reply = false;

    for (idx, row) in items[..fold_cutoff_exclusive].iter().enumerate() {
        if let Some(turn_idx) = codex_turn_index_of_row(provider, row) {
            if last_codex_turn.is_some_and(|prev| turn_idx > prev) {
                if !matches!(reply_entries.last(), Some(TurnFoldReplyEntry::Wake)) {
                    reply_entries.push(TurnFoldReplyEntry::Wake);
                }
                if wake_split_indices.last().copied() != Some(idx) {
                    wake_split_indices.push(idx);
                }
                pending_wake_after_reply = false;
            }
            last_codex_turn = Some(turn_idx);
        } else if pending_wake_after_reply
            && !matches!(
                row.kind,
                HistoryItemKind::Compaction | HistoryItemKind::CompactionSummary
            )
            && !(row.kind == HistoryItemKind::User && row.payload.get("questionReply").is_some())
        {
            if !matches!(reply_entries.last(), Some(TurnFoldReplyEntry::Wake)) {
                reply_entries.push(TurnFoldReplyEntry::Wake);
            }
            if wake_split_indices.last().copied() != Some(idx) {
                wake_split_indices.push(idx);
            }
            pending_wake_after_reply = false;
        }

        match row.kind {
            HistoryItemKind::User => {
                if row.payload.get("questionReply").is_some() {
                    reply_entries.push(TurnFoldReplyEntry::QuestionAnswer);
                } else {
                    reply_entries.push(TurnFoldReplyEntry::Steer);
                }
            }
            HistoryItemKind::Approval => {
                reply_entries.push(TurnFoldReplyEntry::InteractivePause);
            }
            HistoryItemKind::Assistant => {
                let (phase, async_delivery) = assistant_phase_and_delivery(provider, row);
                reply_entries.push(TurnFoldReplyEntry::Assistant {
                    id: &row.id,
                    text: assistant_plain_text(row).unwrap_or_default(),
                    phase,
                    async_delivery,
                });
                let settled_subturn_reply = match provider {
                    ProviderId::Claude => row.id.ends_with(":end"),
                    ProviderId::Antigravity => !row.id.ends_with(":mid"),
                    ProviderId::Dsh => !async_delivery,
                    ProviderId::Codex => false,
                };
                if settled_subturn_reply && idx + 1 < fold_cutoff_exclusive {
                    pending_wake_after_reply = true;
                }
            }
            _ if is_verified_tool(row) => {
                reply_entries.push(TurnFoldReplyEntry::Work {
                    tool_name: row.payload["name"].as_str(),
                });
            }
            _ => {}
        }
    }
    if continues_turn && after_has_tools {
        reply_entries.push(TurnFoldReplyEntry::Work { tool_name: None });
    }

    let retained_assistant_ids =
        select_retained_turn_fold_assistant_ids(&reply_entries, terminal_asst_idx.is_some());

    let mut hidden_mask = vec![false; items.len()];
    for (idx, row) in items[..fold_cutoff_exclusive].iter().enumerate() {
        if Some(idx) == terminal_asst_idx || Some(idx) == visible_compaction_idx {
            continue;
        }
        if row.kind == HistoryItemKind::User {
            continue;
        }
        if row.kind == HistoryItemKind::Assistant && retained_assistant_ids.contains(&row.id) {
            continue;
        }
        if matches!(
            row.kind,
            HistoryItemKind::ToolUse | HistoryItemKind::ToolResult
        ) && !is_verified_tool(row)
            && !has_verified_tools
        {
            continue;
        }
        hidden_mask[idx] = true;
    }

    let hides_non_compaction = items.iter().enumerate().any(|(idx, row)| {
        hidden_mask[idx]
            && !matches!(
                row.kind,
                HistoryItemKind::Compaction | HistoryItemKind::CompactionSummary
            )
    });

    if !hides_non_compaction {
        let total_len = items.len();
        let closing_has_trailing = terminal_asst_idx.is_some_and(|idx| idx + 1 < total_len);
        let mut drain = items.into_iter().enumerate();
        let mut tail_info: Option<(String, String, Option<u64>, bool)> = None;
        for (idx, row) in drain.by_ref() {
            if Some(idx) == terminal_asst_idx {
                let suppress_bar = continues_turn
                    || is_known_mid_turn_assistant(provider, &row)
                    || (cut_by_gap && closing_has_trailing);
                let unavailable = is_error_assistant(&row)
                    || closing_has_trailing
                    || (cut_by_gap && !is_explicit_turn_end_assistant(&row));
                if suppress_bar {
                    entries.push(TimelineEntry::Row {
                        row,
                        action_bar: None,
                    });
                } else if closing_has_trailing {
                    let copy_text = assistant_plain_text(&row).unwrap_or_default().to_owned();
                    tail_info = Some((row.id.clone(), copy_text, row.timestamp_ms, unavailable));
                    entries.push(TimelineEntry::Row {
                        row,
                        action_bar: None,
                    });
                } else {
                    entries.push(TimelineEntry::Row {
                        row,
                        action_bar: Some(ActionBarMeta {
                            branch_unavailable: unavailable,
                        }),
                    });
                }
                break;
            }
            entries.push(TimelineEntry::Row {
                row,
                action_bar: None,
            });
        }
        let trailing: Vec<HistoryRow> = drain.map(|(_, r)| r).collect();
        if !trailing.is_empty() {
            append_timeline_tool_runs(provider, trailing, entries);
            if let Some((closing_id, copy_text, timestamp_ms, branch_unavailable)) = tail_info {
                entries.push(build_turn_tail(
                    closing_id,
                    copy_text,
                    timestamp_ms,
                    branch_unavailable,
                ));
            }
        }
        return;
    }

    let duration_ms = compute_turn_fold_duration(opening_user_ts, &items, &wake_split_indices);
    let interrupted = items.iter().any(|r| r.payload["turnInterrupted"] == true);
    let total_len = items.len();
    let closing_has_trailing = terminal_asst_idx.is_some_and(|idx| idx + 1 < total_len);

    // Split emission at each mid-turn steer user message: the top fold keeps the
    // whole turn's duration ("Worked for X"), while work after each steer folds
    // under its own independently expandable row below that steer ("Continued").
    let mut segments: Vec<(Option<HistoryRow>, Vec<(usize, HistoryRow)>)> = Vec::new();
    let mut current_steer: Option<HistoryRow> = None;
    let mut current_segment: Vec<(usize, HistoryRow)> = Vec::new();
    for (idx, row) in items.into_iter().enumerate() {
        if is_steer_user(&row) {
            segments.push((current_steer.take(), std::mem::take(&mut current_segment)));
            current_steer = Some(row);
        } else {
            current_segment.push((idx, row));
        }
    }
    segments.push((current_steer.take(), current_segment));

    for (seg_idx, (steer_row, seg_items)) in segments.into_iter().enumerate() {
        let steer_ts = steer_row.as_ref().and_then(|r| r.timestamp_ms);
        if let Some(steer) = steer_row {
            entries.push(TimelineEntry::Row {
                row: steer,
                action_bar: None,
            });
        }
        if seg_items.is_empty() {
            continue;
        }
        let seg_hides_non_compaction = seg_items.iter().any(|(idx, row)| {
            hidden_mask[*idx]
                && !matches!(
                    row.kind,
                    HistoryItemKind::Compaction | HistoryItemKind::CompactionSummary
                )
        });

        let emit_closing_row = |row: HistoryRow,
                                tail_info: &mut Option<(String, String, Option<u64>, bool)>|
         -> TimelineEntry {
            let suppress_bar = continues_turn
                || is_known_mid_turn_assistant(provider, &row)
                || (cut_by_gap && closing_has_trailing);
            let unavailable = is_error_assistant(&row)
                || closing_has_trailing
                || (cut_by_gap && !is_explicit_turn_end_assistant(&row));
            if suppress_bar {
                TimelineEntry::Row {
                    row,
                    action_bar: None,
                }
            } else if closing_has_trailing {
                let copy_text = assistant_plain_text(&row).unwrap_or_default().to_owned();
                *tail_info = Some((row.id.clone(), copy_text, row.timestamp_ms, unavailable));
                TimelineEntry::Row {
                    row,
                    action_bar: None,
                }
            } else {
                TimelineEntry::Row {
                    row,
                    action_bar: Some(ActionBarMeta {
                        branch_unavailable: unavailable,
                    }),
                }
            }
        };

        if !seg_hides_non_compaction {
            let mut drain = seg_items.into_iter();
            let mut tail_info: Option<(String, String, Option<u64>, bool)> = None;
            for (idx, row) in drain.by_ref() {
                if Some(idx) == terminal_asst_idx && row.kind == HistoryItemKind::Assistant {
                    let closing = emit_closing_row(row, &mut tail_info);
                    entries.push(closing);
                    break;
                }
                entries.push(TimelineEntry::Row {
                    row,
                    action_bar: None,
                });
            }
            let trailing: Vec<HistoryRow> = drain.map(|(_, r)| r).collect();
            if !trailing.is_empty() {
                append_timeline_tool_runs(provider, trailing, entries);
                if let Some((closing_id, copy_text, timestamp_ms, branch_unavailable)) = tail_info
                {
                    entries.push(build_turn_tail(
                        closing_id,
                        copy_text,
                        timestamp_ms,
                        branch_unavailable,
                    ));
                }
            }
            continue;
        }

        let seg_stats = if seg_idx == 0 {
            TurnFoldStats {
                duration_ms,
                interrupted,
                continued: false,
            }
        } else {
            let seg_earliest =
                steer_ts.or_else(|| seg_items.iter().filter_map(|(_, r)| r.timestamp_ms).min());
            let seg_latest = seg_items.iter().filter_map(|(_, r)| r.timestamp_ms).max();
            TurnFoldStats {
                duration_ms: bounded_turn_duration(seg_earliest, seg_latest),
                interrupted: false,
                continued: true,
            }
        };
        let anchor_ts_fallback = if seg_idx == 0 {
            opening_user_ts
        } else {
            steer_ts
        };
        let (_, first_hidden) = seg_items
            .iter()
            .find(|(idx, _)| hidden_mask[*idx])
            .expect("segment hides at least one item");
        let anchor_row = HistoryRow {
            id: format!("turn-fold:{}", first_hidden.id),
            kind: HistoryItemKind::ToolResult,
            payload: serde_json::Value::Null,
            timestamp_ms: anchor_ts_fallback.or(first_hidden.timestamp_ms),
        };

        let mut visible_before_fold: Vec<TimelineEntry> = Vec::new();
        let mut visible_after_fold: Vec<TimelineEntry> = Vec::new();
        let mut slices: Vec<TimelineTurnFoldSlice> = Vec::new();
        let mut pending_hidden: Vec<HistoryRow> = Vec::new();
        let mut fold_placed = false;
        let mut last_visible_after_fold: Option<String> = None;
        let mut tail_info: Option<(String, String, Option<u64>, bool)> = None;

        let mut iter = seg_items.into_iter();
        for (idx, row) in iter.by_ref() {
            if idx >= fold_cutoff_exclusive {
                panic!("unreachable: loop stops at terminal_asst_idx");
            }
            if hidden_mask[idx] {
                fold_placed = true;
                pending_hidden.push(row);
                if idx + 1 == fold_cutoff_exclusive {
                    break;
                }
                continue;
            }

            if !pending_hidden.is_empty() {
                let members = group_fold_members(provider, std::mem::take(&mut pending_hidden));
                if !members.is_empty() {
                    slices.push(TimelineTurnFoldSlice {
                        after_visible_id: last_visible_after_fold.clone(),
                        members,
                    });
                }
            }

            let is_terminal = Some(idx) == terminal_asst_idx;
            let entry = if is_terminal && row.kind == HistoryItemKind::Assistant {
                emit_closing_row(row, &mut tail_info)
            } else {
                TimelineEntry::Row {
                    row,
                    action_bar: None,
                }
            };

            if fold_placed {
                if let TimelineEntry::Row { row, .. } = &entry {
                    last_visible_after_fold = Some(row.id.clone());
                }
                visible_after_fold.push(entry);
            } else {
                visible_before_fold.push(entry);
            }

            if idx + 1 == fold_cutoff_exclusive {
                break;
            }
        }

        if !pending_hidden.is_empty() {
            let members = group_fold_members(provider, pending_hidden);
            if !members.is_empty() {
                slices.push(TimelineTurnFoldSlice {
                    after_visible_id: last_visible_after_fold,
                    members,
                });
            }
        }

        entries.extend(visible_before_fold);
        entries.push(TimelineEntry::TurnFold(TimelineTurnFold {
            anchor_row,
            stats: seg_stats,
            slices,
        }));
        entries.extend(visible_after_fold);

        let trailing: Vec<HistoryRow> = iter.map(|(_, r)| r).collect();
        if !trailing.is_empty() {
            append_timeline_tool_runs(provider, trailing, entries);
            if let Some((closing_id, copy_text, timestamp_ms, branch_unavailable)) = tail_info {
                entries.push(build_turn_tail(
                    closing_id,
                    copy_text,
                    timestamp_ms,
                    branch_unavailable,
                ));
            }
        }
    }
}

fn build_turn_tail(
    closing_id: String,
    copy_text: String,
    timestamp_ms: Option<u64>,
    branch_unavailable: bool,
) -> TimelineEntry {
    let anchor_id = format!("{closing_id}:turn-tail");
    TimelineEntry::TurnTail(TimelineTurnTail {
        synthetic_row: HistoryRow {
            id: anchor_id,
            kind: HistoryItemKind::Assistant,
            payload: serde_json::Value::String(String::new()),
            timestamp_ms,
        },
        closing_assistant_id: closing_id,
        copy_text,
        timestamp_ms,
        meta: ActionBarMeta { branch_unavailable },
    })
}

fn compute_turn_fold_duration(
    opening_user_ts: Option<u64>,
    items: &[HistoryRow],
    wake_split_indices: &[usize],
) -> Option<u64> {
    if !wake_split_indices.is_empty() {
        let mut boundaries = Vec::with_capacity(wake_split_indices.len() + 2);
        boundaries.push(0usize);
        for &split in wake_split_indices {
            if split > *boundaries.last().unwrap() && split < items.len() {
                boundaries.push(split);
            }
        }
        boundaries.push(items.len());
        let mut spans = Vec::with_capacity(boundaries.len() - 1);
        for (span_idx, window) in boundaries.windows(2).enumerate() {
            let slice = &items[window[0]..window[1]];
            let min_ts = slice.iter().filter_map(|r| r.timestamp_ms).min();
            let max_ts = slice.iter().filter_map(|r| r.timestamp_ms).max();
            let start = if span_idx == 0 {
                opening_user_ts.or(min_ts)
            } else {
                min_ts
            };
            if start.is_some() || max_ts.is_some() {
                spans.push((start, max_ts));
            }
        }
        if let Some(sum) = sum_turn_span_durations(&spans) {
            return Some(sum);
        }
    }
    let earliest = opening_user_ts.or_else(|| items.iter().filter_map(|r| r.timestamp_ms).min());
    let latest = items.iter().filter_map(|r| r.timestamp_ms).max();
    bounded_turn_duration(earliest, latest)
}

fn group_fold_members(provider: ProviderId, items: Vec<HistoryRow>) -> Vec<TimelineFoldMember> {
    let mut temp = Vec::new();
    append_timeline_tool_runs(provider, items, &mut temp);
    temp.into_iter()
        .filter_map(|entry| match entry {
            TimelineEntry::Row { row, .. } => Some(TimelineFoldMember::Row(row)),
            TimelineEntry::Group(group) => Some(TimelineFoldMember::Group(group)),
            _ => None,
        })
        .collect()
}

fn append_timeline_tool_runs(
    provider: ProviderId,
    items: Vec<HistoryRow>,
    entries: &mut Vec<TimelineEntry>,
) {
    let mut run = Vec::new();
    for row in items {
        if is_timeline_tool(&row) {
            run.push(row);
        } else {
            flush_timeline_tool_run(provider, &mut run, entries);
            entries.push(TimelineEntry::Row {
                row,
                action_bar: None,
            });
        }
    }
    flush_timeline_tool_run(provider, &mut run, entries);
}

fn flush_timeline_tool_run(
    provider: ProviderId,
    run: &mut Vec<HistoryRow>,
    entries: &mut Vec<TimelineEntry>,
) {
    if run.is_empty() {
        return;
    }
    let calls: Vec<_> = run
        .iter()
        .filter(|row| row.kind == HistoryItemKind::ToolUse || combined_call(provider, row))
        .collect();
    let mut unique_ids = HashSet::new();
    let distinct_calls = calls
        .iter()
        .filter(|row| call_id(row).is_none_or(|id| unique_ids.insert(id)))
        .count();
    // Single standalone tool renders flat on one line without a group wrapper.
    if calls.is_empty() || (distinct_calls <= 1 && run.len() == 1) {
        entries.extend(run.drain(..).map(|row| TimelineEntry::Row {
            row,
            action_bar: None,
        }));
        return;
    }
    let mut seen_calls = HashSet::new();
    let activity = GroupActivity::completed(
        calls
            .iter()
            .filter(|row| call_id(row).is_none_or(|id| seen_calls.insert(id)))
            .map(|row| {
                historical_category(
                    provider,
                    row.payload["name"].as_str().unwrap_or_default(),
                    &row.payload["input"],
                )
            }),
    );
    let status = group_status(provider, run, &calls);
    entries.push(TimelineEntry::Group(HistoryProcessGroup {
        members: std::mem::take(run),
        activity,
        status,
    }));
}

#[cfg(test)]
mod tests {
    use matou_native_core::sessions::InterfaceLocale;
    use serde_json::{Value, json};

    use super::*;

    fn row(id: &str, kind: HistoryItemKind, payload: Value) -> Option<HistoryRow> {
        Some(HistoryRow {
            timestamp_ms: None,
            id: id.into(),
            kind,
            payload,
        })
    }

    fn call(id: &str, name: &str, status: Option<&str>) -> Option<HistoryRow> {
        row(
            id,
            HistoryItemKind::ToolUse,
            json!({"id": id, "name": name, "status": status}),
        )
    }

    fn result(id: &str, call_id: &str, error: bool) -> Option<HistoryRow> {
        row(
            id,
            HistoryItemKind::ToolResult,
            json!({"name": "Write", "tool_use_id": call_id, "is_error": error}),
        )
    }

    fn group(entry: &HistoryEntry) -> &HistoryProcessGroup {
        let HistoryEntry::Group(group) = entry else {
            panic!("expected process group")
        };
        group
    }

    #[test]
    fn orphaned_results_stay_visible_without_making_a_group() {
        let page = project_page(ProviderId::Claude, [result("result", "absent", false)]);
        assert!(matches!(page.as_slice(), [HistoryEntry::Row(row)] if row.id == "result"));
    }

    #[test]
    fn matched_claude_history_results_group_without_revealing_tool_arguments() {
        let result = |id, status| row(id, HistoryItemKind::ToolResult, json!({
            "name": "Read", "matchedCall": true, "status": status
        }));
        let page = project_page(ProviderId::Claude, [
            result("one", "Succeeded"), result("two", "Failed"),
            None, result("three", "Succeeded"),
        ]);
        assert_eq!(group(&page[0]).members.len(), 2);
        assert_eq!(group(&page[0]).status, ProcessGroupStatus::Failed);
        assert!(matches!(&page[1], HistoryEntry::Row(row) if row.id == "three"));
    }

    #[test]
    fn dsh_combined_result_counts_once_when_the_call_is_also_present() {
        let page = project_page(
            ProviderId::Dsh,
            [
                call("read", "read", Some("Succeeded")),
                call("run", "bash", None),
                row(
                    "run-result",
                    HistoryItemKind::ToolResult,
                    json!({"callId": "run", "name": "bash", "input": {"command": "pwd"},
                           "content": "output", "status": "Succeeded"}),
                ),
            ],
        );
        assert_eq!(page.len(), 1);
        let group = group(&page[0]);
        assert_eq!(group.status, ProcessGroupStatus::Completed);
        assert_eq!(group.members.len(), 3);
        assert_eq!(group.members[2].payload["input"]["command"], "pwd");
        assert_eq!(
            group.activity.completed_label(InterfaceLocale::English, 3),
            "Read files and ran commands"
        );
    }

    #[test]
    fn dsh_combined_results_with_identical_arguments_count_without_call_ids() {
        let page = project_page(
            ProviderId::Dsh,
            [
                call("run", "bash", Some("Succeeded")),
                row(
                    "first-read",
                    HistoryItemKind::ToolResult,
                    json!({"name": "read", "input": {"file_path": "report.md"}, "content": "data"}),
                ),
                row(
                    "second-read",
                    HistoryItemKind::ToolResult,
                    json!({"name": "read", "input": {"file_path": "report.md"}, "content": "data"}),
                ),
            ],
        );
        let group = group(&page[0]);
        assert_eq!(group.status, ProcessGroupStatus::Unknown);
        assert_eq!(
            group.activity.completed_label(InterfaceLocale::English, 3),
            "Read files and ran commands"
        );
    }

    #[test]
    fn only_dsh_combined_rows_make_a_group_without_a_separate_call() {
        let with_input = json!({"name": "read", "input": {"file_path": "report.md"},
                                "content": "output"});
        for provider in [ProviderId::Claude, ProviderId::Antigravity] {
            let page = project_page(
                provider,
                [row(
                    "result",
                    HistoryItemKind::ToolResult,
                    with_input.clone(),
                )],
            );
            assert!(matches!(page.as_slice(), [HistoryEntry::Row(row)] if row.id == "result"));
        }
        for payload in [
            json!({"name": "read", "content": "output"}),
            json!({"name": "read", "content": "output", "input": null}),
        ] {
            let page = project_page(
                ProviderId::Dsh,
                [row("result", HistoryItemKind::ToolResult, payload)],
            );
            assert!(matches!(page.as_slice(), [HistoryEntry::Row(row)] if row.id == "result"));
        }
        let page = project_page(
            ProviderId::Dsh,
            [row("result", HistoryItemKind::ToolResult, with_input)],
        );
        assert_eq!(
            group(&page[0])
                .activity
                .completed_label(InterfaceLocale::Chinese, 3),
            "已读取文件"
        );
    }

    #[test]
    fn dsh_combined_group_status_requires_an_explicit_outcome() {
        for (evidence, wanted) in [
            (json!({}), ProcessGroupStatus::Unknown),
            (
                json!({"status": "Cancelled", "is_error": false}),
                ProcessGroupStatus::Unknown,
            ),
            (
                json!({"status": "Succeeded"}),
                ProcessGroupStatus::Completed,
            ),
            (json!({"is_error": false}), ProcessGroupStatus::Completed),
            (json!({"status": "Failed"}), ProcessGroupStatus::Failed),
            (json!({"is_error": true}), ProcessGroupStatus::Failed),
            (
                json!({"status": "Succeeded", "isError": true}),
                ProcessGroupStatus::Failed,
            ),
        ] {
            let mut payload = json!({"name": "read", "input": {}, "content": "output"});
            payload
                .as_object_mut()
                .unwrap()
                .extend(evidence.as_object().unwrap().clone());
            let page = project_page(
                ProviderId::Dsh,
                [row("result", HistoryItemKind::ToolResult, payload)],
            );
            assert_eq!(group(&page[0]).status, wanted, "{evidence}");
        }
    }

    #[test]
    fn each_page_and_missing_record_has_its_own_segments() {
        let newer = project_page(
            ProviderId::Claude,
            [
                result("split-result", "earlier-call", false),
                row("reply", HistoryItemKind::Assistant, json!("Visible reply")),
                call("later", "Read", Some("Succeeded")),
            ],
        );
        let earlier = project_page(
            ProviderId::Claude,
            [
                call("first", "Bash", Some("Succeeded")),
                None,
                call("earlier-call", "Grep", None),
            ],
        );
        assert_eq!(earlier.len(), 2);
        assert_eq!(group(&earlier[1]).status, ProcessGroupStatus::Unknown);
        assert!(matches!(&newer[0], HistoryEntry::Row(row) if row.id == "split-result"));
        assert_eq!(group(&newer[2]).members.len(), 1);
    }

    #[test]
    fn visible_messages_requests_and_compaction_split_the_page() {
        for kind in [
            HistoryItemKind::User,
            HistoryItemKind::Assistant,
            HistoryItemKind::Approval,
            HistoryItemKind::Compaction,
            HistoryItemKind::CompactionSummary,
        ] {
            let page = project_page(
                ProviderId::Claude,
                [
                    call("a", "Bash", None),
                    row("boundary", kind, json!("visible")),
                    call("b", "Read", None),
                ],
            );
            assert_eq!(page.len(), 3, "{kind:?}");
            assert_eq!(group(&page[0]).members[0].id, "a");
            assert_eq!(group(&page[2]).members[0].id, "b");
        }
    }

    #[test]
    fn only_a_proven_result_settles_an_unmarked_call_and_failure_wins() {
        for (tail, want) in [
            (result("out", "a", false), ProcessGroupStatus::Completed),
            (
                result("out", "different-call", false),
                ProcessGroupStatus::Unknown,
            ),
            (result("out", "a", true), ProcessGroupStatus::Failed),
        ] {
            let page = project_page(ProviderId::Claude, [call("a", "Read", None), tail]);
            assert_eq!(group(&page[0]).status, want);
        }
        let failed = project_page(
            ProviderId::Claude,
            [
                call("a", "Bash", Some("Succeeded")),
                call("b", "Read", Some("Failed")),
            ],
        );
        assert_eq!(group(&failed[0]).status, ProcessGroupStatus::Failed);
    }

    #[test]
    fn calls_rank_by_count_then_first_appearance_while_results_add_no_category() {
        let page = project_page(
            ProviderId::Claude,
            [
                call("a", "Read", None),
                result("result-a", "a", false),
                call("b", "Bash", Some("Succeeded")),
                call("c", "Grep", Some("Succeeded")),
                call("d", "WebFetch", Some("Succeeded")),
                call("e", "Bash", Some("Succeeded")),
                row("blank", HistoryItemKind::Assistant, json!(" \n")),
                result("result-b", "b", false),
            ],
        );
        let group = group(&page[0]);
        assert_eq!(group.members.len(), 7);
        assert_eq!(group.status, ProcessGroupStatus::Completed);
        assert_eq!(
            group.activity.completed_label(InterfaceLocale::Chinese, 3),
            "执行了命令，已读取文件，已搜索代码等"
        );
        assert_eq!(
            group.activity.completed_label(InterfaceLocale::English, 3),
            "Ran commands, read files, searched code, etc."
        );
    }

    #[test]
    fn multi_wakeup_user_turn_folds_each_work_phase_and_keeps_only_one_final_action_bar() {
        for provider in [
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Antigravity,
        ] {
            let mk_tool = |id: &str, ts: u64, turn_idx: u64, failed: bool| {
                let status = if failed { "Failed" } else { "Succeeded" };
                let payload = match provider {
                    ProviderId::Claude => {
                        json!({"name": "Bash", "matchedCall": true, "status": status})
                    }
                    ProviderId::Codex => {
                        json!({"name": "commandExecution", "turnIndex": turn_idx, "status": status})
                    }
                    _ => json!({"id": id, "name": "run_command", "status": status}),
                };
                let kind = if provider == ProviderId::Antigravity {
                    HistoryItemKind::ToolUse
                } else {
                    HistoryItemKind::ToolResult
                };
                Some(HistoryRow {
                    id: id.into(),
                    kind,
                    payload,
                    timestamp_ms: Some(ts),
                })
            };

            let first_reply_id = if provider == ProviderId::Claude {
                "history:1449:end"
            } else {
                "reply-1"
            };
            let closing_reply_id = if provider == ProviderId::Claude {
                "history:1624:end"
            } else {
                "reply-2"
            };
            let interim_note_id = match provider {
                ProviderId::Antigravity => "history:1569:mid",
                ProviderId::Codex => "resume:2:1:commentary",
                _ => "history:1569",
            };

            let entries = project_timeline_page(
                provider,
                [
                    Some(HistoryRow {
                        id: "u1".into(),
                        kind: HistoryItemKind::User,
                        payload: json!("gpt-6.3-astra · 272K 为啥是 272 不是 872 吗"),
                        timestamp_ms: Some(1_000_000),
                    }),
                    mk_tool("t1", 1_010_000, 1, false),
                    mk_tool("t2", 1_025_000, 1, false),
                    Some(HistoryRow {
                        id: first_reply_id.into(),
                        kind: HistoryItemKind::Assistant,
                        payload: json!(
                            "第一阶段答复：\n\n- 默认窗口 272K\n- 当前实际生效 872K"
                        ),
                        timestamp_ms: Some(1_043_000),
                    }),
                    // Second phase woken by background task / native sub-turn before next user prompt:
                    mk_tool("t3", 1_300_000, 2, true),
                    Some(HistoryRow {
                        id: interim_note_id.into(),
                        kind: HistoryItemKind::Assistant,
                        payload: json!("基线也复现了同一个缓存测试失败，继续核对菜单实现。"),
                        timestamp_ms: Some(1_420_000),
                    }),
                    mk_tool("t4", 1_422_000, 2, false),
                    Some(HistoryRow {
                        id: closing_reply_id.into(),
                        kind: HistoryItemKind::Assistant,
                        payload: json!("菜单这块做完了，代码和测试都过了验收。\n\n- 全部通过"),
                        timestamp_ms: Some(1_553_000),
                    }),
                ],
            );

            // Expected inside one user turn (1:1 two-layer structure):
            // [0] u1
            // [1] Single TurnFold header at top of turn (sum of active wake spans: 43s + 253s = 296s)
            //     holding slice 0 (before first_reply_id: Group(t1, t2)) and
            //     slice 1 (after first_reply_id: Row(t3), Row(interim_note_id), Row(t4))
            // [2] Phase 1 substantive reply WITHOUT action bar (0 buttons, 0 extra height)
            // [3] Closing reply WITH the single turn-tail action bar
            assert_eq!(entries.len(), 4, "provider={provider:?}");
            assert!(matches!(
                &entries[1],
                TimelineEntry::TurnFold(fold)
                    if fold.stats.duration_ms == Some(296_000)
                        && !fold.stats.interrupted
                        && fold.slices.len() == 2
                        && fold.slices[0].after_visible_id.is_none()
                        && matches!(fold.slices[0].members.as_slice(), [TimelineFoldMember::Group(_)])
                        && fold.slices[1].after_visible_id.as_deref() == Some(first_reply_id)
                        && matches!(
                            fold.slices[1].members.as_slice(),
                            [
                                TimelineFoldMember::Row(_),
                                TimelineFoldMember::Row(note),
                                TimelineFoldMember::Row(_),
                            ] if note.id == interim_note_id
                        )
            ));
            assert!(
                matches!(
                    &entries[2],
                    TimelineEntry::Row {
                        row,
                        action_bar: None,
                    } if row.id == first_reply_id
                ),
                "mid-turn substantive reply must carry NO action bar for {provider:?}"
            );
            assert!(matches!(
                &entries[3],
                TimelineEntry::Row {
                    row,
                    action_bar: Some(ActionBarMeta { branch_unavailable: false }),
                } if row.id == closing_reply_id
            ));
            assert!(
                !entries.iter().any(|e| matches!(e, TimelineEntry::TurnTail(_))),
                "must never emit floating TurnTail bars below mid-turn tools"
            );
        }
    }

    #[test]
    fn cross_page_pagination_mid_turn_compaction_and_question_reply_never_emit_fake_bars() {
        for provider in [
            ProviderId::Claude,
            ProviderId::Codex,
            ProviderId::Antigravity,
        ] {
            let commentary_id = |n: usize| match provider {
                ProviderId::Claude => format!("history:{n}"),
                ProviderId::Codex => format!("resume:0:{n}:commentary"),
                _ => format!("history:{n}:mid"),
            };
            let final_id = match provider {
                ProviderId::Claude => "history:999:end".to_owned(),
                ProviderId::Codex => "resume:0:99:final".to_owned(),
                _ => "history:999".to_owned(),
            };
            let mk_tool = |id: &str, failed: bool| {
                let status = if failed { "Failed" } else { "Succeeded" };
                let (kind, payload) = match provider {
                    ProviderId::Claude => (
                        HistoryItemKind::ToolResult,
                        json!({"name": "Bash", "matchedCall": true, "status": status}),
                    ),
                    ProviderId::Codex => (
                        HistoryItemKind::ToolResult,
                        json!({"name": "commandExecution", "turnIndex": 0, "status": status}),
                    ),
                    _ => (
                        HistoryItemKind::ToolUse,
                        json!({"id": id, "name": "run_command", "status": status}),
                    ),
                };
                Some(HistoryRow {
                    id: id.into(),
                    kind,
                    payload,
                    timestamp_ms: None,
                })
            };

            // 1. Mid-turn auto-compaction stays under ONE TurnFold while keeping the latest Compaction divider visible:
            let page_older = project_timeline_page_with_tail(
                provider,
                [
                    row("u1", HistoryItemKind::User, json!("结论交给反重力独立审查")),
                    row(
                        &commentary_id(1),
                        HistoryItemKind::Assistant,
                        json!("我会把原话和实测证据交给反重力独立判断。"),
                    ),
                    mk_tool("pre-compact-cmd", false),
                    row("compact", HistoryItemKind::Compaction, json!("对话已压缩")),
                    mk_tool("post-1", true),
                    row(
                        &commentary_id(2),
                        HistoryItemKind::Assistant,
                        json!("::browser-complete{title=\"Checked native selection and busy controls\"}"),
                    ),
                    mk_tool("post-2", false),
                ],
                true,
                true,
            );
            // Expected: u1, single TurnFold (with pre- and post-compaction slices), and visible Compaction row.
            // ZERO action bars anywhere on the incomplete older page!
            assert_eq!(page_older.len(), 3, "provider={provider:?}");
            assert!(matches!(
                &page_older[1],
                TimelineEntry::TurnFold(f) if f.slices.len() == 2 && f.raw_rows().count() == 5
            ));
            assert!(matches!(
                &page_older[2],
                TimelineEntry::Row { row, action_bar: None } if row.id == "compact"
            ));
            assert!(
                !page_older.iter().any(|e| matches!(
                    e,
                    TimelineEntry::Row { action_bar: Some(_), .. } | TimelineEntry::TurnTail(_)
                )),
                "older page continuing into newer turn must never emit fake action bars for {provider:?}"
            );

            // 2. In-turn AskUserQuestion answer (`questionReply`):
            //    - On Codex, explicit `phase: "commentary"` before question still folds;
            //    - On untagged providers (Claude/Antigravity), pre-question assistant text is retained unless commentary.
            let with_question = project_timeline_page(
                provider,
                [
                    row("u2", HistoryItemKind::User, json!("为什么派活还是 6.2")),
                    mk_tool("q-t1", false),
                    row(
                        &commentary_id(10),
                        HistoryItemKind::Assistant,
                        json!("我先查一下终端和派活记录，不会打断正在跑的任务。"),
                    ),
                    row(
                        "q-reply",
                        HistoryItemKind::User,
                        json!({"questionReply": [{"prompt": "范围？", "answer": "全部处理"}]}),
                    ),
                    mk_tool("q-t3", false),
                    row(
                        &final_id,
                        HistoryItemKind::Assistant,
                        json!("**先说结论**：设置页和派活用的是两份目录。"),
                    ),
                ],
            );
            assert!(
                with_question
                    .iter()
                    .any(|e| matches!(e, TimelineEntry::TurnFold(_))),
                "must emit TurnFold for {provider:?}"
            );
            assert!(
                with_question.iter().any(
                    |e| matches!(e, TimelineEntry::Row { row, action_bar: None } if row.id == "q-reply")
                ),
                "questionReply card must stay visible without action bar for {provider:?}"
            );
            assert_eq!(
                with_question
                    .iter()
                    .filter(|e| matches!(
                        e,
                        TimelineEntry::Row {
                            action_bar: Some(_),
                            ..
                        } | TimelineEntry::TurnTail(_)
                    ))
                    .count(),
                1,
                "must emit only one closing action bar for {provider:?}"
            );
        }
    }

    #[test]
    fn codex_mid_turn_steers_fold_pre_steer_commentary_and_emit_continued_segment_folds() {
        let entries = project_timeline_page(
            ProviderId::Codex,
            [
                Some(HistoryRow {
                    id: "resume:21:0".into(),
                    kind: HistoryItemKind::User,
                    payload: json!("按这个方案开发 完成后交给反重力审查实现是否符合我们的原始意图"),
                    timestamp_ms: Some(1_797_407_134_000),
                }),
                Some(HistoryRow {
                    id: "resume:21:81:commentary".into(),
                    kind: HistoryItemKind::Assistant,
                    payload: json!("型号确认，并看到输入框重新出现，才恢复显示。我会用连续切换检查是否还有中间画面漏出来。"),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:82".into(),
                    kind: HistoryItemKind::ToolResult,
                    payload: json!({"name": "commandExecution", "turnIndex": 21, "status": "Succeeded"}),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:87".into(),
                    kind: HistoryItemKind::User,
                    payload: json!("完成后 让反重力模拟真实用户 以用户视角 在各个场景 进行试用 看看有没有问题"),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:89:commentary".into(),
                    kind: HistoryItemKind::Assistant,
                    payload: json!("收到，完成后安排真实场景试用。"),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:131".into(),
                    kind: HistoryItemKind::ToolResult,
                    payload: json!({"name": "commandExecution", "turnIndex": 21, "status": "Succeeded"}),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:139".into(),
                    kind: HistoryItemKind::Compaction,
                    payload: json!("对话已压缩"),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:140".into(),
                    kind: HistoryItemKind::User,
                    payload: json!("不止如此 验收的时候 还有设置里 各档位的切换..."),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:142:commentary".into(),
                    kind: HistoryItemKind::Assistant,
                    payload: json!("我会同时核验设置默认档位和卡片独立记忆档位。"),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:143".into(),
                    kind: HistoryItemKind::ToolResult,
                    payload: json!({"name": "mcpToolCall", "turnIndex": 21, "status": "Succeeded"}),
                    timestamp_ms: None,
                }),
                Some(HistoryRow {
                    id: "resume:21:579:final".into(),
                    kind: HistoryItemKind::Assistant,
                    payload: json!("已完成开发，并交给反重力进行了三轮独立试用和审查。"),
                    timestamp_ms: Some(1_797_407_134_000 + 3_157_295),
                }),
            ],
        );

        // Expected timeline sequence:
        // [0] Opening prompt (resume:21:0)
        // [1] Top TurnFold (duration = 3_157_295ms = 52m 37s, continued = false) folding 81:commentary + 82
        // [2] Steer #1 user bubble (resume:21:87)
        // [3] Segment 1 TurnFold (continued = true -> "继续工作") folding 89:commentary + 131
        // [4] Compaction divider (resume:21:139)
        // [5] Steer #2 user bubble (resume:21:140)
        // [6] Segment 2 TurnFold (continued = true -> "继续工作") folding 142:commentary + 143
        // [7] Final answer (resume:21:579:final) with single turn-tail action bar
        assert_eq!(entries.len(), 8);
        assert!(matches!(&entries[0], TimelineEntry::Row { row, action_bar: None } if row.id == "resume:21:0"));
        assert!(matches!(
            &entries[1],
            TimelineEntry::TurnFold(f)
                if f.stats.duration_ms == Some(3_157_295)
                    && !f.stats.continued
                    && f.raw_rows().count() == 2
        ));
        assert!(matches!(&entries[2], TimelineEntry::Row { row, action_bar: None } if row.id == "resume:21:87"));
        assert!(matches!(
            &entries[3],
            TimelineEntry::TurnFold(f) if f.stats.continued && f.raw_rows().count() == 2
        ));
        assert!(matches!(&entries[4], TimelineEntry::Row { row, action_bar: None } if row.id == "resume:21:139"));
        assert!(matches!(&entries[5], TimelineEntry::Row { row, action_bar: None } if row.id == "resume:21:140"));
        assert!(matches!(
            &entries[6],
            TimelineEntry::TurnFold(f) if f.stats.continued && f.raw_rows().count() == 2
        ));
        assert!(matches!(
            &entries[7],
            TimelineEntry::Row { row, action_bar: Some(_) } if row.id == "resume:21:579:final"
        ));
    }
}
