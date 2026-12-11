use matou_native_runtime::conversation::{
    ConversationEvent as Event, EventEnvelope, EventMeta, MessageRole,
    ProcessGroupStatus as Status, ProviderId, Timeline, TimelineGap, TimelineKind,
    ToolActivityMetadata, ToolStatus, TurnEndReason,
};
use serde_json::json;

fn apply(timeline: &mut Timeline, generation: u64, sequence: u64, event: Event) {
    timeline.apply(EventEnvelope {
        meta: EventMeta {
            provider: ProviderId::Claude,
            card_id: "card".into(),
            session_id: "session".into(),
            generation,
            sequence,
        },
        event,
    });
}

fn turn(id: &str) -> Event {
    Event::TurnStarted { turn_id: id.into() }
}

fn end(id: &str, reason: TurnEndReason, detail: Option<&str>) -> Event {
    Event::TurnEnded {
        turn_id: id.into(),
        reason,
        detail: detail.map(str::to_owned),
    }
}

fn tool(id: &str, name: &str) -> Event {
    Event::ToolStarted {
        tool_id: id.into(),
        item_id: format!("item-{id}"),
        name: name.into(),
        input: json!({}),
        activity: None,
    }
}

fn result(id: &str, status: ToolStatus) -> Event {
    Event::ToolEnded {
        tool_id: id.into(),
        status,
        output: Some(json!("full output")),
    }
}

fn delta(text: &str) -> Event {
    Event::MessageDelta {
        turn_id: "a".into(),
        item_id: "reply".into(),
        text: text.into(),
    }
}

fn message(turn: &str, id: &str, role: MessageRole, text: &str) -> Event {
    Event::MessageDone {
        turn_id: turn.into(),
        item_id: id.into(),
        role,
        text: text.into(),
    }
}

fn group<'a>(
    timeline: &'a Timeline,
    generation: u64,
    id: &str,
) -> Option<matou_native_runtime::conversation::ProcessGroup<'a>> {
    let item = timeline.items().iter().find(|item| {
        item.id.generation == generation
            && matches!(&item.kind, TimelineKind::Tool { tool_id, .. } if tool_id == id)
    })?;
    timeline.process_group_for(&item.id)
}

#[test]
fn splits_on_visible_reply_once_and_never_merges_distinct_turns() {
    let mut timeline = Timeline::default();
    for (index, event) in [
        turn("a"),
        message("a", "prompt", MessageRole::User, "run"),
        tool("read", "Read"),
        delta(" \n"),
        tool("search", "Grep"),
        result("read", ToolStatus::Succeeded),
        result("search", ToolStatus::Failed),
        delta("First phase"),
        tool("run", "Bash"),
        delta(" still the same reply"),
        tool("write", "Write"),
        message(
            "a",
            "reply",
            MessageRole::Assistant,
            "First phase still the same reply",
        ),
        result("run", ToolStatus::Succeeded),
        result("write", ToolStatus::Succeeded),
        end("a", TurnEndReason::Completed, None),
        turn("b"),
        tool("next", "Bash"),
    ]
    .into_iter()
    .enumerate()
    {
        apply(&mut timeline, 1, index as u64 + 1, event);
    }
    let first = group(&timeline, 1, "read").unwrap();
    let second = group(&timeline, 1, "run").unwrap();
    let next = group(&timeline, 1, "next").unwrap();
    assert_eq!(first.members.len(), 2);
    assert_eq!(first.id, group(&timeline, 1, "search").unwrap().id);
    assert_eq!(first.status, Status::Completed);
    assert_eq!(second.members.len(), 2);
    assert_eq!(second.status, Status::Completed);
    assert_ne!(first.id, second.id);
    assert_ne!(second.id, next.id);
    assert_eq!(next.status, Status::Running);
}

#[test]
fn keeps_identity_when_members_update_and_preserves_unknown_until_result() {
    let mut timeline = Timeline::default();
    apply(&mut timeline, 1, 2, tool("late", "Bash"));
    let id = group(&timeline, 1, "late").unwrap().id;
    apply(&mut timeline, 1, 1, turn("a"));
    apply(
        &mut timeline,
        1,
        5,
        end("a", TurnEndReason::Completed, None),
    );
    apply(&mut timeline, 1, 6, turn("b"));
    apply(&mut timeline, 1, 7, tool("current", "Bash"));
    apply(&mut timeline, 1, 3, tool("late", "Bash")); // same call, new envelope
    apply(
        &mut timeline,
        1,
        8,
        Event::ToolUpdated {
            tool_id: "late".into(),
            name: None,
            input: Some(json!({"command":"cargo test"})),
            activity: None,
        },
    );
    let late = group(&timeline, 1, "late").unwrap();
    assert_eq!(
        (late.id, late.status, late.members.len()),
        (id, Status::Unknown, 1)
    );
    let current_id = group(&timeline, 1, "current").unwrap().id;
    assert_ne!(current_id, id);
    apply(&mut timeline, 1, 9, result("late", ToolStatus::Succeeded));
    let late = group(&timeline, 1, "late").unwrap();
    assert_eq!(
        (late.id, late.status, late.members.len()),
        (id, Status::Completed, 1)
    );
    assert!(matches!(
        &timeline.item(&late.members[0].item_id).unwrap().kind,
        TimelineKind::Tool { detail, .. } if detail.input["command"] == "cargo test"
    ));
    assert_eq!(group(&timeline, 1, "current").unwrap().id, current_id);
}

#[test]
fn reorders_late_boundaries_and_settles_a_result_delivered_before_its_start() {
    let mut timeline = Timeline::default();
    apply(&mut timeline, 1, 1, tool("before", "Read"));
    apply(&mut timeline, 1, 5, result("after", ToolStatus::Succeeded));
    apply(&mut timeline, 1, 4, tool("after", "Bash"));
    let id = group(&timeline, 1, "before").unwrap().id;
    apply(&mut timeline, 1, 3, delta(" content"));
    apply(
        &mut timeline,
        1,
        7,
        end("a", TurnEndReason::Completed, None),
    );
    let before = group(&timeline, 1, "before").unwrap();
    let after = group(&timeline, 1, "after").unwrap();
    let after_id = after.id;
    assert_eq!(before.id, id);
    assert_ne!(before.id, after.id);
    assert_eq!(after.members.len(), 1);
    assert_eq!(after.status, Status::Completed);
    assert_eq!(before.status, Status::Unknown);
    apply(&mut timeline, 1, 2, delta("earlier"));
    assert_eq!(group(&timeline, 1, "after").unwrap().id, after_id);
}

#[test]
fn request_cards_replace_the_exact_tool_and_keep_surrounding_groups_separate() {
    let mut timeline = Timeline::default();
    for (sequence, event) in [
        (1, tool("ordinary", "Read")),
        (2, tool("approved", "Bash")),
        (
            3,
            Event::ApprovalRequested {
                request_id: "request-1".into(),
                tool_id: Some("approved".into()),
                tool: "Bash".into(),
                input: json!({}),
                options: vec![],
                supports_updated_input: false,
            },
        ),
        (4, tool("question", "AskUserQuestion")),
        (
            5,
            Event::QuestionRequested {
                request_id: "request-2".into(),
                tool_id: Some("question".into()),
                questions: vec![],
                cancel_supported: true,
            },
        ),
        (6, tool("ordinary-2", "Bash")),
        (7, result("approved", ToolStatus::Succeeded)),
        (
            8,
            Event::ApprovalRequested {
                request_id: "request-3".into(),
                tool_id: Some("start-after-request".into()),
                tool: "Bash".into(),
                input: json!({}),
                options: vec![],
                supports_updated_input: false,
            },
        ),
        (9, tool("start-after-request", "Bash")),
    ] {
        apply(&mut timeline, 1, sequence, event);
    }
    for id in ["approved", "question", "start-after-request"] {
        let item = timeline
            .items()
            .iter()
            .find(|item| item.id.native_id == format!("item-{id}"))
            .unwrap();
        assert!(timeline.tool_is_represented_by_request(&item.id));
        assert!(timeline.process_group_for(&item.id).is_none());
    }
    let first = group(&timeline, 1, "ordinary").unwrap();
    let second = group(&timeline, 1, "ordinary-2").unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!((first.members.len(), second.members.len()), (1, 1));
}

#[test]
fn keeps_failure_and_stop_reasons_with_the_terminal_process_without_using_tool_output() {
    for (reason, state) in [
        (TurnEndReason::Failed, Status::Failed),
        (TurnEndReason::Interrupted, Status::Interrupted),
    ] {
        let mut timeline = Timeline::default();
        for (sequence, event) in [
            (1, turn("a")),
            (2, tool("first", "Read")),
            (3, result("first", ToolStatus::Succeeded)),
            (4, delta("phase reply")),
            (5, tool("last", "Bash")),
            (
                6,
                Event::BackgroundTaskStarted {
                    task_id: "background".into(),
                    parent_turn_id: "a".into(),
                },
            ),
            (
                7,
                Event::Error {
                    code: "specific".into(),
                    message: "separate error row".into(),
                    retryable: false,
                },
            ),
            (
                8,
                end("a", reason, Some("  Operation\n\t stopped working  ")),
            ),
            (9, result("last", ToolStatus::Failed)),
        ] {
            apply(&mut timeline, 1, sequence, event);
        }
        assert_eq!(
            group(&timeline, 1, "first").unwrap().status,
            Status::Completed
        );
        let last = group(&timeline, 1, "last").unwrap();
        assert_eq!(last.status, state);
        assert_eq!(last.reason, Some("Operation stopped working"));
    }
}

#[test]
fn late_native_result_supersedes_the_local_stop_with_the_same_sequence() {
    let mut timeline = Timeline::default();
    apply(&mut timeline, 1, 1, turn("a"));
    apply(&mut timeline, 1, 2, tool("first", "Bash"));
    let local = Event::TurnStoppedLocally {
        turn_id: "a".into(),
    };
    apply(&mut timeline, 1, 3, local.clone());
    assert_eq!(
        group(&timeline, 1, "first").unwrap().status,
        Status::Interrupted
    );
    let native = end("a", TurnEndReason::Failed, Some("Authoritative failure"));
    apply(&mut timeline, 1, 3, native.clone());
    apply(&mut timeline, 1, 3, native);
    apply(&mut timeline, 1, 3, local);
    let group = group(&timeline, 1, "first").unwrap();
    assert_eq!(group.status, Status::Failed);
    assert_eq!(group.reason, Some("Authoritative failure"));
    assert_eq!(group.members.len(), 1);
}

#[test]
fn splits_at_live_source_seams_compaction_and_recovered_gaps() {
    let mut timeline = Timeline::default();
    let Event::ToolStarted {
        tool_id,
        item_id,
        name,
        input,
        ..
    } = tool("replayed", "Read")
    else {
        unreachable!()
    };
    apply(
        &mut timeline,
        1,
        1,
        Event::ToolStarted {
            tool_id,
            item_id,
            name,
            input,
            activity: Some(ToolActivityMetadata {
                replay: true,
                ..ToolActivityMetadata::default()
            }),
        },
    );
    apply(&mut timeline, 1, 2, tool("live", "Read"));
    apply(&mut timeline, 1, 3, Event::CompactionBoundary);
    apply(&mut timeline, 1, 4, tool("compacted", "Bash"));
    apply(&mut timeline, 1, 8, tool("recovered", "Read"));
    timeline.mark_gap(TimelineGap {
        generation: 1,
        first_sequence: 5,
        last_sequence: 7,
    });
    apply(&mut timeline, 2, 1, Event::Ready);
    apply(&mut timeline, 2, 2, tool("recovered", "Read"));
    assert!(group(&timeline, 1, "replayed").is_none());
    let ids = [
        (1, "live"),
        (1, "compacted"),
        (1, "recovered"),
        (2, "recovered"),
    ];
    let groups: std::collections::HashSet<_> = ids
        .into_iter()
        .map(|(generation, id)| group(&timeline, generation, id).unwrap().id)
        .collect();
    assert_eq!(groups.len(), 4);
    assert_eq!(
        group(&timeline, 1, "recovered").unwrap().status,
        Status::Unknown
    );
    assert_eq!(
        group(&timeline, 2, "recovered").unwrap().status,
        Status::Running
    );
}
