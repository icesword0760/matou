use matou_native_runtime::conversation::{
    ConversationEvent, EventEnvelope, EventMeta, MessageRole, ProviderId, Timeline, TimelineGap,
    TimelineKind, ToolStatus,
};
use serde_json::json;

fn envelope(generation: u64, sequence: u64, event: ConversationEvent) -> EventEnvelope {
    EventEnvelope {
        meta: EventMeta {
            provider: ProviderId::Claude,
            card_id: "card".into(),
            session_id: "session".into(),
            generation,
            sequence,
        },
        event,
    }
}

fn delta(item: &str, text: &str) -> ConversationEvent {
    ConversationEvent::MessageDelta {
        turn_id: "turn".into(),
        item_id: item.into(),
        text: text.into(),
    }
}

fn done(item: &str, role: MessageRole, text: &str) -> ConversationEvent {
    ConversationEvent::MessageDone {
        turn_id: "turn".into(),
        item_id: item.into(),
        role,
        text: text.into(),
    }
}

#[test]
fn deltas_merge_by_identity_and_done_seals_the_item() {
    let mut timeline = Timeline::default();
    let first = envelope(1, 2, delta("answer", "甲"));
    timeline.apply(first.clone());
    let anchor = timeline.items()[0].id.clone();
    timeline.apply(envelope(1, 3, delta("answer", "乙")));
    timeline.apply(first);
    assert_eq!(timeline.items().len(), 1);
    assert_eq!(
        timeline.items()[0].kind,
        TimelineKind::AssistantText {
            text: "甲乙".into(),
            streaming: true
        }
    );

    timeline.apply(envelope(
        1,
        4,
        done("answer", MessageRole::Assistant, "甲乙丙"),
    ));
    timeline.apply(envelope(1, 5, delta("answer", "迟到的增量")));
    timeline.apply(envelope(
        1,
        6,
        done("answer", MessageRole::Assistant, "迟到的完整消息"),
    ));
    assert_eq!(timeline.items()[0].id, anchor);
    assert_eq!(timeline.items()[0].sequence, 2);
    assert_eq!(
        timeline.items()[0].kind,
        TimelineKind::AssistantText {
            text: "甲乙丙".into(),
            streaming: false
        }
    );

    timeline.apply(envelope(2, 2, delta("answer", "新一代")));
    assert_eq!(timeline.items().len(), 2);
    assert_ne!(timeline.items()[1].id, anchor);
    assert_eq!(timeline.anchor_after(&anchor), Some(1));
}

#[test]
fn late_text_and_tool_updates_keep_the_original_item_order() {
    let mut timeline = Timeline::default();
    timeline.apply(envelope(1, 4, delta("second", "新的消息")));
    timeline.apply(envelope(
        1,
        2,
        ConversationEvent::ToolStarted {
            activity: None,
            tool_id: "tool".into(),
            item_id: "tool-item".into(),
            name: "读取".into(),
            input: json!({"path": "报告"}),
        },
    ));
    timeline.apply(envelope(1, 3, delta("first", "乙")));
    timeline.apply(envelope(1, 1, delta("first", "甲")));
    timeline.apply(envelope(
        1,
        6,
        ConversationEvent::ToolOutput {
            tool_id: "tool".into(),
            chunk: "后".into(),
        },
    ));
    timeline.apply(envelope(
        1,
        5,
        ConversationEvent::ToolOutput {
            tool_id: "tool".into(),
            chunk: "先".into(),
        },
    ));
    timeline.apply(envelope(
        1,
        7,
        ConversationEvent::ToolEnded {
            tool_id: "tool".into(),
            status: ToolStatus::Succeeded,
            output: Some(json!("完成")),
        },
    ));

    let items = timeline.items();
    assert_eq!(
        items.iter().map(|item| item.sequence).collect::<Vec<_>>(),
        [1, 2, 4]
    );
    assert_eq!(
        items[0].kind,
        TimelineKind::AssistantText {
            text: "甲乙".into(),
            streaming: true
        }
    );
    let TimelineKind::Tool {
        name,
        status,
        detail,
        ..
    } = &items[1].kind
    else {
        panic!("expected the tool between the two text items");
    };
    assert_eq!(name, "读取");
    assert_eq!(*status, Some(ToolStatus::Succeeded));
    assert_eq!(detail.input, json!({"path": "报告"}));
    assert_eq!(detail.output, Some(json!("完成")));
    assert_eq!(detail.stream, "先后");
}

#[test]
fn compaction_and_paging_preserve_pre_compaction_history_and_report_known_gaps() {
    let mut timeline = Timeline::default();
    timeline.apply(envelope(
        1,
        1,
        done("original", MessageRole::User, "保留原文件"),
    ));
    timeline.insert_compaction_boundary(&envelope(1, 3, ConversationEvent::Ready).meta);
    timeline.insert_compaction_boundary(&envelope(1, 3, ConversationEvent::Ready).meta);
    timeline.apply(envelope(1, 7, delta("next", "待完成报告")));

    let gap = TimelineGap {
        generation: 1,
        first_sequence: 4,
        last_sequence: 6,
    };
    timeline.mark_gap(gap);
    let first = timeline.page(0, 2);
    assert_eq!(first.next_offset, Some(2));
    assert_eq!(
        first.items[0].kind,
        TimelineKind::UserText {
            text: "保留原文件".into()
        }
    );
    assert_eq!(first.items[1].kind, TimelineKind::CompactionBoundary);
    assert!(
        first.gaps.is_empty(),
        "a skipped sequence is not proof of missing history"
    );
    let boundary = first.items[1].id.clone();
    let second = timeline.page(first.next_offset.unwrap(), 2);
    assert_eq!(second.next_offset, None);
    assert_eq!(second.gaps, [gap]);
    assert_eq!(timeline.anchor_after(&boundary), Some(2));
    let second_id = second.items[0].id.clone();
    timeline.apply(envelope(1, 8, delta("next", "，请继续")));
    assert_eq!(timeline.page(2, 2).items[0].id, second_id);
    assert!(timeline.page(usize::MAX, 4).items.is_empty());
    assert_eq!(timeline.page(0, 0).next_offset, None);
}
