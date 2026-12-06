use matou_native_runtime::conversation::{
    EventMeta, PendingRequest, ProviderId, RequestError, RequestKind, RequestRegistry, RequestState,
};

fn request(id: &str, generation: u64) -> PendingRequest {
    PendingRequest {
        request_id: id.into(),
        meta: EventMeta {
            provider: ProviderId::Claude,
            card_id: "card-a".into(),
            session_id: "session-a".into(),
            generation,
            sequence: 1,
        },
        kind: RequestKind::Approval {
            tool: "Edit".into(),
            input: serde_json::json!({}),
            options: vec![],
        },
        state: RequestState::Pending,
    }
}

#[test]
fn same_id_in_new_generation_expires_the_old_request_and_rejects_its_answer() {
    let mut registry = RequestRegistry::default();
    let old = request("r1", 1);
    let current = request("r1", 2);
    registry.insert(old.clone()).unwrap();
    registry.begin_response("r1", &old.meta).unwrap();
    registry.insert(current.clone()).unwrap();
    assert_eq!(registry.state("r1", 1), Some(RequestState::Expired));
    assert_eq!(registry.state("r1", 2), Some(RequestState::Pending));
    assert_eq!(registry.pending(), vec![&current]);
    assert_eq!(
        registry.begin_response("r1", &old.meta),
        Err(RequestError::StaleGeneration)
    );
    assert_eq!(
        registry.acknowledge("r1", &old.meta),
        Err(RequestError::StaleGeneration)
    );
    assert_eq!(
        registry.mark_delivery_unknown("r1", &old.meta),
        Err(RequestError::StaleGeneration)
    );
    registry.begin_response("r1", &current.meta).unwrap();
    assert_eq!(
        registry.begin_response("r1", &current.meta),
        Err(RequestError::AlreadyResponding)
    );
}

#[test]
fn expire_generation_only_expires_unresolved_requests_in_that_generation() {
    let mut registry = RequestRegistry::default();
    let answered = request("acknowledged", 1);
    registry.insert(answered.clone()).unwrap();
    registry
        .begin_response("acknowledged", &answered.meta)
        .unwrap();
    registry
        .acknowledge("acknowledged", &answered.meta)
        .unwrap();
    registry.insert(request("pending", 1)).unwrap();
    registry.insert(request("other", 2)).unwrap();

    assert_eq!(registry.expire_generation(1), vec!["pending".to_string()]);
    assert_eq!(registry.state("pending", 1), Some(RequestState::Expired));
    assert_eq!(
        registry.state("acknowledged", 1),
        Some(RequestState::Acknowledged)
    );
    assert_eq!(registry.state("other", 2), Some(RequestState::Pending));
    assert!(registry.expire_generation(1).is_empty());
}

#[test]
fn duplicate_and_wrong_identity_cannot_authorize_a_request() {
    let mut registry = RequestRegistry::default();
    let request = request("r1", 1);
    registry.insert(request.clone()).unwrap();
    let mut replay = request.clone();
    replay.meta.sequence += 1;
    assert_eq!(
        registry.insert(replay.clone()),
        Err(RequestError::Duplicate)
    );
    assert!(registry.begin_response("r1", &replay.meta).is_err());
    assert_eq!(registry.pending(), vec![&request]);

    let mut wrong_card = request.meta.clone();
    wrong_card.card_id = "card-b".into();
    assert!(registry.begin_response("r1", &wrong_card).is_err());
    assert_eq!(registry.pending(), vec![&request]);
}

#[test]
fn a_response_with_unknown_delivery_is_never_automatically_retried() {
    let mut registry = RequestRegistry::default();
    let request = request("r1", 1);
    registry.insert(request.clone()).unwrap();
    registry.begin_response("r1", &request.meta).unwrap();
    registry.mark_delivery_unknown("r1", &request.meta).unwrap();
    assert_eq!(registry.state("r1", 1), Some(RequestState::DeliveryUnknown));
    assert_eq!(
        registry.begin_response("r1", &request.meta),
        Err(RequestError::NotPending)
    );
}
