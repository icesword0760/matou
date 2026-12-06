use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, ApprovalDecision, ApprovalOptionKind, ConversationEvent, EventEnvelope, ProviderId,
    QuestionAnswer, RequestOutcome, SendInput, SendIntent, StartSpec,
    claude::{ClaudeAdapter, ClaudeLaunch},
};
use serde_json::{Value, json};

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

fn requested(fixture: &Fixture, adapter: &mut ClaudeAdapter, text: &str) -> EventEnvelope {
    adapter.start(fixture.spec.clone()).unwrap();
    send(adapter, text);
    collect_until(adapter, |event| {
        matches!(
            event,
            ConversationEvent::ApprovalRequested { .. }
                | ConversationEvent::QuestionRequested { .. }
        )
    })
    .into_iter()
    .find(|item| {
        matches!(
            item.event,
            ConversationEvent::ApprovalRequested { .. }
                | ConversationEvent::QuestionRequested { .. }
        )
    })
    .unwrap()
}

fn replies(fixture: &Fixture) -> Vec<Value> {
    fixture
        .received()
        .into_iter()
        .filter(|frame| frame["type"] == "control_response")
        .collect()
}

fn expect_outcome(adapter: &mut impl Adapter, id: &str, expected: RequestOutcome) {
    collect_until(adapter, |event| {
        matches!(event,
        ConversationEvent::RequestResolved { request_id, outcome }
            if request_id == id && *outcome == expected)
    });
}

#[test]
fn permission_replies_preserve_the_request_and_selected_suggestion() {
    let session_update = json!({"type":"addRules","behavior":"allow","rules":[{"toolName":"Bash"}],"destination":"session"});
    let resource_update = json!({"type":"addRules","behavior":"allow","rules":[{"toolName":"Bash","ruleContent":"fixture-command"}],"destination":"localSettings"});
    for (case, index, response) in [
        (
            "once",
            0,
            json!({"behavior":"allow","updatedInput":{"command":"fixture-command"}}),
        ),
        (
            "session",
            1,
            json!({"behavior":"allow","updatedInput":{"command":"fixture-command"},"updatedPermissions":[session_update]}),
        ),
        (
            "resource",
            2,
            json!({"behavior":"allow","updatedInput":{"command":"fixture-command"},"updatedPermissions":[resource_update]}),
        ),
        (
            "deny",
            3,
            json!({"behavior":"deny","message":"Fixture denied"}),
        ),
        (
            "cancel",
            4,
            json!({"behavior":"deny","message":"User cancelled the request"}),
        ),
        (
            "edit",
            0,
            json!({"behavior":"allow","updatedInput":{"command":"edited fixture"}}),
        ),
    ] {
        let fixture = Fixture::new("permissions");
        let mut adapter = fixture.adapter();
        let item = requested(&fixture, &mut adapter, case);
        let ConversationEvent::ApprovalRequested {
            request_id,
            options,
            supports_updated_input,
            ..
        } = item.event
        else {
            panic!("expected approval");
        };
        assert_eq!(supports_updated_input, case == "edit");
        let option = &options[index];
        if case == "session" || case == "resource" {
            assert_eq!(option.id, format!("suggestion:{}", index - 1));
        }
        let decision = match option.kind {
            ApprovalOptionKind::Allow => ApprovalDecision::Allow {
                option_id: option.id.clone(),
                updated_input: Some(json!({"command":"edited fixture"})),
            },
            ApprovalOptionKind::Deny => ApprovalDecision::Deny {
                option_id: Some(option.id.clone()),
                message: Some("Fixture denied".into()),
            },
            ApprovalOptionKind::Cancel => ApprovalDecision::Cancel,
        };
        assert_eq!(
            adapter
                .answer_approval(&item.meta, &request_id, decision.clone())
                .unwrap_err()
                .code,
            "delivery_unknown"
        );
        let duplicate = adapter
            .answer_approval(&item.meta, &request_id, decision)
            .unwrap_err();
        assert!(matches!(
            duplicate.code.as_str(),
            "request_not_pending" | "request_expired"
        ));
        expect_outcome(
            &mut adapter,
            &request_id,
            if case == "cancel" {
                RequestOutcome::Cancelled
            } else {
                RequestOutcome::Answered
            },
        );
        assert_eq!(
            replies(&fixture),
            [json!({"type":"control_response","response":{
                "subtype":"success","request_id":request_id,"response":response
            }})]
        );
    }
}

#[test]
fn ask_user_question_maps_native_labels_and_free_text_back_to_original_questions() {
    let fixture = Fixture::new("questions");
    let mut adapter = fixture.adapter();
    let item = requested(&fixture, &mut adapter, "answer");
    let ConversationEvent::QuestionRequested {
        request_id,
        questions,
    } = item.event
    else {
        panic!("expected questions");
    };
    assert_eq!(questions.len(), 2);
    assert!(!questions[0].multiple);
    assert!(questions[1].multiple && questions[1].allow_free_text);
    let mut first = QuestionAnswer {
        question_id: questions[0].id.clone(),
        selected_option_ids: vec![
            questions[0].options[0].id.clone(),
            questions[0].options[1].id.clone(),
        ],
        free_text: None,
    };
    let second = QuestionAnswer {
        question_id: questions[1].id.clone(),
        selected_option_ids: vec![
            questions[1].options[0].id.clone(),
            questions[1].options[1].id.clone(),
        ],
        free_text: Some("自填".into()),
    };
    assert_eq!(
        adapter
            .answer_question(&item.meta, &request_id, vec![first.clone(), second.clone()])
            .unwrap_err()
            .code,
        "invalid_answer"
    );
    first.selected_option_ids.pop();
    assert_eq!(
        adapter
            .answer_question(&item.meta, &request_id, vec![first, second])
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    expect_outcome(&mut adapter, &request_id, RequestOutcome::Answered);
    let original: Value =
        serde_json::from_str(include_str!("fixtures/claude/protocol.json")).unwrap();
    let original_questions = json!([
        original["question"]["request"]["input"]["questions"][0],
        {"question":"需要什么？","header":"需求","options":[{"label":"图","description":"Image"},{"label":"文","description":"Text"}],"multiSelect":true}
    ]);
    assert_eq!(
        replies(&fixture),
        [json!({"type":"control_response","response":{
            "subtype":"success","request_id":"req_question","response":{"behavior":"allow",
                "updatedInput":{"questions":original_questions,"answers":{"哪个环境？":"本地","需要什么？":"图, 文, 自填"}}}
        }})]
    );
}

#[test]
fn user_question_cancel_is_a_deny_and_stays_unconfirmed_until_provider_progress() {
    let fixture = Fixture::new("questions");
    let mut adapter = fixture.adapter();
    let item = requested(&fixture, &mut adapter, "cancel");
    assert_eq!(
        adapter
            .cancel_question(&item.meta, "req_question")
            .unwrap_err()
            .code,
        "delivery_unknown"
    );
    let events = collect_until(&mut adapter, |event| {
        matches!(event,
        ConversationEvent::RequestResolved { request_id, outcome: RequestOutcome::Expired }
            if request_id == "req_question")
    });
    assert!(events.iter().any(|item| item.event
        == ConversationEvent::RequestResolved {
            request_id: "req_question".into(),
            outcome: RequestOutcome::DeliveryUnknown
        }));
    assert_eq!(
        replies(&fixture),
        [json!({"type":"control_response","response":{
            "subtype":"success","request_id":"req_question","response":{"behavior":"deny","message":"User cancelled the request"}
        }})]
    );
}

#[test]
fn provider_cancel_invalidates_without_writing_and_hook_notifications_never_replace_a_pending_frame()
 {
    let fixture = Fixture::new("hook-and-provider-cancel");
    let mut adapter = fixture.adapter();
    adapter.start(fixture.spec.clone()).unwrap();
    send(&mut adapter, "fixture input");
    let events = collect_until(&mut adapter, |event| {
        matches!(event,
        ConversationEvent::RequestResolved { request_id, outcome: RequestOutcome::Cancelled }
            if request_id == "req_permission")
    });
    let approvals: Vec<_> = events
        .iter()
        .filter_map(|item| match &item.event {
            ConversationEvent::ApprovalRequested { request_id, .. } => {
                Some((request_id.as_str(), &item.meta))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        approvals.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        ["req_permission", "req_parallel"]
    );
    assert_eq!(
        adapter
            .answer_approval(approvals[0].1, "req_permission", ApprovalDecision::Cancel)
            .unwrap_err()
            .code,
        "request_expired"
    );
    assert!(replies(&fixture).is_empty());
}

#[test]
fn missing_receipt_and_broken_write_never_retry_the_original_input() {
    for (scenario, expected) in [
        ("no-permission-receipt", RequestOutcome::Expired),
        ("broken-stdin", RequestOutcome::DeliveryUnknown),
    ] {
        let fixture = Fixture::new(scenario);
        let mut adapter = fixture.adapter();
        let item = requested(&fixture, &mut adapter, "fixture input");
        let decision = ApprovalDecision::Allow {
            option_id: "allow".into(),
            updated_input: None,
        };
        let error = adapter
            .answer_approval(&item.meta, "req_permission", decision.clone())
            .unwrap_err();
        assert_eq!(error.code, "delivery_unknown");
        if scenario == "broken-stdin" {
            assert!(error.message.contains("pipe_write_failed"));
        }
        assert!(
            adapter
                .answer_approval(&item.meta, "req_permission", decision)
                .is_err()
        );
        expect_outcome(&mut adapter, "req_permission", expected);
        assert_eq!(
            replies(&fixture).len(),
            usize::from(scenario != "broken-stdin")
        );
    }
}
