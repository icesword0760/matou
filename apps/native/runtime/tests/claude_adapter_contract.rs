use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, ConversationEvent, EventEnvelope, ProviderId, SendInput, SendIntent, StartSpec,
    claude::{ClaudeAdapter, ClaudeLaunch},
};
use serde_json::Value;

const RESUME_ID: &str = "aa000000-0000-4000-8000-000000000001";
const TIMEOUT: Duration = Duration::from_secs(3);

struct Fixture {
    _directory: tempfile::TempDir,
    log: PathBuf,
    spec: StartSpec,
    launch: ClaudeLaunch,
}

impl Fixture {
    fn new(scenario: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let log = cwd.join("frames.jsonl");
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/claude");
        let script = fixtures.join("fake-claude.cjs");
        let executable_name = if cfg!(windows) { "node.exe" } else { "node" };
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|directory| directory.join(executable_name))
            .find(|file| file.is_file())
            .expect("Node.js is required for the offline Claude fixture");
        #[cfg(unix)]
        let (executable, args) = (
            PathBuf::from("/bin/sh"),
            vec![fixtures.join("fake-claude.sh").into_os_string()],
        );
        #[cfg(windows)]
        let (executable, args) = (node.clone(), vec![script.clone().into_os_string()]);
        let mut launch = ClaudeLaunch {
            executable,
            args,
            inherit_env: false,
            env: [
                ("MATOU_FIXTURE_SCENARIO", OsStr::new(scenario)),
                ("MATOU_FIXTURE_LOG", log.as_os_str()),
                ("MATOU_FIXTURE_NODE", node.as_os_str()),
                ("MATOU_FIXTURE_SCRIPT", script.as_os_str()),
                ("MATOU_FIXTURE_SETTING", OsStr::new("fixture-setting")),
                ("ANTHROPIC_BASE_URL", OsStr::new("https://fixture.invalid")),
                ("ANTHROPIC_AUTH_TOKEN", OsStr::new("fixture-token")),
                ("ANTHROPIC_API_KEY", OsStr::new("fixture-key")),
                ("CLAUDE_CONFIG_DIR", cwd.as_os_str()),
            ]
            .into_iter()
            .map(|(key, value)| (OsString::from(key), value.to_owned()))
            .collect(),
        };
        // Windows needs its own system DLLs even with the fixture environment cleared.
        if let Some(root) = std::env::var_os("SystemRoot") {
            launch.env.insert("SystemRoot".into(), root);
        }
        let spec = StartSpec {
            provider: ProviderId::Claude,
            card_id: "card-fixture".into(),
            generation: 3,
            cwd,
        };
        Self {
            _directory: directory,
            log,
            spec,
            launch,
        }
    }

    fn adapter(&self) -> ClaudeAdapter {
        ClaudeAdapter::new(self.launch.clone(), self.spec.clone())
            .with_timeouts(TIMEOUT, Duration::from_millis(200))
    }

    fn received(&self) -> Vec<Value> {
        fs::read_to_string(&self.log)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn send(adapter: &mut impl Adapter, text: &str) {
    adapter
        .send(SendInput {
            text: text.into(),
            attachments: vec![],
            intent: SendIntent::NewTurn,
        })
        .unwrap();
}

fn collect_until(
    adapter: &mut impl Adapter,
    done: impl Fn(&ConversationEvent) -> bool,
) -> Vec<EventEnvelope> {
    let deadline = Instant::now() + TIMEOUT;
    let mut events = Vec::new();
    while Instant::now() < deadline {
        events.extend(adapter.poll(Duration::from_millis(50)).unwrap());
        if events.iter().any(|event| done(&event.event)) {
            return events;
        }
    }
    panic!("fixture event not received: {events:?}");
}

#[test]
fn start_waits_for_matching_initialize_then_exposes_catalog_and_identity() {
    let fixture = Fixture::new("normal");
    let mut adapter = fixture.adapter();
    let id = adapter.start(fixture.spec.clone()).unwrap();
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 4);
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event, ConversationEvent::Ready);
    assert_eq!(events[0].meta.session_id, id);
    assert_eq!(events[0].meta.generation, 3);
    assert_eq!(adapter.list_commands()[0].name, "compact");
    assert_eq!(
        adapter.initialization().unwrap()["models"][0]["value"],
        "default"
    );
    let received = fixture.received();
    assert_eq!(received.len(), 2, "startup must send no user input");
    assert_eq!(received[0]["args"][9], "--session-id");
    assert_eq!(received[0]["args"][10], id);
    assert_eq!(received[1]["request"]["subtype"], "initialize");

    send(&mut adapter, "第一行\n第二行");
    let events = collect_until(&mut adapter, |event| {
        matches!(event, ConversationEvent::TurnEnded { .. })
    });
    assert!(events.iter().any(|item| matches!(&item.event, ConversationEvent::MessageDelta { text, .. } if text == "第一行\n第二行")));
    assert!(events.iter().any(|item| matches!(&item.event, ConversationEvent::MessageDone { text, .. } if text == "第一行\n第二行")));
    assert_eq!(adapter.capabilities(), &["interrupt_receipt_v1"]);
    assert_eq!(
        fixture.received()[2]["message"]["content"],
        "第一行\n第二行"
    );
}

#[test]
fn resume_reads_the_same_provider_session_id() {
    let fixture = Fixture::new("normal");
    let mut adapter = fixture.adapter();
    assert_eq!(adapter.resume(RESUME_ID.into()).unwrap(), RESUME_ID);
    let events = adapter.poll(Duration::ZERO).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].meta.session_id, RESUME_ID);
    assert_eq!(adapter.capabilities(), &["interrupt_receipt_v1"]);
    assert_eq!(fixture.received()[0]["args"][9], "--resume");
    assert_eq!(fixture.received()[0]["args"][10], RESUME_ID);
}

#[test]
fn system_and_unrelated_ack_cannot_publish_ready() {
    let fixture = Fixture::new("no-init");
    let mut adapter = fixture
        .adapter()
        .with_timeouts(Duration::from_millis(400), TIMEOUT);
    assert_eq!(
        adapter.start(fixture.spec.clone()).unwrap_err().code,
        "timeout"
    );
    assert!(adapter.poll(Duration::ZERO).unwrap_or_default().is_empty());
    assert_eq!(fixture.received().len(), 2);
}

#[test]
fn validates_early_and_first_turn_session_metadata() {
    let fixture = Fixture::new("wrong-early-session");
    let mut adapter = fixture.adapter();
    assert_eq!(
        adapter.start(fixture.spec.clone()).unwrap_err().code,
        "session_mismatch"
    );
    let fixture = Fixture::new("wrong-turn-session");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    send(&mut adapter, "fixture input");
    assert_eq!(poll_error(&mut adapter), "session_mismatch");
}

fn poll_error(adapter: &mut impl Adapter) -> String {
    let deadline = Instant::now() + TIMEOUT;
    while Instant::now() < deadline {
        if let Err(error) = adapter.poll(Duration::from_millis(50)) {
            return error.code;
        }
    }
    panic!("fixture process error not received");
}

#[test]
fn empty_pipe_and_half_a_frame_keep_poll_bounded() {
    for scenario in ["normal", "partial"] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        adapter.start(fixture.spec.clone()).unwrap();
        adapter.poll(Duration::ZERO).unwrap();
        let start = Instant::now();
        assert!(adapter.poll(Duration::from_millis(20)).unwrap().is_empty());
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "{scenario}: {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn process_exit_is_an_adapter_error_before_or_after_ready() {
    let fixture = Fixture::new("exit-before-init");
    let mut adapter = fixture.adapter();
    assert_eq!(
        adapter.start(fixture.spec.clone()).unwrap_err().code,
        "process_exited"
    );
    let fixture = Fixture::new("exit-after-init");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    send(&mut adapter, "exit after input");
    assert_eq!(poll_error(&mut adapter), "process_exited");
}

#[test]
fn recovers_after_bad_and_blank_lines_without_losing_the_root_result() {
    let fixture = Fixture::new("bad-then-good");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    send(&mut adapter, "fixture input");
    let events = collect_until(&mut adapter, |event| {
        matches!(event, ConversationEvent::TurnEnded { .. })
    });
    assert_eq!(events.iter().filter(|item| matches!(&item.event, ConversationEvent::Error { code, .. } if code == "invalid_frame")).count(), 1);
}
