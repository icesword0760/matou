#![cfg(feature = "conversation-fake")]

use std::{collections::BTreeMap, path::PathBuf, time::{Duration, Instant}};

use matou_native_runtime::conversation::{
    Adapter, ConversationEvent, EventMeta, ProviderId, SendInput, SendIntent, StartSpec,
    dsh::{DshAdapter, DshLaunch},
};
use serde_json::Value;

fn fixture(mode: Option<&str>) -> DshLaunch {
    let mut env = BTreeMap::new();
    if let Some(mode) = mode {
        env.insert("MATOU_DSH_FIXTURE_MODE".into(), mode.into());
    }
    DshLaunch::new(
        "node",
        vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/dsh/fake-dsh.cjs")
                .into(),
        ],
    )
    .with_environment(env)
    .with_provider_model("deepseek-official", "fixture-model")
}

fn spec() -> StartSpec {
    StartSpec {
        provider: ProviderId::Dsh,
        card_id: "dsh-card".into(),
        generation: 4,
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    }
}

#[test]
fn starts_sdk_profile_initializes_and_emits_ready_with_complete_identity() {
    let mut adapter = DshAdapter::new(fixture(None), spec());
    let session_id = adapter.start(spec()).unwrap();
    assert!(!session_id.is_empty());
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert!(matches!(events.as_slice(), [event] if matches!(event.event, ConversationEvent::Ready)));
    let ready = &events[0].meta;
    assert_eq!(ready.provider, ProviderId::Dsh);
    assert_eq!(ready.card_id, "dsh-card");
    assert_eq!(ready.session_id, session_id);
    assert_eq!(ready.generation, 4);
    assert_eq!(adapter.initialization().unwrap()["serverInfo"]["name"], "fixture-dsh-sdk");
    adapter.shutdown().unwrap();
}

#[test]
fn rejects_initialization_without_server_identity_and_never_emits_ready() {
    let mut adapter = DshAdapter::new(fixture(Some("missing-server-info")), spec());
    let error = adapter.start(spec()).unwrap_err();
    assert_eq!(error.code, "invalid_initialization");
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
}

#[test]
fn empty_or_partial_output_returns_within_bounded_poll() {
    let mut adapter = DshAdapter::new(fixture(Some("partial")), spec())
        .with_timeouts(Duration::from_millis(300), Duration::from_millis(100));
    let started = Instant::now();
    let error = adapter.start(spec()).unwrap_err();
    assert!(started.elapsed() < Duration::from_millis(500));
    assert!(matches!(error.code.as_str(), "invalid_frame" | "process_exited" | "initialize_timeout"));
}

#[test]
fn ready_adapter_accepts_a_new_prompt_without_using_real_dsh() {
    let mut adapter = DshAdapter::new(fixture(None), spec());
    let session_id = adapter.start(spec()).unwrap();
    let receipt = adapter
        .send(SendInput {
            text: "fixture input".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        })
        .unwrap();
    assert!(receipt.accepted);
    assert_eq!(receipt.destination, matou_native_runtime::conversation::SendDestination::NewTurn);
    assert_eq!(adapter.session_id(), Some(session_id.as_str()));
    adapter.shutdown().unwrap();
}

#[allow(dead_code)]
fn _meta_is_public_for_later_tasks(meta: &EventMeta) -> &str {
    &meta.session_id
}

#[allow(dead_code)]
fn _value_is_importable(value: &Value) -> bool {
    value.is_object()
}
