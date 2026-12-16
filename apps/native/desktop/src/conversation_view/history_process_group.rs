use std::collections::HashSet;

use matou_native_runtime::conversation::{
    ProcessGroupStatus, ProviderId,
    history::{HistoryItemKind, HistoryRow},
};

use super::process_group::{GroupActivity, historical_category};

pub(super) enum HistoryEntry {
    Row(HistoryRow),
    Group(HistoryProcessGroup),
}

pub(super) struct HistoryProcessGroup {
    pub(super) members: Vec<HistoryRow>,
    pub(super) activity: GroupActivity,
    pub(super) status: ProcessGroupStatus,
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
}
