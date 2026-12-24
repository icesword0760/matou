use super::{DshAdapter, DshLaunch};
use crate::conversation::{
    Adapter, CheckedAction, CheckedOperation, ConversationEvent, ProviderId, StartSpec,
    composer::{
        catalog::{Catalog, CatalogUpdate, Entry, Reject, Scope, Status},
        resolve::{Action, Decision, Reason, Selection, SlashIntent, SubmitContext, decide},
    },
};
use std::{path::PathBuf, time::Duration};

#[test]
fn dsh_terminal_requires_original_settings_then_fresh_idle_readback() {
    use super::handoff::{Guard, Settings};
    use crate::conversation::restore::{Baseline, RestoreFacts, Source};
    use crate::protocol::PermissionFact;
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_path_buf();
    let mut facts = RestoreFacts::launch(ProviderId::Dsh, "matou-check".into(),
        Some("deepseek-v4-pro".into()), Some("low".into()));
    facts.dsh_created = Some(201);
    facts.cwd = Some(cwd.clone());
    facts.confirmed = true;
    facts.route = Some("deepseek-official".into());
    facts.token_source = Some("env".into());
    facts.source = Source::Reply;
    facts.permission = Some(PermissionFact::Dsh { workspace_write: false, full_access: false, plan: false });
    let original = Baseline { version: 1, cwd: cwd.clone(), fingerprint: "local".into(), transcript: None, facts };
    let state = Settings::from_snapshot(&original).unwrap();
    let mut guard = Guard::new(original.clone(), cwd.clone());
    let mut update = json!({"event_type":"ready", "persisted":true, "ready":true,
        "foreground":true, "agent_status":"idle", "pending_count":0,
        "session_id":"matou-check","handoff":{"nonce":"run","state":state}});
    update["handoff"]["state"]["permission"] = json!("workspace-write");
    assert!(guard.observe("run", &update).is_none() && !guard.admitted);
    update["handoff"]["state"]["permission"] = json!("read-only");
    assert_eq!(guard.observe("run", &update), Some(original));
    update["handoff"]["state"]["effort"] = json!("high");
    update["pending_count"] = json!(1);
    assert!(guard.observe("run", &update).is_none());
    update["pending_count"] = json!(0);
    let changed = guard.observe("run", &update).unwrap();
    assert_eq!(changed.facts.effort.as_deref(), Some("high"));
    assert!(guard.observe("run", &update).is_none());
    guard.challenge(&cwd).unwrap();
    guard.observe("run", &update);
    assert!(guard.answer().is_none(), "the previous idle report cannot release the terminal");
    update["handoff"]["nonce"] = json!(std::fs::read_to_string(cwd.join("request")).unwrap());
    guard.observe("run", &update);
    assert_eq!(guard.answer(), Some(Ok(changed)));
    update["handoff"]["state"]["created"] = json!(202);
    assert!(guard.observe("run", &update).is_none(), "a reused id is a different conversation");
}

fn rejected(adapter: &mut DshAdapter, op: &CheckedOperation) -> String {
    let err = adapter.execute_checked(op).err().expect("must reject");
    assert_eq!(err.code, "unsupported");
    assert!(!err.retryable);
    err.message
}

fn isolated_launch(cwd: PathBuf) -> (PathBuf, StartSpec, DshLaunch) {
    let store = cwd.join("custom sessions 中文");
    let spec = StartSpec { provider: ProviderId::Dsh, card_id: "local".into(), cwd: cwd.clone(), generation: 7 };
    let cli = PathBuf::from(std::env::var_os("MATOU_DSH_TEST_CLI").expect("absolute DSH path"));
    let path = std::env::join_paths(std::iter::once(cli.parent().unwrap().to_owned())
        .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap()))).unwrap();
    let mut launch = DshLaunch::new(cli, vec!["--profile".into(), "sdk".into()])
        .with_provider_model("deepseek-official", "deepseek-flash");
    launch.inherit_env = false;
    launch.composer_v1 = true;
    launch.env = [
        ("HOME".into(), cwd.clone().into_os_string()),
        ("DSH_HOME".into(), cwd.join(".dsh").into_os_string()),
        ("DSH_TUI_SESSION_ROOT".into(), store.clone().into_os_string()),
        ("DEEPSEEK_API_KEY".into(), "offline-fixture".into()),
        ("PATH".into(), path),
        #[cfg(windows)]
        ("SystemRoot".into(), std::env::var_os("SystemRoot").unwrap()),
    ].into();
    (store, spec, launch)
}

#[test]
#[ignore = "requires an installed DSH SDK and external network isolation"]
fn native_sdk_archive_is_bound_to_the_current_session_and_a_fresh_private_directory() {
    use crate::protocol::{CommandSource, Discovery, OperationOutcome};
    let tmp = tempfile::tempdir().unwrap();
    let (_, spec, launch) = isolated_launch(tmp.path().canonicalize().unwrap());
    let mut adapter = DshAdapter::new(launch, spec.clone());
    adapter.start(spec).unwrap();
    let meta = adapter.poll(Duration::ZERO).unwrap().remove(0).meta;
    let catalog = adapter.discovery(false).unwrap();
    let Discovery::Ready(items) = catalog.as_ref() else { panic!("no catalog") };
    let offset = items.iter().find_map(|item| match item.source {
        CommandSource::DshArchive { offset } => Some(offset), _ => None,
    }).expect("native log exporter");
    let stage = tempfile::Builder::new().prefix("matou-export-").rand_bytes(24).tempdir().unwrap();
    let folder = stage.path().file_name().unwrap().to_str().unwrap();
    let scope = adapter.material_scope();
    let op = |id: &str, end, name: &str| CheckedOperation::dsh_archive(
        meta.clone(), id.into(), scope.clone(), end, name.into());
    rejected(&mut adapter, &op("changed", offset + 1, folder));
    rejected(&mut adapter, &op("path", offset, "other-folder"));
    let export = op("zip", offset, folder);
    assert!(adapter.execute_checked(&export).unwrap().accepted());
    assert_eq!(adapter.model_result(&export), Some(OperationOutcome::Applied));
    let path = stage.path().join("session.zip");
    let zip = std::fs::read(&path).unwrap();
    assert!(zip.starts_with(b"PK\x03\x04") && zip.windows(16).any(|s| s == b"session.v4.jsonl"));
    assert!(!adapter.execute_checked(&op("existing", offset, folder)).unwrap().accepted());
    assert_eq!(std::fs::read(&path).unwrap(), zip);
    adapter.shutdown().unwrap();
}

#[test]
#[ignore = "requires an installed DSH SDK and external network isolation"]
fn native_sdk_feedback_is_local_only_and_requires_the_same_log_prefix() {
    use crate::protocol::{CommandSource, Discovery, OperationOutcome};
    let tmp = tempfile::tempdir().unwrap();
    let (_, spec, mut launch) = isolated_launch(tmp.path().canonicalize().unwrap());
    launch.env.insert("DSH_TELEMETRY_MODE".into(), "DISABLED".into());
    let mut adapter = DshAdapter::new(launch, spec.clone());
    adapter.start(spec).unwrap();
    let meta = adapter.poll(Duration::ZERO).unwrap().remove(0).meta;
    let preview = |a: &mut DshAdapter| {
        let catalog = a.discovery(false).unwrap();
        let Discovery::Ready(items) = catalog.as_ref() else { panic!("no commands") };
        items.iter().find_map(|item| match item.source {
            CommandSource::DshFeedback(view) => Some(view),
            _ => None,
        }).expect("native feedback")
    };
    let before = preview(&mut adapter);
    assert!(!before.include_history);
    let scope = adapter.material_scope();
    let entry = |id: &str, view| CheckedOperation::dsh_feedback(
        meta.clone(), id.into(), scope.clone(), view, crate::protocol::FeedbackNote {
            text: "isolated note 中文".into(), include_history: false,
            category: Some(crate::protocol::FeedbackCategory::InstructionFollowing),
        });
    let mut wrong = before;
    wrong.include_history = true;
    rejected(&mut adapter, &entry("scope", wrong));
    let operation = entry("save", before);
    assert!(adapter.execute_checked(&operation).unwrap().accepted());
    assert_eq!(adapter.model_result(&operation), Some(OperationOutcome::Applied));
    assert_eq!(preview(&mut adapter).offset, before.offset + 1);
    rejected(&mut adapter, &entry("repeat", before));
    assert!(adapter.poll(Duration::ZERO).unwrap().iter().all(|event|
        !matches!(event.event, ConversationEvent::TurnStarted { .. } | ConversationEvent::MessageDone { .. })));
    adapter.shutdown().unwrap();
}

#[test]
#[ignore = "requires an installed DSH SDK and external network isolation"]
fn native_sdk_plan_task_records_one_user_message_and_keeps_permissions() {
    use crate::conversation::MessageRole;
    use crate::protocol::{OperationOutcome, PermissionFact};
    for read_only in [false, true] {
        let tmp = tempfile::tempdir().unwrap();
        // Use the stock route with a fake credential and deny network access
        // outside the process. An endpoint override disables verified commands.
        let (_, spec, launch) = isolated_launch(tmp.path().canonicalize().unwrap());
        let mut adapter = DshAdapter::new(launch, spec.clone());
        adapter.start(spec).unwrap();
        let meta = adapter.poll(Duration::ZERO).unwrap().remove(0).meta;
        if read_only {
            let permission = CheckedOperation::permission(
                meta.clone(), "restrict".into(), adapter.material_scope(), adapter.permission_fact().unwrap(),
            );
            adapter.execute_checked(&permission).unwrap();
            assert_eq!(adapter.model_result(&permission), Some(OperationOutcome::Applied));
        }
        let Some(PermissionFact::Dsh { workspace_write, full_access: false, plan: false }) = adapter.permission_fact() else {
            panic!("expected a fresh session outside plan mode");
        };
        assert_eq!(workspace_write, !read_only);
        let task = "给两个数字排序。只列计划。";
        let op = CheckedOperation::dsh_plan_task(meta.clone(), "p1".into(), adapter.material_scope(), task.into());
        assert!(adapter.execute_checked(&op).unwrap().accepted());
        assert_eq!(adapter.model_result(&op), Some(OperationOutcome::Applied));
        assert_eq!(adapter.restore_facts().unwrap().permission,
            Some(PermissionFact::Dsh { workspace_write, full_access: false, plan: true }));
        rejected(&mut adapter, &op);
        let mut texts = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(4);
        let mut turn = None;
        while turn.is_none() || texts.is_empty() {
            assert!(std::time::Instant::now() < deadline);
            for e in adapter.poll(Duration::from_millis(50)).unwrap() {
                assert_eq!(e.meta.session_id, meta.session_id);
                match e.event {
                    ConversationEvent::TurnStarted { turn_id } => assert!(turn.replace(turn_id).is_none()),
                    ConversationEvent::MessageDone { role: MessageRole::User, text, .. } => texts.push(text),
                    _ => {}
                }
            }
        }
        assert_eq!(texts, [task]);
        adapter.shutdown().unwrap();
    }
}

#[test]
#[ignore = "requires an installed DSH SDK and external network isolation"]
fn native_sdk_stops_only_the_selected_turn_and_keeps_the_session() {
    use crate::conversation::{SendInput, SendIntent, TurnEndReason};
    let tmp = tempfile::tempdir().unwrap();
    let (_, spec, mut launch) = isolated_launch(tmp.path().canonicalize().unwrap());
    launch.env.insert("DEEPSEEK_BASE_URL".into(), "http://127.0.0.1:1".into());
    let mut adapter = DshAdapter::new(launch, spec.clone());
    assert!(adapter.supports_interrupt());
    adapter.start(spec).unwrap();
    let meta = adapter.poll(Duration::ZERO).unwrap().remove(0).meta;
    let mut previous = "0".to_owned();
    for n in 1..=2 {
        adapter.send(SendInput {
            text: "Reply with just OK. No tools.".into(),
            attachments: Vec::new(),
            intent: SendIntent::NewTurn,
        }).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let turn = loop {
            assert!(std::time::Instant::now() < deadline);
            if let Some(turn) = adapter.poll(Duration::from_millis(40)).unwrap().into_iter()
                .find_map(|e| match e.event {
                    ConversationEvent::TurnStarted { turn_id } => Some(turn_id),
                    _ => None,
                })
            { break turn; }
        };
        rejected(&mut adapter, &CheckedOperation::turn(meta.clone(), format!("old-{n}"), previous, None));
        rejected(&mut adapter, &CheckedOperation::turn(meta.clone(), format!("guide-{n}"), turn.clone(), Some("wrong".into())));
        let stop = CheckedOperation::turn(meta.clone(), format!("stop-{n}"), turn.clone(), None);
        assert!(adapter.execute_checked(&stop).unwrap().accepted());
        let events = adapter.poll(Duration::ZERO).unwrap();
        assert!(events.iter().any(|e| e.meta.session_id == meta.session_id && matches!(&e.event,
            ConversationEvent::TurnEnded { turn_id, reason: TurnEndReason::Interrupted, .. } if turn_id == &turn)));
        rejected(&mut adapter, &stop);
        previous = turn;
    }
    adapter.shutdown().unwrap();
}

#[test]
#[ignore = "requires an installed DSH SDK, Node and external network isolation"]
fn native_sdk_resumes_the_owned_root_without_prompt_or_model_override() {
    use crate::protocol::{OperationOutcome, PermissionFact};
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let (store, spec, mut launch) = isolated_launch(cwd.clone());
    let mut adapter = DshAdapter::new(launch.clone(), spec.clone());
    let id = adapter.start(spec.clone()).unwrap();
    let meta = adapter.poll(Duration::ZERO).unwrap().remove(0).meta;
    assert!(adapter.workspace_input().unwrap().images);
    let compact = CheckedOperation::dsh_compact(meta.clone(), "empty".into(), adapter.material_scope());
    adapter.execute_checked(&compact).unwrap();
    assert_eq!(adapter.model_result(&compact), Some(OperationOutcome::NoHistory));
    let stale = CheckedOperation::model(meta.clone(), "stale".into(), &adapter.reasoning_options().unwrap(), "max".into());
    let change = CheckedOperation::model(meta.clone(), "model".into(), &adapter.model_options().unwrap(), "deepseek-v4-pro".into());
    adapter.execute_checked(&change).unwrap();
    assert!(adapter.execute_checked(&stale).is_err());
    assert!(!adapter.workspace_input().unwrap().images);
    let effort = CheckedOperation::model(meta.clone(), "level".into(), &adapter.reasoning_options().unwrap(), "low".into());
    adapter.execute_checked(&effort).unwrap();
    let permission = CheckedOperation::permission(meta.clone(), "policy".into(), adapter.material_scope(), adapter.permission_fact().unwrap());
    adapter.execute_checked(&permission).unwrap();
    let plan = CheckedOperation::session_plan(meta, "plan".into(), adapter.material_scope(), false);
    adapter.execute_checked(&plan).unwrap();
    assert_eq!(adapter.model_result(&plan), Some(OperationOutcome::Applied));
    let baseline = adapter.restore_facts().unwrap();
    assert_eq!(baseline.permission, Some(PermissionFact::Dsh { workspace_write: false, full_access: false, plan: true }));
    assert_eq!(baseline.effort.as_deref(), Some("low"));
    assert_eq!(baseline.model.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(adapter.preflight_detach().as_ref(), Some(&baseline));
    let source = crate::conversation::restore::Launch::from_environment(ProviderId::Dsh, &cwd, &launch.env)
        .snapshot(&cwd, baseline.clone());
    let target = crate::dsh_launch::DshLaunchPlan {
        executable: launch.executable.clone(), argv: vec![], cwd: cwd.clone(),
        environment: launch.env.clone(),
        mode: crate::dsh_launch::DshLaunchMode::Resume { expected_session_id: id.clone() },
    };
    // A probe must be able to open a reader while the source is still live.
    assert_eq!(super::handoff::probe(&cwd, &target, &source, None, None).unwrap(), source);
    assert_eq!(adapter.preflight_detach().as_ref(), Some(&baseline));
    adapter.shutdown().unwrap();
    assert!(crate::dsh_catalog::session_has_transcript(&store, &cwd, &id).unwrap());
    let file = store.join(crate::dsh_catalog::encode_project_path(&cwd.to_string_lossy()))
        .join(&id).join("session.v4.jsonl.zstd");
    let before = std::fs::read(&file).unwrap();
    launch.expected_created = baseline.dsh_created.map(|n| n + 1);
    let mut wrong = DshAdapter::new(launch.clone(), spec.clone());
    assert!(wrong.resume(id.clone()).is_err());
    wrong.shutdown().unwrap();
    assert_eq!(before, std::fs::read(&file).unwrap());
    launch.expected_created = baseline.dsh_created;
    let skill = cwd.join(".dsh/skills/selected/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    let definition = "---\nname: selected\ndescription: Test the selected version\n---\nFirst.";
    std::fs::write(&skill, definition).unwrap();
    let mut restored = DshAdapter::new(launch, spec);
    assert_eq!(restored.resume(id.clone()).unwrap(), id);
    assert_eq!(restored.restore_facts().unwrap(), baseline);
    // Skills are announced asynchronously, without blocking the ready state.
    let meta = restored.poll(Duration::ZERO).unwrap().remove(0).meta;
    let limit = std::time::Instant::now() + Duration::from_secs(5);
    let (source, ticket) = loop {
        if let Some(crate::protocol::Discovery::Ready(items)) = restored.discovery(false).as_deref()
            && let Some(selected) = items.iter().find(|i| i.name == "selected")
        {
            break (selected.source.clone(), selected.skill_ticket.clone().unwrap());
        }
        assert!(std::time::Instant::now() < limit, "skill missing after resume");
        restored.poll(Duration::from_millis(30)).unwrap();
    };
    let source = match source {
        crate::protocol::CommandSource::Project => "repo",
        crate::protocol::CommandSource::Personal => "user",
        _ => panic!("unexpected source"),
    };
    std::fs::write(&skill, format!("{definition} Modified.")).unwrap();
    let invoke = CheckedOperation::skill(meta, "stale-skill".into(), source.into(),
        "selected".into(), ticket, "/selected".into());
    assert!(!restored.execute_checked(&invoke).is_ok_and(|ack| ack.accepted()));
    restored.shutdown().unwrap();
    let bytes = std::fs::read(file).unwrap();
    let mut input = bytes.as_slice();
    let mut log = Vec::new();
    while !input.is_empty() {
        let mut frame = ruzstd::decoding::StreamingDecoder::new(&mut input).unwrap();
        std::io::Read::read_to_end(&mut frame, &mut log).unwrap();
    }
    let events = std::str::from_utf8(&log).unwrap().lines()
        .map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()).collect::<Vec<_>>();
    assert!(!events.iter().any(|e| e["type"] == "turn/start" || e["type"] == "user/message"));
    assert_eq!(events.iter().rev().find(|e| e["type"] == "model/selection").unwrap()["data"]["model"], "deepseek-v4-pro");
}

#[test]
#[ignore = "requires an installed DSH SDK, Node and external network isolation"]
fn native_sdk_resumes_a_goal_disarmed_and_never_projects_driver_instructions() {
    use crate::protocol::{CommandSource, Discovery, GoalChoice, GoalPhase, GoalView, OperationOutcome};
    fn wait_for(a: &mut DshAdapter, phase: GoalPhase, rounds: u32) -> GoalView {
        let limit = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(Discovery::Ready(items)) = a.discovery(false).as_deref()
                && let Some(view) = items.iter().find_map(|i| match &i.source {
                    CommandSource::DshGoal(v) if v.phase == phase && matches!(v.usage,
                        crate::protocol::GoalUsage::Rounds { rounds: n, .. } if n == rounds) => Some(v),
                    _ => None,
                })
            {
                return view.clone();
            }
            assert!(std::time::Instant::now() < limit, "missing {phase:?} with {rounds} rounds");
            a.poll(Duration::from_millis(30)).unwrap();
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().canonicalize().unwrap();
    let (store, spec, mut launch) = isolated_launch(cwd.clone());
    let mut adapter = DshAdapter::new(launch.clone(), spec.clone());
    let id = adapter.start(spec.clone()).unwrap();
    let meta = adapter.poll(Duration::ZERO).unwrap().remove(0).meta;
    let empty = wait_for(&mut adapter, GoalPhase::None, 0);
    let start = CheckedOperation::session_goal(meta.clone(), "goal-1".into(), empty.ticket,
        GoalChoice::Start(3), "Only say OK. No tools.".into());
    adapter.execute_checked(&start).unwrap();
    assert_eq!(adapter.model_result(&start), Some(OperationOutcome::Applied));
    let current = wait_for(&mut adapter, GoalPhase::Active, 1);
    let pause = CheckedOperation::session_goal(meta.clone(), "pause".into(), current.ticket,
        GoalChoice::Pause, "".into());
    adapter.execute_checked(&pause).unwrap();
    assert_eq!(adapter.model_result(&pause), Some(OperationOutcome::Applied));
    let paused = wait_for(&mut adapter, GoalPhase::Paused, 1);
    assert!(adapter.execute_checked(&start).is_err());
    let limit = std::time::Instant::now() + Duration::from_secs(5);
    while !adapter.poll(Duration::from_millis(50)).unwrap().iter().any(|e|
        matches!(e.event, ConversationEvent::TurnEnded { .. })) {
        assert!(std::time::Instant::now() < limit, "pause did not settle");
    }
    let resume = CheckedOperation::session_goal(meta, "again".into(), paused.ticket, GoalChoice::Resume, "".into());
    adapter.execute_checked(&resume).unwrap();
    wait_for(&mut adapter, GoalPhase::Active, 2);
    launch.expected_created = adapter.restore_facts().unwrap().dsh_created;
    adapter.shutdown().unwrap();
    let mut restored = DshAdapter::new(launch, spec);
    assert_eq!(restored.resume(id.clone()).unwrap(), id);
    wait_for(&mut restored, GoalPhase::Inactive, 2);
    restored.shutdown().unwrap();
    let mut rows = crate::dsh_catalog::FrozenTranscript::capture(&store, &cwd, &id).unwrap().index().unwrap();
    let visible: Vec<_> = (0..rows.len()).filter_map(|i| rows.read(i).unwrap())
        .filter(|r| r.kind == crate::conversation::history::HistoryItemKind::User)
        .map(|r| r.payload).collect();
    assert_eq!(visible, [serde_json::json!("/goal Only say OK. No tools.")]);
}

#[test]
fn checked_compact_cannot_follow_a_reconnected_session() {
    let root = tempfile::tempdir().unwrap();
    let log = root.path().join("wire");
    let launch = DshLaunch::new(
        "node",
        vec![
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/dsh/fake-dsh.cjs")
                .into(),
        ],
    )
    .with_environment(
        [
            (
                "MATOU_DSH_FIXTURE_MODE".into(),
                "approval-during-wait".into(),
            ),
            ("MATOU_DSH_FIXTURE_LOG".into(), log.clone().into_os_string()),
        ]
        .into(),
    )
    .with_provider_model("deepseek-official", "fixture-model");
    let spec = StartSpec {
        provider: ProviderId::Dsh,
        card_id: "card".into(),
        generation: 4,
        cwd: root.path().into(),
    };
    let mut adapter = DshAdapter::new(launch, spec);
    let expected_session = "fixture-session";
    let session = adapter.resume(expected_session.into()).unwrap();
    let ready = adapter.poll(Duration::ZERO).unwrap().remove(0).meta;

    assert!(!adapter.supports_materials());
    let material = CheckedOperation::for_test("image", ready.clone(), "owner", CheckedAction::NativeMaterials);
    assert!(rejected(&mut adapter, &material).contains("attachment store"));
    assert!(adapter.set_model("other").is_err());
    assert!(adapter.set_permission_mode("allow").is_err());

    // These spellings cannot be represented by CheckedAction. Exercise their
    // actual pre-dispatch decisions, without inventing an operation for them.
    for selection in [Selection::None, Selection::Checked] {
        let input = SubmitContext {
            text: "/permission",
            provider: ProviderId::Dsh,
            composing: false,
            cross_card: false,
            has_materials: false,
            selection,
            slash_intent: SlashIntent::Clear,
        };
        assert_eq!(
            decide(&input, Some(("/permission", Action::Panel))),
            Decision::Present
        );
        let invalid = SubmitContext {
            text: "/compact extra",
            ..input
        };
        assert_eq!(
            decide(&invalid, Some(("/compact", Action::Compact))),
            Decision::Reject(Reason::InvalidArguments)
        );
    }

    let scope = Scope {
        provider: ProviderId::Dsh,
        scope_id: 1,
    };
    let mut catalog = Catalog::new(scope);
    refresh(&mut catalog, scope, "fixture", 1, true);
    let selected = catalog.select_typed("/compact").unwrap();
    let op = CheckedOperation::for_test("old", ready, selected.source(), CheckedAction::DshCompact);
    let unsupported = rejected(&mut adapter, &op);
    assert_ne!(unsupported, "checked_connection");
    refresh(&mut catalog, scope, "other", 1, true);
    assert!(matches!(
        catalog.select_typed("/compact"),
        Err(Reject::Ambiguous)
    ));
    assert!(matches!(catalog.resolve(&selected), Err(Reject::Stale)));
    assert_eq!(rejected(&mut adapter, &op), unsupported);
    refresh(&mut catalog, scope, "fixture", 2, false);
    assert_eq!(catalog.select_typed("/compact").unwrap().source(), "other");
    assert!(matches!(catalog.resolve(&selected), Err(Reject::Stale)));
    assert_eq!(rejected(&mut adapter, &op), unsupported);

    // Independent positive control and FIFO barrier. The peer asks for
    // approval before replying, so the next attempt is made while pending.
    adapter.wait().unwrap();
    assert!(
        adapter
            .poll(Duration::ZERO)
            .unwrap()
            .iter()
            .any(|e| matches!(e.event, ConversationEvent::ApprovalRequested { .. }))
    );
    assert_eq!(rejected(&mut adapter, &op), unsupported);
    adapter.shutdown().unwrap();
    assert_eq!(rejected(&mut adapter, &op), "checked_connection");
    adapter.resume(session.clone()).unwrap();
    assert_eq!(rejected(&mut adapter, &op), "checked_connection");
    adapter.shutdown().unwrap();

    // Shutdown replies fence all writes from both runs. Assert the complete
    // method sequence so even an unexpected response or retry fails the test.
    let frames: Vec<serde_json::Value> = std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let methods: Vec<_> = frames
        .iter()
        .map(|f| f["method"].as_str().unwrap())
        .collect();
    assert_eq!(
        methods,
        [
            "initialize",
            "session/resume",
            "session/wait",
            "shutdown",
            "initialize",
            "session/resume",
            "shutdown"
        ]
    );
    assert_eq!(frames[1]["params"]["sessionId"], expected_session);
    assert_eq!(frames[5]["params"]["sessionId"], expected_session);
    assert_eq!(
        frames[2]["params"],
        serde_json::json!({"sessionId": session})
    );
    assert_eq!(frames[2]["id"], 3);
}

fn refresh(catalog: &mut Catalog, scope: Scope, source: &str, request_seq: u64, present: bool) {
    for status in [Status::Loading, Status::Ready] {
        let entries = if present && status == Status::Ready {
            vec![Entry {
                action_id: "compact".into(),
                semantic: "compact".into(),
                native_name: "/compact".into(),
                aliases: vec![],
                identity: None,
                version: "1".into(),
            }]
        } else {
            vec![]
        };
        assert!(catalog.apply(CatalogUpdate {
            scope,
            source: source.into(),
            request_seq,
            status,
            entries
        }));
    }
}
