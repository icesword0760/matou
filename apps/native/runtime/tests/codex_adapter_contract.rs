use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, ConversationEvent, ProviderId, StartSpec,
    codex::{CodexAdapter, CodexLaunch},
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_millis(60);
const STARTUP: Duration = Duration::from_millis(750);

struct Fixture {
    dir: PathBuf,
    spec: StartSpec,
    launch: CodexLaunch,
}

impl Fixture {
    fn new(scenario: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "matou-codex-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|path| path.join(if cfg!(windows) { "node.exe" } else { "node" }))
            .find(|path| path.is_absolute() && path.is_file())
            .expect("node on PATH for the offline fixture");
        let launch = CodexLaunch {
            executable: node,
            args: vec![OsString::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/codex/fake-codex.cjs",
            ))],
            env: BTreeMap::from([
                ("MATOU_CODEX_SCENARIO".into(), scenario.into()),
                (
                    "MATOU_CODEX_LOG".into(),
                    dir.join("wire.jsonl").into_os_string(),
                ),
            ]),
            inherit_env: false,
        };
        Self {
            spec: StartSpec {
                provider: ProviderId::Codex,
                card_id: dir.file_name().unwrap().to_string_lossy().into_owned(),
                generation: 4,
                cwd: dir.clone(),
            },
            dir,
            launch,
        }
    }

    fn adapter(&self) -> CodexAdapter {
        CodexAdapter::new(self.launch.clone(), self.spec.clone()).with_timeouts(STARTUP, STARTUP)
    }

    fn log(&self) -> Vec<Value> {
        fs::read_to_string(self.dir.join("wire.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn opens_a_thread_only_after_initialize_and_ready_uses_thread_id() {
    let fixture = Fixture::new("normal");
    let mut adapter = fixture.adapter();
    adapter.set_model("fake-model").unwrap();
    adapter.set_permission_mode("on-request").unwrap();
    assert_eq!(adapter.start(fixture.spec.clone()).unwrap(), "thread-1");
    let events = adapter.poll(WAIT).unwrap();
    assert_eq!(events.len(), 1);
    let ready = &events[0];
    assert_eq!(ready.event, ConversationEvent::Ready);
    assert_eq!(ready.meta.provider, ProviderId::Codex);
    assert_eq!(ready.meta.card_id, fixture.spec.card_id);
    assert_eq!(ready.meta.session_id, "thread-1");
    assert_eq!(ready.meta.generation, 4);
    assert_eq!(
        adapter.initialization().unwrap()["userAgent"],
        "fake-codex/0.169.1"
    );
    let frames = fixture.log();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[0]["method"], "initialize");
    assert_eq!(frames[0]["params"]["capabilities"]["experimentalApi"], true);
    assert_eq!(frames[1], json!({"method":"initialized"}));
    assert_eq!(frames[2]["method"], "thread/start");
    assert_eq!(
        frames[2]["params"],
        json!({
            "cwd": fixture.dir, "model":"fake-model", "approvalPolicy":"on-request",
        })
    );
    adapter.shutdown().unwrap();
}

#[test]
fn resumes_exact_thread_and_rejects_incorrect_readback() {
    let fixture = Fixture::new("normal");
    let mut adapter = fixture.adapter();
    assert_eq!(adapter.resume("old-thread".into()).unwrap(), "old-thread");
    assert_eq!(adapter.poll(WAIT).unwrap()[0].meta.session_id, "old-thread");
    let frames = fixture.log();
    assert_eq!(frames[2]["method"], "thread/resume");
    assert_eq!(frames[2]["params"]["threadId"], "old-thread");
    adapter.shutdown().unwrap();

    let fixture = Fixture::new("wrong-thread");
    let mut adapter = fixture.adapter();
    assert_eq!(
        adapter.resume("old-thread".into()).unwrap_err().code,
        "wrong_thread"
    );
    assert!(adapter.poll(Duration::ZERO).unwrap().is_empty());
}

#[test]
fn startup_failure_never_publishes_ready() {
    for (scenario, error, frame_count) in [
        ("init-stall", "initialize_timeout", 1),
        ("partial-init", "initialize_timeout", 1),
        ("thread-stall", "thread_timeout", 3),
        ("no-thread-id", "invalid_thread", 3),
        ("exit", "process_exited", 1),
    ] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        assert_eq!(
            adapter.start(fixture.spec.clone()).unwrap_err().code,
            error,
            "{scenario}"
        );
        assert!(
            adapter.poll(Duration::ZERO).unwrap().is_empty(),
            "{scenario}"
        );
        assert_eq!(fixture.log().len(), frame_count, "{scenario}");
    }
}

#[test]
fn poll_is_bounded_for_silent_and_partial_pipes() {
    for scenario in ["normal", "partial-live"] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        adapter.start(fixture.spec.clone()).unwrap();
        adapter.poll(Duration::ZERO).unwrap();
        let start = Instant::now();
        assert!(adapter.poll(Duration::from_secs(3)).unwrap().is_empty());
        assert!(
            start.elapsed() < Duration::from_millis(180),
            "{scenario}: {:?}",
            start.elapsed()
        );
        adapter.shutdown().unwrap();
    }
}

#[test]
fn live_bad_empty_and_truncated_frames_report_explicit_errors() {
    for scenario in ["bad-frame", "empty-frame", "partial-eof"] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        adapter.start(fixture.spec.clone()).unwrap();
        assert_eq!(
            adapter.poll(WAIT).unwrap()[0].event,
            ConversationEvent::Ready
        );
        assert_eq!(
            adapter.poll(STARTUP).unwrap_err().code,
            "invalid_frame",
            "{scenario}"
        );
    }
}
