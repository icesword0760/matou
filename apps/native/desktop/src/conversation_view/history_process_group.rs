use std::collections::HashSet;

use matou_native_runtime::conversation::{
    ProcessGroupStatus, ProviderId,
    history::{HistoryItemKind, HistoryRow},
};

use super::{
    process_group::{Category, GroupActivity, historical_category},
    turn_fold::{ActionBarMeta, TurnFoldStats, bounded_turn_duration, is_foldable_interim_reply},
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

pub(super) struct TimelineTurnFold {
    pub(super) members: Vec<HistoryRow>,
    pub(super) activity: GroupActivity,
    pub(super) status: ProcessGroupStatus,
    pub(super) stats: TurnFoldStats,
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
    assistant_plain_text(row).is_some_and(|text| {
        let trimmed = text.trim_start();
        trimmed.starts_with("错误：") || trimmed.starts_with("Error:")
    })
}

fn is_explicit_turn_end_assistant(row: &HistoryRow) -> bool {
    row.kind == HistoryItemKind::Assistant && row.id.ends_with(":end")
}

fn is_known_mid_turn_claude_assistant(provider: ProviderId, row: &HistoryRow) -> bool {
    provider == ProviderId::Claude
        && row.kind == HistoryItemKind::Assistant
        && row.id.starts_with("history:")
        && !row.id.ends_with(":end")
}

fn row_is_failed_tool(row: &HistoryRow) -> bool {
    row.payload["status"] == "Failed"
        || row.payload["is_error"] == true
        || row.payload["isError"] == true
}

/// Project one page of the main card conversation timeline with turn-level
/// process folding, single-tool unwrapping, and turn-tail-only action bars.
pub(super) fn project_timeline_page(
    provider: ProviderId,
    rows: impl IntoIterator<Item = Option<HistoryRow>>,
) -> Vec<TimelineEntry> {
    let mut entries = Vec::new();
    let mut opening_user_ts: Option<u64> = None;
    let mut has_opening_user = false;
    let mut codex_turn: Option<u64> = None;
    let mut turn_items: Vec<HistoryRow> = Vec::new();

    let flush_turn = |opening_ts: &mut Option<u64>,
                      has_user: &mut bool,
                      codex_idx: &mut Option<u64>,
                      items: &mut Vec<HistoryRow>,
                      cut_by_gap: bool,
                      out: &mut Vec<TimelineEntry>| {
        if !items.is_empty() {
            let body = std::mem::take(items);
            project_turn_body(provider, *opening_ts, *has_user, body, cut_by_gap, out);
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
                &mut turn_items,
                true,
                &mut entries,
            );
            continue;
        };
        if blank_assistant(&row) {
            continue;
        }
        if matches!(
            row.kind,
            HistoryItemKind::Compaction | HistoryItemKind::CompactionSummary
        ) {
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut turn_items,
                false,
                &mut entries,
            );
            entries.push(TimelineEntry::Row {
                row,
                action_bar: None,
            });
            continue;
        }
        if row.kind == HistoryItemKind::User {
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut turn_items,
                false,
                &mut entries,
            );
            if row.payload.get("questionReply").is_none() {
                opening_user_ts = row.timestamp_ms;
                has_opening_user = true;
            }
            entries.push(TimelineEntry::Row {
                row,
                action_bar: None,
            });
            continue;
        }
        if provider == ProviderId::Codex
            && !has_opening_user
            && let Some(turn_idx) = row.payload["turnIndex"].as_u64()
        {
            if codex_turn.is_some_and(|prev| prev != turn_idx) {
                flush_turn(
                    &mut opening_user_ts,
                    &mut has_opening_user,
                    &mut codex_turn,
                    &mut turn_items,
                    false,
                    &mut entries,
                );
            }
            codex_turn = Some(turn_idx);
        }
        // Adjacent assistant rows with no tools between them in a promptless
        // slice belong to separate turns rather than pre-tool commentary.
        if row.kind == HistoryItemKind::Assistant
            && !has_opening_user
            && turn_items
                .last()
                .is_some_and(|prev| prev.kind == HistoryItemKind::Assistant)
        {
            flush_turn(
                &mut opening_user_ts,
                &mut has_opening_user,
                &mut codex_turn,
                &mut turn_items,
                false,
                &mut entries,
            );
        }
        turn_items.push(row);
    }

    flush_turn(
        &mut opening_user_ts,
        &mut has_opening_user,
        &mut codex_turn,
        &mut turn_items,
        false,
        &mut entries,
    );
    entries
}

fn project_turn_body(
    provider: ProviderId,
    opening_user_ts: Option<u64>,
    has_opening_user: bool,
    items: Vec<HistoryRow>,
    cut_by_gap: bool,
    entries: &mut Vec<TimelineEntry>,
) {
    let Some(closing_idx) = items
        .iter()
        .rposition(|row| row.kind == HistoryItemKind::Assistant)
    else {
        append_timeline_tool_runs(provider, items, entries);
        return;
    };

    let has_verified_tools = items
        .iter()
        .any(|row| is_timeline_tool(row) && (row.kind == HistoryItemKind::ToolUse || combined_call(provider, row)));

    if !has_verified_tools {
        // Pure dialogue or orphaned output-only fixtures: do not fold into a
        // work summary; attach action bars only on turn-ending assistant rows.
        let total_len = items.len();
        for (idx, row) in items.into_iter().enumerate() {
            let is_turn_end_assistant = row.kind == HistoryItemKind::Assistant
                && (idx == closing_idx || !has_opening_user)
                && !is_known_mid_turn_claude_assistant(provider, &row);
            let has_trailing = idx == closing_idx && idx + 1 < total_len;
            let action_bar = (is_turn_end_assistant && !has_trailing).then(|| ActionBarMeta {
                branch_unavailable: (is_error_assistant(&row) || cut_by_gap)
                    && !is_explicit_turn_end_assistant(&row),
            });
            entries.push(TimelineEntry::Row { row, action_bar });
        }
        return;
    }

    // Partition `0..=closing_idx` right-to-left at every assistant message that
    // must remain visible in the main stream. A pre-closing assistant message
    // folds into the upcoming phase summary only when it matches the short
    // transitional commentary shape AND precedes at least one verified tool
    // before the next visible milestone. All non-closing visible milestones
    // stay completely clean (no action bar); only `closing_idx` carries the
    // single turn-tail action bar.
    let is_verified_tool = |row: &HistoryRow| {
        is_timeline_tool(row)
            && (row.kind == HistoryItemKind::ToolUse || combined_call(provider, row))
    };
    let mut milestones = vec![closing_idx];
    let mut next_milestone = closing_idx;
    for idx in (0..closing_idx).rev() {
        if items[idx].kind != HistoryItemKind::Assistant {
            continue;
        }
        let followed_by_verified_tool =
            items[idx + 1..next_milestone].iter().any(is_verified_tool);
        let foldable = followed_by_verified_tool
            && assistant_plain_text(&items[idx]).is_some_and(is_foldable_interim_reply);
        if !foldable {
            milestones.push(idx);
            next_milestone = idx;
        }
    }
    milestones.reverse();

    let mut items = items;
    let trailing = items.split_off(closing_idx + 1);
    let has_trailing = !trailing.is_empty();
    let milestone_count = milestones.len();
    let mut drain = items.into_iter();
    let mut consumed = 0usize;
    let mut tail_info: Option<(String, String, Option<u64>, bool)> = None;

    for (phase_idx, milestone_idx) in milestones.into_iter().enumerate() {
        let is_closing = phase_idx + 1 == milestone_count;
        let work_len = milestone_idx - consumed;
        let work_slice: Vec<HistoryRow> = drain.by_ref().take(work_len).collect();
        let milestone_row = drain.next().expect("milestone assistant row");
        consumed = milestone_idx + 1;

        if !work_slice.is_empty() {
            let milestone_ts = milestone_row.timestamp_ms;
            let earliest_ts = if phase_idx == 0 {
                opening_user_ts
            } else {
                None
            }
            .or_else(|| {
                work_slice
                    .iter()
                    .chain(std::iter::once(&milestone_row))
                    .filter_map(|r| r.timestamp_ms)
                    .min()
            });
            let latest_ts = milestone_ts
                .or_else(|| work_slice.iter().filter_map(|r| r.timestamp_ms).max());
            let duration_ms = bounded_turn_duration(earliest_ts, latest_ts);
            let phase_failed = is_error_assistant(&milestone_row);
            match build_turn_fold(provider, work_slice, duration_ms, phase_failed) {
                Ok(turn_fold) => entries.push(turn_fold),
                Err(unfolded) => append_timeline_tool_runs(provider, unfolded, entries),
            }
        }

        if is_closing {
            let suppress_mid_turn_bar = is_known_mid_turn_claude_assistant(provider, &milestone_row)
                || (cut_by_gap && has_trailing);
            let unavailable = is_error_assistant(&milestone_row)
                || has_trailing
                || (cut_by_gap && !is_explicit_turn_end_assistant(&milestone_row));
            if suppress_mid_turn_bar {
                entries.push(TimelineEntry::Row {
                    row: milestone_row,
                    action_bar: None,
                });
            } else if has_trailing {
                let copy_text = assistant_plain_text(&milestone_row)
                    .unwrap_or_default()
                    .to_owned();
                tail_info = Some((
                    milestone_row.id.clone(),
                    copy_text,
                    milestone_row.timestamp_ms,
                    unavailable,
                ));
                entries.push(TimelineEntry::Row {
                    row: milestone_row,
                    action_bar: None,
                });
            } else {
                entries.push(TimelineEntry::Row {
                    row: milestone_row,
                    action_bar: Some(ActionBarMeta {
                        branch_unavailable: unavailable,
                    }),
                });
            }
        } else {
            entries.push(TimelineEntry::Row {
                row: milestone_row,
                action_bar: None,
            });
        }
    }

    if has_trailing {
        append_timeline_tool_runs(provider, trailing, entries);
        if let Some((closing_id, copy_text, timestamp_ms, branch_unavailable)) = tail_info {
            let anchor_id = format!("{closing_id}:turn-tail");
            entries.push(TimelineEntry::TurnTail(TimelineTurnTail {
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
            }));
        }
    }
}

fn build_turn_fold(
    provider: ProviderId,
    candidates: Vec<HistoryRow>,
    duration_ms: Option<u64>,
    turn_failed: bool,
) -> Result<TimelineEntry, Vec<HistoryRow>> {
    if candidates.is_empty() {
        return Err(candidates);
    }
    let has_tool_use_rows = candidates
        .iter()
        .any(|row| row.kind == HistoryItemKind::ToolUse);
    let verified_calls: Vec<&HistoryRow> = candidates
        .iter()
        .filter(|row| row.kind == HistoryItemKind::ToolUse || combined_call(provider, row))
        .collect();
    if verified_calls.is_empty() {
        return Err(candidates);
    }

    let mut seen_calls = HashSet::new();
    let mut categories = Vec::new();
    let mut tool_calls = 0usize;
    let mut subagent_calls = 0usize;
    for row in &verified_calls {
        if !call_id(row).is_none_or(|id| seen_calls.insert(id)) {
            continue;
        }
        let category = historical_category(
            provider,
            row.payload["name"].as_str().unwrap_or_default(),
            &row.payload["input"],
        );
        categories.push(category);
        if category == Category::Subagents {
            subagent_calls += 1;
        } else {
            tool_calls += 1;
        }
    }
    // Count unmatched result rows (e.g. a result whose call fell outside the
    // scan window) when the provider emits combined result records rather than
    // separate ToolUse + ToolResult pairs.
    if !has_tool_use_rows {
        let extra_unmatched = candidates
            .iter()
            .filter(|row| {
                is_timeline_tool(row)
                    && row.kind == HistoryItemKind::ToolResult
                    && !combined_call(provider, row)
            })
            .count();
        tool_calls += extra_unmatched;
    }

    let mut failed_ids = HashSet::new();
    let mut failed_calls = 0usize;
    for row in candidates.iter().filter(|r| is_timeline_tool(r) && row_is_failed_tool(r)) {
        if call_id(row).is_none_or(|id| failed_ids.insert(id)) {
            failed_calls += 1;
        }
    }

    let interim_messages = candidates
        .iter()
        .filter(|row| row.kind == HistoryItemKind::Assistant)
        .count();

    let tool_only_rows: Vec<&HistoryRow> =
        candidates.iter().filter(|r| is_timeline_tool(r)).collect();
    let status = turn_fold_status(provider, &tool_only_rows, &verified_calls, turn_failed);
    let activity = GroupActivity::completed(categories);
    let stats = TurnFoldStats {
        duration_ms,
        tool_calls,
        subagent_calls,
        interim_messages,
        failed_calls,
        interrupted: status == ProcessGroupStatus::Interrupted,
    };

    Ok(TimelineEntry::TurnFold(TimelineTurnFold {
        members: candidates,
        activity,
        status,
        stats,
    }))
}

fn turn_fold_status(
    provider: ProviderId,
    tool_rows: &[&HistoryRow],
    calls: &[&HistoryRow],
    turn_failed: bool,
) -> ProcessGroupStatus {
    if turn_failed {
        return ProcessGroupStatus::Failed;
    }
    let mut confirmed = HashSet::new();
    let mut paired = HashSet::new();
    for row in tool_rows {
        if let Some(id) = call_id(row) {
            if explicit_success(row) || row_is_failed_tool(row) {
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
                || row_is_failed_tool(row)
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
                        id: "history:1569".into(),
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

            // Expected inside one user turn:
            // [0] u1
            // [1] Phase 1 TurnFold (43s, 2 tools)
            // [2] Phase 1 substantive reply WITHOUT action bar (0 buttons, 0 extra height)
            // [3] Phase 2 TurnFold (253s = 4m13s, 2 tools + 1 interim note + 1 failed)
            // [4] Closing reply WITH the single turn-tail action bar
            assert_eq!(entries.len(), 5, "provider={provider:?}");
            assert!(matches!(
                &entries[1],
                TimelineEntry::TurnFold(fold)
                    if fold.stats.tool_calls == 2
                        && fold.stats.interim_messages == 0
                        && fold.stats.duration_ms == Some(43_000)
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
                TimelineEntry::TurnFold(fold)
                    if fold.stats.tool_calls == 2
                        && fold.stats.interim_messages == 1
                        && fold.stats.failed_calls == 1
                        && fold.stats.duration_ms == Some(253_000)
            ));
            assert!(matches!(
                &entries[4],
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
}
