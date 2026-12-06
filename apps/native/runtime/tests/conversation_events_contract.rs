use matou_native_runtime::conversation::{
    ConversationEvent, EventEnvelope, EventMeta, ProviderId, ToolStatus,
};

fn meta(sequence: u64) -> EventMeta {
    EventMeta {
        provider: ProviderId::Claude,
        card_id: "card-a".into(),
        session_id: "session-a".into(),
        generation: 2,
        sequence,
    }
}

#[test]
fn envelope_keeps_identity_sequence_and_message_item() {
    let envelope = EventEnvelope {
        meta: meta(7),
        event: ConversationEvent::MessageDelta {
            turn_id: "turn-a".into(),
            item_id: "message-b".into(),
            text: "你好".into(),
        },
    };

    let encoded = serde_json::to_value(&envelope).unwrap();
    let decoded: EventEnvelope = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(decoded, envelope);

    for identity in [
        "provider",
        "card_id",
        "session_id",
        "generation",
        "sequence",
    ] {
        let mut incomplete = encoded.clone();
        incomplete["meta"].as_object_mut().unwrap().remove(identity);
        assert!(serde_json::from_value::<EventEnvelope>(incomplete).is_err());
    }

    let mut incomplete = encoded;
    incomplete["event"]["MessageDelta"]
        .as_object_mut()
        .unwrap()
        .remove("item_id");
    assert!(serde_json::from_value::<EventEnvelope>(incomplete).is_err());
}

#[test]
fn background_task_lifecycle_keeps_its_own_identity() {
    let events = [
        ConversationEvent::BackgroundTaskStarted {
            task_id: "background-a".into(),
            parent_turn_id: "turn-a".into(),
        },
        ConversationEvent::BackgroundTaskEnded {
            task_id: "background-a".into(),
            status: ToolStatus::Succeeded,
        },
    ];
    for (sequence, event) in events.into_iter().enumerate() {
        let envelope = EventEnvelope {
            meta: meta(sequence as u64),
            event,
        };
        let encoded = serde_json::to_string(&envelope).unwrap();
        assert_eq!(
            serde_json::from_str::<EventEnvelope>(&encoded).unwrap(),
            envelope
        );
    }
}
