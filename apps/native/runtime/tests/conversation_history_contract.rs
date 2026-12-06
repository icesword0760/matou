use std::{fs, io::Write as _};

use matou_native_runtime::conversation::history::{
    ClaudeHistory, ConversationHistory, HistoryGapKind, HistoryItemKind, HistoryOffset,
};
use tempfile::tempdir;

const TRANSCRIPT: &str = concat!(
    "{\"type\":\"user\",\"uuid\":\"original\",\"message\":{\"content\":\"保留原文件\"}}\n",
    "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"先读取\"},{\"type\":\"tool_use\",\"id\":\"tool-1\",\"name\":\"Read\",\"input\":{\"file_path\":\"记录.txt\"}}]}}\n",
    "{\"type\":\"permission_decision\",\"request_id\":\"approval-1\",\"tool_use_id\":\"tool-1\",\"decision\":\"allow\"}\n",
    "{\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"tool-1\",\"content\":\"原始结果\"}]}}\n",
    "{\"type\":\"system\",\"subtype\":\"compact_boundary\",\"compactMetadata\":{\"trigger\":\"auto\"}}\n",
    "{\"type\":\"user\",\"isCompactSummary\":true,\"message\":{\"content\":\"压缩摘要\"}}\n",
    "{\"type\":\"assistant\",\"message\":{\"content\":\"压缩后回复\"}}\n",
);

#[test]
fn pages_preserve_original_constraints_tools_decisions_and_compaction() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fixture.jsonl");
    fs::write(&path, TRANSCRIPT).unwrap();
    let history = ClaudeHistory::new(&path);
    let end = history.tail_offset().unwrap();

    let first = history.read_range(HistoryOffset::default(), end, 2);
    assert_eq!(first.items[0].payload, "保留原文件");
    assert_eq!(first.items[1].payload, "先读取");
    assert!(first.gaps.is_empty());

    let second = history.read_range(first.next_offset, end, 3);
    assert_eq!(
        second
            .items
            .iter()
            .map(|item| item.kind)
            .collect::<Vec<_>>(),
        [
            HistoryItemKind::ToolUse,
            HistoryItemKind::Approval,
            HistoryItemKind::ToolResult
        ],
    );
    assert_eq!(second.items[0].payload["id"], "tool-1");
    assert_eq!(second.items[1].payload["decision"], "allow");
    assert_eq!(second.items[2].payload["content"], "原始结果");

    let rest = history.read_range(second.next_offset, end, 20);
    assert_eq!(rest.next_offset, end);
    assert_eq!(rest.items[0].kind, HistoryItemKind::Compaction);
    assert_eq!(rest.items[1].kind, HistoryItemKind::CompactionSummary);
    assert_eq!(rest.items[2].payload, "压缩后回复");

    let snapshot = history.read_range(HistoryOffset::default(), end, 30);
    let paged = first
        .items
        .into_iter()
        .chain(second.items)
        .chain(rest.items);
    assert_eq!(paged.collect::<Vec<_>>(), snapshot.items);
}

#[test]
fn a_bad_or_oversized_record_reports_its_range_and_later_messages_survive() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fixture.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    writeln!(file, "broken-json").unwrap();
    file.write_all(&vec![b'x'; 2 * 1024 * 1024]).unwrap();
    writeln!(file, "\n{TRANSCRIPT}").unwrap();

    let history = ClaudeHistory::new(&path);
    let end = history.tail_offset().unwrap();
    let page = history.read_range(HistoryOffset::default(), end, 30);
    assert_eq!(page.gaps[0].kind, HistoryGapKind::CorruptRecord);
    assert_eq!(page.gaps[1].kind, HistoryGapKind::OversizedRecord);
    assert_eq!(page.gaps[0].start.byte, 0);
    assert_eq!(page.gaps[0].end.byte, 12);
    assert_eq!(page.items.last().unwrap().payload, "压缩后回复");
    assert_eq!(page.next_offset, end);

    fs::remove_file(&path).unwrap();
    let missing = history.read_range(HistoryOffset::default(), end, 30);
    assert_eq!(missing.gaps[0].kind, HistoryGapKind::MissingTranscript);
    assert!(history.tail_offset().is_err());
}

#[test]
fn a_snapshot_excludes_later_appends_and_a_partial_record_is_read_after_it_finishes() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fixture.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    file.write_all(TRANSCRIPT.as_bytes()).unwrap();
    let history = ClaudeHistory::new(&path);
    let start = history.tail_offset().unwrap();
    write!(file, r#"{{"type":"assistant","message":{{"content":"增量"#).unwrap();
    assert_eq!(history.tail_offset().unwrap(), start);
    writeln!(file, r#"对话"}}}}"#).unwrap();
    let end = history.tail_offset().unwrap();
    let page = history.read_range(start, end, 10);
    assert!(page.gaps.is_empty());
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].payload, "增量对话");
    assert_eq!(page.next_offset, end);
    assert!(history.read_range(start, start, 10).items.is_empty());
}

#[test]
fn an_explicit_approval_record_without_a_recorded_decision_leaves_a_gap() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("fixture.jsonl");
    fs::write(
        &path,
        "{\"type\":\"permission_decision\",\"request_id\":\"approval-missing\",\"tool\":\"Read\"}\n",
    )
    .unwrap();
    let history = ClaudeHistory::new(&path);
    let page = history.read_range(HistoryOffset::default(), history.tail_offset().unwrap(), 20);
    assert_eq!(page.items[0].kind, HistoryItemKind::Approval);
    assert_eq!(
        page.gaps[0].kind,
        HistoryGapKind::ApprovalDecisionUnavailable
    );
}
