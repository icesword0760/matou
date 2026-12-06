#[path = "support/antigravity_fake_agent.rs"]
mod fake_agent;

use std::time::{Duration, Instant};

use agent_client_protocol::schema::ProtocolVersion;
use matou_native_runtime::conversation::{
    Adapter, ProviderId, StartSpec, antigravity::AntigravityAdapter,
};

fn adapter(scenario: &str) -> AntigravityAdapter {
    AntigravityAdapter::new(
        fake_agent::launch(scenario),
        StartSpec {
            provider: ProviderId::Antigravity,
            card_id: "acp-protocol-card".into(),
            generation: 3,
            cwd: std::env::current_dir().unwrap(),
        },
    )
}

fn initializes_with_capabilities() {
    let mut adapter = adapter("initialize");
    let response = adapter.initialize_for_test().unwrap();
    assert_eq!(response.protocol_version, ProtocolVersion::V1);
    assert_eq!(response.agent_info.unwrap().name, "matou-test-agent");
    assert!(response.agent_capabilities.load_session);
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
    adapter.shutdown().unwrap();
}

fn no_valid_initialize_response_is_an_error() {
    for (scenario, code) in [
        ("no-initialize", "initialize_timeout"),
        ("partial-initialize", "initialize_timeout"),
        ("wrong-version", "initialize_failed"),
        ("exit", "worker_gone"),
    ] {
        let mut adapter = adapter(scenario).with_startup_timeout(Duration::from_millis(500));
        let error = adapter.initialize_for_test().unwrap_err();
        assert_eq!(error.code, code, "{scenario}: {error}");
        assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
    }
}

fn poll_is_bounded_without_complete_frames() {
    for scenario in ["initialize", "partial-after-initialize"] {
        let mut adapter = adapter(scenario);
        adapter.initialize_for_test().unwrap();
        let start = Instant::now();
        assert!(adapter.poll(Duration::from_secs(3)).unwrap().is_empty());
        assert!(start.elapsed() < Duration::from_millis(200), "{scenario}");
        adapter.shutdown().unwrap();
    }
}

fn unexpected_process_exit_is_reported() {
    let mut adapter = adapter("exit-after-initialize");
    adapter.initialize_for_test().unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let error = loop {
        match adapter.poll(Duration::from_millis(100)) {
            Ok(events) => assert!(events.is_empty()),
            Err(error) => break error,
        }
        assert!(Instant::now() < deadline, "no exit error");
    };
    assert_eq!(error.code, "worker_gone");
    adapter.shutdown().unwrap();
}

fn main() {
    fake_agent::run_child_if_requested();
    fake_agent::run_tests(&[
        (
            "initializes_with_capabilities",
            initializes_with_capabilities,
        ),
        (
            "no_valid_initialize_response_is_an_error",
            no_valid_initialize_response_is_an_error,
        ),
        (
            "poll_is_bounded_without_complete_frames",
            poll_is_bounded_without_complete_frames,
        ),
        (
            "unexpected_process_exit_is_reported",
            unexpected_process_exit_is_reported,
        ),
    ]);
}
