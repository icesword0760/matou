#![cfg(feature = "conversation-fake")]

use std::time::Duration;

use matou_native_runtime::conversation::{
    Adapter, ConversationEvent, ProviderId, StartSpec, TurnEndReason,
    fake::{FakeAdapter, controller_contract},
};

#[test]
fn ready_binds_to_the_card_and_send_forwards_the_complete_input() {
    controller_contract::ready_binds_to_the_card_and_send_forwards_the_complete_input();
}

#[test]
fn poll_deduplicates_source_sequences_without_losing_out_of_order_items() {
    controller_contract::poll_deduplicates_source_sequences_without_losing_out_of_order_items();
}

#[test]
fn stop_expires_pending_approval_before_the_adapter_can_be_interrupted() {
    controller_contract::stop_expires_pending_approval_before_the_adapter_can_be_interrupted();
}

#[test]
fn approval_checks_generation_and_full_identity_before_delivering_once() {
    controller_contract::approval_checks_generation_and_full_identity_before_delivering_once();
}

#[test]
fn question_answers_are_delivered_only_to_the_matching_request() {
    controller_contract::question_answers_are_delivered_only_to_the_matching_request();
}

#[test]
fn mode_selection_is_locked_while_the_engine_is_live() {
    controller_contract::mode_selection_is_locked_while_the_engine_is_live();
}

#[test]
fn fake_interrupt_ends_the_active_turn_with_its_original_identity() {
    let mut fake = FakeAdapter::scripted(vec![ConversationEvent::TurnStarted {
        turn_id: "turn-a".into(),
    }]);
    fake.set_generation(8);
    let session_id = fake
        .start(StartSpec {
            provider: ProviderId::Claude,
            card_id: "card-a".into(),
            generation: 8,
            cwd: ".".into(),
        })
        .unwrap();
    let initial = fake.poll(Duration::ZERO).unwrap();
    assert_eq!(initial[0].event, ConversationEvent::Ready);
    assert_eq!(initial[1].meta.sequence, 1);

    fake.interrupt().unwrap();
    let events = fake.poll(Duration::ZERO).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].event,
        ConversationEvent::TurnEnded {
            turn_id: "turn-a".into(),
            reason: TurnEndReason::Interrupted,
        }
    );
    assert_eq!(events[0].meta.provider, ProviderId::Claude);
    assert_eq!(events[0].meta.card_id, "card-a");
    assert_eq!(events[0].meta.session_id, session_id);
    assert_eq!(events[0].meta.generation, 8);
    assert_eq!(events[0].meta.sequence, 2);
}
