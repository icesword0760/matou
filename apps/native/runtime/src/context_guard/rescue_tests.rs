use super::*;

use matou_native_core::{
    context_optimizer_config::AgentOptimizerSettings,
    journal::JournalOptions,
    startup::{self, BootstrapResult},
};
use matou_native_terminal::TerminalOptions;
use std::{fs, os::unix::fs::PermissionsExt, process::Command, thread};

use crate::{
    context_guard::store::ContextGuardStore,
    host::{
        Command as HostCommand, HandoffSubmission, RescueStart, hierarchy_ids,
        start_context_rescue, start_handoff_submission,
    },
    host_control::{RescueDelivery, RescuePrompt},
};

const SOURCE: &str = "source-session";
const WINDOW: &str = "rescue-window";
const GENERATION: &str = "rescue-test-generation";

struct Fixture {
    root: tempfile::TempDir,
    cwd: PathBuf,
    data: PathBuf,
    executable: PathBuf,
    owner: ShellOwner,
}

impl Fixture {
    fn new(profile: LaunchProfile) -> Result<Self> {
        let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let cwd = root.path().join("worktree");
        let data = root.path().join("data");
        fs::create_dir_all(&cwd)?;
        fs::create_dir_all(&data)?;
        ensure!(
            Command::new("git")
                .current_dir(&cwd)
                .args(["init", "-q"])
                .status()?
                .success(),
            "fixture git initialization failed"
        );
        let executable = root.path().join("provider-fixture");
        fs::write(
            &executable,
            r#"#!/bin/sh
set -e
/bin/stty raw -echo
printf '%s\n%s\n%s\n' "$MATOU_DATA_ROOT" "$MATOU_SESSION_ID" "$PWD" > "$CAPTURE_FILE.env"
printf '\033[?2004hREADY\r\n'
exec /bin/cat > "$CAPTURE_FILE"
"#,
        )?;
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
        let BootstrapResult::Writable {
            mut connection,
            ownership,
            ..
        } = startup::open(&data, GENERATION)?
        else {
            anyhow::bail!("fixture storage was not writable");
        };
        let mut ids = hierarchy_ids();
        ids.session_id = SOURCE.into();
        hierarchy::bootstrap_window(
            &mut connection,
            &command(
                "rescue-bootstrap".into(),
                "window.bootstrap",
                "fixture".into(),
            ),
            &hierarchy::BootstrapWindowInput {
                window_id: WINDOW.into(),
                default_root_directory: cwd.to_string_lossy().into_owned(),
                default_name: "Handoff workspace".into(),
                now: 1,
            },
            &ids,
            "fixture",
            1,
        )?;
        connection.execute(
            "UPDATE sessions SET kind = ?, title = 'Original card' WHERE id = ?",
            params![profile.kind(), SOURCE],
        )?;
        let owner = ShellOwner::new(connection, ownership, || Uuid::new_v4().to_string())?;
        Ok(Self {
            root,
            cwd,
            data,
            executable,
            owner,
        })
    }

    fn launch(&mut self, session: &str, profile: LaunchProfile) -> Result<PathBuf> {
        let capture = self.root.path().join(format!("capture-{session}"));
        let home = self.root.path().join("home");
        fs::create_dir_all(&home)?;
        self.owner.launch_run(
            SessionOptions {
                session_id: session.into(),
                launch: ShellLaunch {
                    profile,
                    executable: self.executable.clone(),
                    argv: vec!["fixture".into(), "fixture".into()],
                    cwd: self.cwd.clone(),
                    data_root: self.data.clone(),
                    inherited_env: Default::default(),
                    env: [
                        ("HOME".into(), home.clone().into_os_string()),
                        ("CODEX_HOME".into(), home.join(".codex").into_os_string()),
                        (
                            "CLAUDE_CONFIG_DIR".into(),
                            home.join(".claude").into_os_string(),
                        ),
                        ("CAPTURE_FILE".into(), capture.clone().into_os_string()),
                        ("TERM".into(), "xterm-256color".into()),
                        ("MATOU_DATA_ROOT".into(), "stale-root".into()),
                        ("MATOU_SESSION_ID".into(), "stale-session".into()),
                    ]
                    .into(),
                    cols: 80,
                    rows: 24,
                },
                terminal: TerminalOptions::new(80, 24, 7, 14),
                journal: JournalOptions::default(),
                restored_history: Vec::new(),
                screen_recovery: None,
                collect_history: false,
            },
            false,
            "",
            Some((
                json!({"model":"fixture"}),
                Vec::new(),
                None,
                None,
                None,
                None,
            )),
            None,
            None,
            LaunchActivity::Record,
        )?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.owner.shells[session].emitted_output && Instant::now() < deadline {
            self.owner.poll(Duration::from_millis(10))?;
        }
        ensure!(
            self.owner.shells[session].emitted_output,
            "fixture did not write READY"
        );
        Ok(capture)
    }

    fn hook(&mut self, event: &str, fields: Value) {
        let scope = self.scope(SOURCE);
        let mut payload = fields;
        payload["hook_event_name"] = json!(event);
        payload["session_id"] = json!("provider-fixture-id");
        let mut observation = Observation::parse(payload.as_object().unwrap());
        observation.hud_payload = Some(payload);
        self.owner.apply_hook(scope, observation, &mut Vec::new());
    }

    fn scope(&self, session: &str) -> Scope {
        let shell = &self.owner.shells[session];
        Scope {
            profile: shell.hook.as_ref().unwrap().profile,
            session_id: session.into(),
            run_id: shell.run_id.clone(),
            generation: GENERATION.into(),
            expected_id: None,
            fork_source_id: None,
        }
    }
}

fn poll_idle_recovery(owner: &mut ShellOwner) -> Vec<OwnerEvent> {
    owner.next_context_reminder_poll = Instant::now();
    let mut events = Vec::new();
    owner.poll_context_reminders(&mut events);
    events
}

fn source_hook(owner: &mut ShellOwner) -> &mut RunHook {
    owner.shells.get_mut(SOURCE).unwrap().hook.as_mut().unwrap()
}

fn source_work_status(owner: &ShellOwner) -> Result<String> {
    Ok(owner.connection.query_row(
        "SELECT work_status FROM sessions WHERE id = ?",
        [SOURCE],
        |row| row.get(0),
    )?)
}

#[test]
fn claude_idle_recovery_requires_confirmed_hooks_and_continuous_idle() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;
    let config = ContextOptimizerConfig::for_data_root(&fixture.data);
    config.set_agent_settings(
        "claude-code",
        AgentOptimizerSettings {
            enabled: false,
            ..Default::default()
        },
    )?;
    let scope = fixture.scope(SOURCE);
    let expire = |owner: &mut ShellOwner| {
        let hook = source_hook(owner);
        let past = Instant::now() - PROVIDER_IDLE_RECOVERY;
        hook.idle_while_running_since = Some(past);
        hook.last_submission = hook.last_submission.map(|_| past);
    };
    let submit = |owner: &mut ShellOwner| {
        owner.apply(
            WorkerEvent {
                session_id: SOURCE.into(),
                run_id: scope.run_id.clone(),
                event: SessionEvent::InputSubmitted(Instant::now()),
            },
            &mut Vec::new(),
        );
    };
    submit(&mut fixture.owner);
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    assert!(source_hook(&mut fixture.owner).last_observation.is_none());
    expire(&mut fixture.owner);
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    assert!(
        source_hook(&mut fixture.owner)
            .idle_while_running_since
            .is_none()
    );

    fixture.hook("SessionStart", json!({}));
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    let hook = source_hook(&mut fixture.owner);
    assert!(hook.last_observation.is_some());
    assert!(hook.idle_while_running_since.is_some());
    expire(&mut fixture.owner);
    let events = poll_idle_recovery(&mut fixture.owner);
    assert_eq!(source_work_status(&fixture.owner)?, "idle");
    assert!(matches!(events.as_slice(), [OwnerEvent::Domain(commit)]
        if commit.first_event_sequence.is_some()
            && commit.result["sessionId"] == SOURCE
            && commit.result["previousStatus"] == "running"
            && commit.result["workStatus"] == "idle"
            && commit.result["graph"]["nodes"][0]["workStatus"] == "idle"));

    submit(&mut fixture.owner);
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    expire(&mut fixture.owner);
    submit(&mut fixture.owner);
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    expire(&mut fixture.owner);
    fixture.hook("UserPromptSubmit", json!({}));
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    let hook = source_hook(&mut fixture.owner);
    assert_eq!(
        hook.hud.snapshot(now() as f64).task_status,
        TaskStatus::Running
    );
    assert!(hook.idle_while_running_since.is_none());

    config.set_agent_settings(
        "claude-code",
        AgentOptimizerSettings {
            cache_monitor: false,
            ..Default::default()
        },
    )?;
    fixture.hook("Stop", json!({}));
    submit(&mut fixture.owner);
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    expire(&mut fixture.owner);
    poll_idle_recovery(&mut fixture.owner);
    assert_eq!(source_work_status(&fixture.owner)?, "idle");

    submit(&mut fixture.owner);
    let question = json!({
        "type": "assistant",
        "message": { "content": [{"type": "tool_use", "id": "ask", "name": "AskUserQuestion"}] }
    });
    source_hook(&mut fixture.owner)
        .hud
        .ingest_live_claude_row(Some(&question));
    expire(&mut fixture.owner);
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    source_hook(&mut fixture.owner)
        .hud
        .ingest_live_claude_row(None);

    fixture
        .owner
        .set_work_status(SOURCE, &mut Vec::new(), |_| Some("needs-input"))?;
    expire(&mut fixture.owner);
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "needs-input");
    Ok(())
}

#[test]
fn idle_recovery_does_not_reclaim_dsh() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::Dsh)?;
    fixture.launch(SOURCE, LaunchProfile::Dsh)?;
    fixture
        .owner
        .set_work_status(SOURCE, &mut Vec::new(), |_| Some("running"))?;
    let hook = source_hook(&mut fixture.owner);
    // Satisfy the hook and HUD checks to isolate the provider check.
    let payload = json!({"hook_event_name": "SessionStart", "session_id": "provider-fixture-id"});
    hook.last_observation = Some(Observation::parse(payload.as_object().unwrap()));
    hook.idle_while_running_since = Some(Instant::now() - PROVIDER_IDLE_RECOVERY);
    assert_eq!(
        hook.hud.snapshot(now() as f64).task_status,
        TaskStatus::Idle
    );
    assert!(poll_idle_recovery(&mut fixture.owner).is_empty());
    assert_eq!(source_work_status(&fixture.owner)?, "running");
    assert!(
        source_hook(&mut fixture.owner)
            .idle_while_running_since
            .is_none()
    );
    Ok(())
}

#[test]
fn handoff_collects_tool_paths_worktree_changes_and_logs_on_demand() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;

    fs::write(fixture.cwd.join(".git/info/exclude"), "/already saved.rs\n")?;
    fs::write(fixture.cwd.join("already saved.rs"), "tool-written fixture")?;
    fs::write(
        fixture.cwd.join("worktree only.rs"),
        "actual changed content",
    )?;
    let entry = ContextGuardStore::open(&fixture.data)?.save_log(
        SOURCE,
        "Bash",
        "cargo test",
        "truncated fixture",
    )?;
    fixture.hook("SessionStart", json!({}));
    fixture.hook(
        "PostToolUse",
        json!({
            "tool_name":"MultiEdit", "tool_use_id":"edit-1",
            "tool_input":{"file_path":fixture.cwd.join("already saved.rs")},
        }),
    );
    fixture.hook(
        "PostToolUseFailure",
        json!({
            "tool_name":"Bash", "tool_use_id":"test-1",
            "tool_input":{"command":"cargo test TOKEN=fixture"},
            "tool_response":{"exit_code":17},
        }),
    );
    let brief = fixture
        .owner
        .session_handoff_brief(SOURCE, &fixture.data)
        .unwrap();
    assert!(
        brief
            .modified_files
            .contains(&"already saved.rs".to_owned())
    );
    assert!(
        brief
            .modified_files
            .contains(&"worktree only.rs".to_owned())
    );
    assert!(brief.markdown.contains(&entry.id));
    assert_eq!(brief.log_ids, [entry.id]);
    assert!(
        brief
            .recent_tools
            .iter()
            .any(|tool| tool.exit_code == Some(17) && tool.succeeded == Some(false))
    );
    Ok(())
}

#[test]
fn rescue_creates_and_submits_one_first_prompt_in_each_managed_profile() -> Result<()> {
    for profile in [
        LaunchProfile::ClaudeCode,
        LaunchProfile::Codex,
        LaunchProfile::Antigravity,
        LaunchProfile::Dsh,
    ] {
        let mut fixture = Fixture::new(profile)?;
        fixture.launch(SOURCE, profile)?;
        let (created, mut prompt, handoff_source) = start_context_rescue(
            &mut fixture.owner,
            &fixture.data,
            GENERATION,
            WINDOW,
            3,
            SOURCE,
            None,
            None,
        )?
        .unwrap();
        assert_eq!(created["session"]["kind"], profile.kind());
        let source = fixture.owner.session(SOURCE)?.unwrap();
        assert_eq!(created["session"]["cwd"], source.cwd);
        assert_eq!(
            created["session"]["executionContextId"],
            source.execution_context_id
        );
        assert_eq!(created["session"]["taskId"], source.task_id);
        assert_eq!(
            created["scene"]["id"],
            fixture
                .owner
                .notification_scene_id(WINDOW, SOURCE)?
                .unwrap()
        );
        assert_eq!(fixture.owner.hierarchy(WINDOW)?.session.unwrap().id, SOURCE);
        let card = prompt.session.clone();
        let capture = fixture.launch(&card, profile)?;
        let environment = fs::read_to_string(capture.with_extension("env"))?;
        assert_eq!(
            environment.lines().collect::<Vec<_>>(),
            [
                fixture.data.to_str().unwrap(),
                &card,
                fixture.cwd.to_str().unwrap()
            ]
        );
        assert_eq!(
            prompt.poll(&mut fixture.owner, false, Instant::now(), now()),
            None
        );
        assert_eq!(fs::metadata(&capture)?.len(), 0);

        // The fake PTY substitutes for a live provider. There is no model request.
        fixture
            .owner
            .shells
            .get_mut(&card)
            .unwrap()
            .hook
            .as_mut()
            .unwrap()
            .rescue_ready = true;
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            fixture.owner.poll(Duration::from_millis(10))?;
            if let Some(outcome) = prompt.poll(&mut fixture.owner, false, Instant::now(), now()) {
                assert_eq!(outcome, RescueDelivery::Delivered, "profile {profile:?}");
                break;
            }
            ensure!(Instant::now() < end, "fixture did not receive input");
        }
        fixture
            .owner
            .show_handoff_source(card.clone(), handoff_source);
        let scene = created["scene"]["id"].as_str().unwrap();
        let projected_source = |owner: &ShellOwner| -> Result<Value> {
            let graph = owner.graph(scene, Some(WINDOW))?;
            let node = graph["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|node| node["sessionId"] == card)
                .context("rescue card in graph")?;
            Ok(node["handoffSource"].clone())
        };
        assert_eq!(projected_source(&fixture.owner)?["sourceSessionId"], SOURCE);
        assert_eq!(
            projected_source(&fixture.owner)?["sourceTitle"],
            source.title
        );
        fixture.owner.context_user_submitted(&card);
        assert!(projected_source(&fixture.owner)?.is_null());

        let (_, mut replay, _) = start_context_rescue(
            &mut fixture.owner,
            &fixture.data,
            GENERATION,
            WINDOW,
            3,
            SOURCE,
            None,
            None,
        )?
        .unwrap();
        assert_eq!(replay.session, card);
        assert!(!replay.needs_launch());
        assert_eq!(
            replay.poll(&mut fixture.owner, false, Instant::now(), now()),
            Some(RescueDelivery::Delivered)
        );
        thread::sleep(Duration::from_millis(30));
        let received = fs::read(&capture)?;
        let expected = format!(
            "\x1b[200~{}\x1b[201~\r",
            prompt.markdown.replace('\n', "\r")
        );
        ensure!(
            received == expected.as_bytes(),
            "profile {profile:?} received {} bytes, expected exactly {} bytes in one paste and one Enter",
            received.len(),
            expected.len()
        );
    }
    Ok(())
}

#[test]
fn handoff_maps_only_supported_source_permissions() {
    use LaunchProfile::{Antigravity, ClaudeCode, Codex, Dsh};
    for (from, mode, to, expected) in [
        (Codex, "fullAccess", Antigravity, "turbo"),
        (ClaudeCode, "bypassPermissions", Codex, "fullAccess"),
        (Antigravity, "acceptEdits", ClaudeCode, "acceptEdits"),
        (Codex, "approveForMe", ClaudeCode, "acceptEdits"),
        (Antigravity, "auto", ClaudeCode, "acceptEdits"),
        (Antigravity, "auto", Codex, "approveForMe"),
        (ClaudeCode, "plan", Codex, "readOnly"),
        (ClaudeCode, "dontAsk", Antigravity, "plan"),
        (Antigravity, "ask", Codex, "readOnly"),
        (ClaudeCode, "manual", Antigravity, "ask"),
        (Codex, "askForApproval", ClaudeCode, "acceptEdits"),
        (ClaudeCode, "dontAsk", ClaudeCode, "dontAsk"),
        (Codex, "bypassPermissions", Codex, "fullAccess"),
    ] {
        assert_eq!(handoff_permission(from, to, mode), Some(expected));
        assert_eq!(crate::host::normalize_provider_permission(to, expected), Some(expected));
    }
    assert_eq!(handoff_permission(Dsh, ClaudeCode, "bypassPermissions"), None);
    assert_eq!(handoff_permission(ClaudeCode, Dsh, "manual"), None);
    assert_eq!(handoff_permission(ClaudeCode, ClaudeCode, "auto"), None);
    assert_eq!(handoff_permission(ClaudeCode, Codex, "turbo"), None);
}

#[test]
fn rescue_inherits_turbo_on_first_launch_without_copying_source_identity() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::Antigravity)?;
    fixture.launch(SOURCE, LaunchProfile::Antigravity)?;
    fixture.owner.connection.execute(
        "INSERT INTO provider_bindings
         (id, session_id, provider, provider_session_id, resume_state, metadata_json,
          validated_at, created_at, updated_at)
         VALUES ('source-binding', ?, 'antigravity', 'original', 'available', ?, 1, 1, 1)",
        params![SOURCE, json!({"permissionMode":"turbo","model":"source-only"}).to_string()],
    )?;
    for (request, target, expected) in [
        (41, "claude-code", "bypassPermissions"),
        (42, "codex", "fullAccess"),
        (43, "antigravity", "turbo"),
    ] {
        let (_, prompt, _) = start_context_rescue(
            &mut fixture.owner, &fixture.data, GENERATION, WINDOW,
            request, SOURCE, Some(target), None,
        )?.unwrap();
        assert!(fixture.owner.fresh_sibling_session(&prompt.session)?);
        let binding = fixture.owner.environment_provider_binding(&prompt.session, target)?.unwrap();
        assert!(!binding.resumable);
        assert_eq!(binding.metadata, json!({"permissionMode":expected}));
        if target == "claude-code" {
            use matou_native_core::provider_launch::{ClaudeTarget, prepare_managed_claude_launch};
            fs::write(fixture.data.join("provider-config.json"), json!({
                "version": 1, "activeProviderIds": {"claude-code":"fixture"},
                "providers": {"claude-code":[{
                    "id":"fixture", "endpoint":"https://example.invalid",
                    "apiKey":"fixture-key", "model":"opus"
                }]}
            }).to_string())?;
            let plan = prepare_managed_claude_launch(
                &fixture.data, &fixture.cwd, &binding.metadata,
                Some(ClaudeTarget::New {
                    assignments: None, budget_preferences: None, infer_unmatched_role: true,
                }),
                [("MATOU_CLAUDE_COMMAND".into(), fixture.executable.clone().into_os_string())].into(),
                80, 24,
            )?;
            assert!(plan.launch.argv.iter().any(|arg| arg == "--dangerously-skip-permissions"));
        }
    }
    Ok(())
}

#[test]
fn rescue_can_create_a_cross_agent_sibling_without_touching_source() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;
    let transcript = fixture.root.path().join("static.jsonl");
    fs::write(
        &transcript,
        json!({"type":"user","message":{"role":"user","content":[
            {"type":"text","text":"下一任请先核对截图描述"},
            {"type":"image","source":{"type":"base64","data":"IMAGE_BYTES_MUST_STAY_OUT"}}
        ]}})
        .to_string(),
    )?;
    source_hook(&mut fixture.owner).claude_transcript = Some(transcript);
    let supplement = "继续检查跨 Agent 交接 api_key=secret-value";
    let preview = fixture
        .owner
        .session_handoff_brief_with_options(SOURCE, &fixture.data, Some("codex"), Some(supplement))
        .unwrap();
    assert!(
        preview
            .markdown
            .contains("下一任请先核对截图描述\n（原消息含截图，交接单仅含文字）")
    );
    assert!(!preview.markdown.contains("IMAGE_BYTES_MUST_STAY_OUT"));
    let source_before = fixture.owner.session(SOURCE)?.unwrap();
    let (created, prompt, _) = start_context_rescue(
        &mut fixture.owner,
        &fixture.data,
        GENERATION,
        WINDOW,
        31,
        SOURCE,
        Some("codex"),
        Some(supplement),
    )?
    .unwrap();
    assert_eq!(preview.markdown, prompt.markdown);
    assert_eq!(created["session"]["kind"], "codex");
    assert_eq!(created["session"]["cwd"], source_before.cwd);
    assert_eq!(fixture.owner.session(SOURCE)?.unwrap().kind, "claude-code");
    assert_eq!(
        fixture.owner.session(SOURCE)?.unwrap().title,
        source_before.title
    );
    assert!(prompt.markdown.contains("本次交接补充交代"));
    assert!(prompt.markdown.contains("[REDACTED]"));

    let error = match start_context_rescue(
        &mut fixture.owner,
        &fixture.data,
        GENERATION,
        WINDOW,
        32,
        SOURCE,
        Some("unknown-agent"),
        None,
    ) {
        Err(error) => error,
        Ok(_) => anyhow::bail!("invalid target unexpectedly created a rescue"),
    };
    assert!(error.to_string().contains("Unsupported handoff target"));
    Ok(())
}

fn preview_for(fixture: &mut Fixture, key: HandoffPreviewKey, time: Instant) -> HandoffBrief {
    if let Some(brief) = fixture.owner.handoff_previews.by_key(&key, time) {
        return brief;
    }
    let source = fixture.owner.prepare_session_handoff(key.clone()).unwrap();
    let brief = build_handoff_from_snapshot(source);
    fixture.owner.handoff_previews.insert(key, brief, time)
}

#[test]
fn handoff_preview_cache_keys_expiry_lru_and_size_are_bounded() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;
    let time = Instant::now();
    let mut key = HandoffPreviewKey::new(
        SOURCE,
        None,
        Some("first"),
        HandoffContentMode::Brief,
        &fixture.data,
    );
    let first = preview_for(&mut fixture, key.clone(), time);
    let first_id = first.brief_id.as_deref().unwrap();
    assert_eq!(preview_for(&mut fixture, key.clone(), time), first);
    let variants = [
        HandoffPreviewKey {
            target_kind: Some("codex".into()),
            ..key.clone()
        },
        HandoffPreviewKey {
            supplement: Some("second".into()),
            ..key.clone()
        },
        HandoffPreviewKey {
            content_mode: HandoffContentMode::Recent,
            ..key.clone()
        },
        HandoffPreviewKey {
            locale: sessions::InterfaceLocale::English,
            ..key.clone()
        },
    ];
    for changed in variants {
        assert_ne!(
            preview_for(&mut fixture, changed.clone(), time).brief_id,
            first.brief_id
        );
        assert_eq!(
            fixture
                .owner
                .handoff_previews
                .by_id(first_id, &changed, time),
            Err("preview-inputs-changed")
        );
    }
    assert_eq!(
        fixture
            .owner
            .handoff_previews
            .by_id(first_id, &key, time + HANDOFF_PREVIEW_TTL),
        Err("preview-expired")
    );
    let time = time + HANDOFF_PREVIEW_TTL;
    let first = fixture
        .owner
        .handoff_previews
        .insert(key.clone(), first, time);
    let first_id = first.brief_id.as_deref().unwrap();
    // One hit moves the original to the back of the LRU.
    for index in 0..HANDOFF_PREVIEW_COUNT - 1 {
        key.supplement = Some(format!("edit {index}"));
        fixture
            .owner
            .handoff_previews
            .insert(key.clone(), first.clone(), time);
    }
    let original_key = HandoffPreviewKey {
        supplement: Some("first".into()),
        ..key.clone()
    };
    assert!(
        fixture
            .owner
            .handoff_previews
            .by_id(first_id, &original_key, time)
            .is_ok()
    );
    let oldest = HandoffPreviewKey {
        supplement: Some("edit 0".into()),
        ..key.clone()
    };
    let evicted = fixture
        .owner
        .handoff_previews
        .entries
        .front()
        .unwrap()
        .brief
        .brief_id
        .clone()
        .unwrap();
    key.supplement = Some("new key".into());
    fixture
        .owner
        .handoff_previews
        .insert(key.clone(), first.clone(), time);
    assert_eq!(
        fixture
            .owner
            .handoff_previews
            .by_id(&evicted, &oldest, time),
        Err("preview-evicted")
    );
    assert!(
        fixture
            .owner
            .handoff_previews
            .by_id(first_id, &original_key, time)
            .is_ok()
    );

    let mut large = first;
    large.modified_files = vec!["x".repeat(HANDOFF_PREVIEW_BYTES / 2)];
    for index in 0..3 {
        key.supplement = Some(format!("large {index}"));
        let inserted = fixture
            .owner
            .handoff_previews
            .insert(key.clone(), large.clone(), time);
        assert!(inserted.brief_id.is_some());
        assert!(fixture.owner.handoff_previews.bytes <= HANDOFF_PREVIEW_BYTES);
    }
    large.modified_files[0] = "x".repeat(HANDOFF_PREVIEW_BYTES + 1);
    key.supplement = Some("oversized".into());
    assert!(
        fixture
            .owner
            .handoff_previews
            .insert(key, large, time)
            .brief_id
            .is_none()
    );
    assert_eq!(fixture.owner.handoff_previews.entries.len(), 1);
    Ok(())
}

#[test]
fn handoff_operation_recovers_the_card_without_rereading_or_resending() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;
    let path = fixture
        .root
        .path()
        .join("sk-source-transcript-fixture.jsonl");
    let row =
        |content| json!({"type":"user","message":{"role":"user","content":content}}).to_string();
    fs::write(&path, row("original preview request"))?;
    source_hook(&mut fixture.owner).claude_transcript = Some(path.clone());
    let canvas = fixture
        .owner
        .notification_scene_id(WINDOW, SOURCE)?
        .unwrap();
    let request = |id: &str, brief_id: Option<&str>, target_kind: &str| {
        // Exercise the existing wire name and the default compatibility fields.
        serde_json::from_value::<HostCommand>(json!({"RescueSessionWithHandoff": {
            "request_id": 98, "session_id": SOURCE, "target_kind": target_kind,
            "supplement": "Keep this exact draft", "content_mode": "brief",
            "brief_id": brief_id, "operation_id": id, "origin_canvas_id": canvas,
            "resume_native": true,
        }}))
        .unwrap()
    };
    let data = fixture.data.clone();
    let submit = |owner: &mut ShellOwner, command: &HostCommand| {
        let request = HandoffSubmission::from_command(command, &data).unwrap();
        start_handoff_submission(owner, &request, GENERATION, WINDOW, Some(&canvas))
    };
    let RescueStart::Reply(previewed) = submit(
        &mut fixture.owner,
        &request("operation-one", Some("previous-process-preview"), "codex"),
    )?
    else {
        panic!("a missing preview must not create a card");
    };
    assert_eq!(previewed["phase"], "previewed");
    assert_eq!(previewed["reason"], "preview-not-found");
    assert_eq!(previewed["refreshed"], true);
    assert!(previewed["sessionId"].is_null());
    let id = previewed["briefId"].as_str().unwrap();
    let frozen = previewed["preview"]["markdown"].as_str().unwrap();
    assert!(fs::File::open(previewed["preview"]["snapshot"]["path"].as_str().unwrap()).is_ok());
    fs::write(
        &path,
        format!(
            "{}\n{}",
            row("original preview request"),
            row("new, unconfirmed source request")
        ),
    )?;
    let command = request("operation-one", Some(id), "codex");
    let RescueStart::Pending(initial) = submit(&mut fixture.owner, &command)? else {
        panic!("valid preview must create a target");
    };
    assert_eq!(initial.prompt.markdown, frozen);
    assert!(
        !initial
            .prompt
            .markdown
            .contains("unconfirmed source request")
    );
    let card = initial.prompt.session.clone();
    assert_eq!(initial.created["session"]["kind"], "codex");
    let RescueStart::Reply(delivering) = submit(&mut fixture.owner, &command)? else {
        panic!("retry during delivery must return the existing target");
    };
    assert_eq!(delivering["phase"], "delivering");
    assert_eq!(delivering["sessionId"], card);

    // Simulate a crash after committing the card and before reserving the
    // prompt. The fixture has not written any bytes to a terminal yet.
    drop(initial);
    fixture.owner.handoff_operations.clear();
    fixture.owner.control_storage().execute(
        "DELETE FROM command_deduplication WHERE command_id = ?",
        [format!("host-rescue-prompt:{card}")],
    )?;
    let RescueStart::Reply(created) =
        submit(&mut fixture.owner, &request("operation-one", None, "codex"))?
    else {
        panic!("a retry without the original preview must not send");
    };
    assert_eq!(created["phase"], "cardCreated");
    assert_eq!(created["sessionId"], card);
    assert_eq!(created["briefId"], id);
    let RescueStart::Pending(mut resumed) = submit(&mut fixture.owner, &command)? else {
        panic!("a safe retry should reuse the target and frozen preview");
    };
    assert_eq!(resumed.prompt.session, card);
    assert_eq!(resumed.prompt.markdown, frozen);
    fixture.owner.handoff_operations.clear();
    let RescueStart::Reply(uncertain) = submit(&mut fixture.owner, &command)? else {
        panic!("a surviving delivery reservation must fence automatic replay");
    };
    assert_eq!(uncertain["phase"], "uncertain");
    assert_eq!(uncertain["sessionId"], card);
    assert!(uncertain.get("markdown").is_none());

    let capture = fixture.launch(&card, LaunchProfile::Codex)?;
    fixture
        .owner
        .shells
        .get_mut(&card)
        .unwrap()
        .hook
        .as_mut()
        .unwrap()
        .rescue_ready = true;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.owner.poll(Duration::from_millis(10))?;
        if let Some(delivery) =
            resumed
                .prompt
                .poll(&mut fixture.owner, false, Instant::now(), now())
        {
            assert_eq!(delivery, RescueDelivery::Delivered);
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "fixture did not receive the frozen prompt"
        );
    }
    let RescueStart::Reply(delivered) = submit(&mut fixture.owner, &command)? else {
        panic!("a delivery receipt must return the same target");
    };
    assert_eq!(delivered["phase"], "delivered");
    assert_eq!(delivered["sessionId"], card);
    assert_eq!(
        fs::read_to_string(capture)?,
        format!("\x1b[200~{}\x1b[201~\r", frozen.replace('\n', "\r"))
    );

    let bad = request("operation-failed", None, "unknown-agent");
    let RescueStart::Reply(failed_preview) = submit(&mut fixture.owner, &bad)? else {
        panic!("submission without a confirmed preview must stop");
    };
    let invalid = request(
        "operation-failed",
        failed_preview["briefId"].as_str(),
        "unknown-agent",
    );
    for _ in 0..2 {
        let RescueStart::Reply(failed) = submit(&mut fixture.owner, &invalid)? else {
            panic!("invalid provider must fail before creating a card");
        };
        assert_eq!(failed["phase"], "failed");
        assert!(failed["sessionId"].is_null());
    }
    assert!(
        submit(
            &mut fixture.owner,
            &request("operation-one", Some(id), "dsh")
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn claude_native_handoff_falls_back_or_recovers_one_fork_and_one_prompt() -> Result<()> {
    exercise_claude_native_handoff(
        Some("  保留原文\n下一行  "),
        "\x1b[200~  保留原文\r下一行  \x1b[201~\r",
    )
}

#[test]
fn claude_native_handoff_delivers_the_default_prompt_once() -> Result<()> {
    exercise_claude_native_handoff(
        None,
        "\x1b[200~接着上一段继续；先说你停在哪，有活就干，完成就说完成并等我指令。\x1b[201~\r",
    )
}

#[test]
fn codex_native_handoff_waits_for_trust_and_delivers_only_once() -> Result<()> {
    exercise_codex_native_handoff(false)
}

#[test]
fn codex_native_handoff_yields_to_user_input_and_replays_not_sent() -> Result<()> {
    exercise_codex_native_handoff(true)
}

fn exercise_codex_native_handoff(yield_to_user: bool) -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::Codex)?;
    assert_eq!(
        fixture
            .owner
            .handoff_capabilities(SOURCE)?
            .native_resume_reason,
        Some("no-fork-binding")
    );
    let original_input = fixture.launch(SOURCE, LaunchProfile::Codex)?;
    let codex_home = fixture.root.path().join("home/.codex");
    let sessions_dir = codex_home.join("sessions");
    fs::create_dir_all(&sessions_dir)?;
    let parent = Uuid::new_v4();
    let child = Uuid::new_v4();
    let cwd = fixture.cwd.clone();
    let rollout = |id: Uuid, forked_from: Option<Uuid>, timestamp: Value| -> Result<PathBuf> {
        let path = sessions_dir.join(format!("rollout-fixture-{id}.jsonl"));
        fs::write(
            &path,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{
                    "id": id.to_string(), "cwd": cwd, "timestamp": timestamp,
                    "forked_from_id": forked_from.map(|parent| parent.to_string()),
                }})
            ),
        )?;
        Ok(path)
    };
    let parent_rollout = rollout(parent, None, json!("2026-01-01T12:00:00.000Z"))?;
    let hook = |fixture: &mut Fixture, card: &str, event: &str, id: Uuid, path: &Path| {
        let scope = fixture.scope(card);
        let payload = json!({
            "hook_event_name":event, "session_id":id.to_string(), "cwd":fixture.cwd,
            "transcript_path":path, "turn_id":"test-turn",
        });
        let payload = payload.as_object().unwrap();
        let mut observation = Observation::parse(payload);
        observation.codex = Some(codex_events::Hook::parse(payload, event));
        fixture
            .owner
            .apply_hook(scope, observation, &mut Vec::new());
    };

    hook(
        &mut fixture,
        SOURCE,
        "SessionStart",
        parent,
        &parent_rollout,
    );
    fixture
        .owner
        .set_work_status(SOURCE, &mut Vec::new(), |_| Some("idle"))?;
    assert_eq!(
        fixture
            .owner
            .handoff_capabilities(SOURCE)?
            .native_resume_reason,
        Some("source-not-ready")
    );
    hook(
        &mut fixture,
        SOURCE,
        "UserPromptSubmit",
        parent,
        &parent_rollout,
    );
    let canvas = fixture
        .owner
        .notification_scene_id(WINDOW, SOURCE)?
        .unwrap();
    let data = fixture.data.clone();
    let draft = "  请继续\n保留空格  ";
    let submit = |owner: &mut ShellOwner, operation: &str, supplement: Option<&str>| {
        let command = HostCommand::SubmitHandoffPreview {
            request_id: 1,
            session_id: SOURCE.into(),
            target_kind: Some("codex".into()),
            supplement: supplement.map(str::to_owned),
            content_mode: HandoffContentMode::Brief,
            brief_id: None,
            operation_id: Some(operation.into()),
            origin_canvas_id: Some(canvas.clone()),
            resume_native: true,
        };
        let request = HandoffSubmission::from_command(&command, &data).unwrap();
        start_handoff_submission(owner, &request, GENERATION, WINDOW, Some(&canvas))
    };
    assert_eq!(
        fixture
            .owner
            .handoff_capabilities(SOURCE)?
            .native_resume_reason,
        Some("source-busy")
    );
    let RescueStart::Reply(fallback) = submit(&mut fixture.owner, "busy", Some(draft))? else {
        panic!("a busy Codex card must show a brief before creating a card");
    };
    assert_eq!(fallback["nativeResumeFallback"], true);
    assert_eq!(fallback["reason"], "source-busy");
    assert_eq!(fallback["preview"]["contentMode"], "brief");
    assert!(fallback["sessionId"].is_null());
    assert!(fallback["briefId"].is_string());

    hook(&mut fixture, SOURCE, "Stop", parent, &parent_rollout);
    let available = fixture.owner.handoff_capabilities(SOURCE)?;
    assert!(available.native_resume, "{available:?}");
    assert!(available.resume_boundary.is_none());
    let original = fixture.owner.session(SOURCE)?.unwrap();
    let original_run = fixture.owner.shells[SOURCE].run_id.clone();
    let supplement = (!yield_to_user).then_some(draft);
    let RescueStart::Pending(pending) = submit(&mut fixture.owner, "native", supplement)? else {
        panic!("an idle Codex card must create a native fork");
    };
    assert_eq!(pending.created["session"]["title"], "Original card · 续");
    assert_eq!(pending.created["session"]["cwd"], original.cwd);
    let mut prompt = pending.prompt;
    if yield_to_user {
        assert_eq!(
            prompt.markdown,
            "接着上一段继续；先说你停在哪，有活就干，完成就说完成并等我指令。"
        );
    }
    let target = prompt.session.clone();
    let record = fixture.owner.pending_codex_fork(&target)?.unwrap();
    assert_eq!(record.worktree_mode, "current");
    assert_eq!(record.source_provider_session_id, parent.to_string());
    assert_eq!(record.source_session_id, SOURCE);
    assert!(!fixture.owner.connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM session_relations_current WHERE from_session_id = ?
         AND relation_kind IN ('forked-from', 'derived-from'))",
        [&target],
        |row| row.get::<_, bool>(0),
    )?);
    let RescueStart::Reply(duplicate) = submit(&mut fixture.owner, "native", supplement)? else {
        panic!("a repeated click must reuse the active card");
    };
    assert_eq!(duplicate["phase"], "delivering");
    assert_eq!(duplicate["sessionId"], target);
    fixture.owner.handoff_operations.clear();
    let RescueStart::Reply(restarted) = submit(&mut fixture.owner, "native", supplement)? else {
        panic!("an unacknowledged reservation must fence replay");
    };
    assert_eq!(restarted["phase"], "uncertain");
    assert_eq!(restarted["sessionId"], target);

    if !yield_to_user {
        assert!(
            fixture
                .owner
                .fail_claude_fork(&target, "fixture failed before launch")?
        );
        assert!(prompt.may_retry_launch());
        assert_eq!(
            prompt.poll(&mut fixture.owner, true, Instant::now(), now()),
            Some(RescueDelivery::NotSent)
        );
        assert!(fixture.owner.release_unsent_handoff(&target)?);
        let RescueStart::Pending(retried) = submit(&mut fixture.owner, "native", supplement)?
        else {
            panic!("a failed Codex fork must retry on its existing card");
        };
        assert_eq!(retried.prompt.session, target);
        prompt = retried.prompt;
    }
    let capture = fixture.root.path().join("codex-fork-input");
    let executable = fixture.root.path().join("codex-fork-fixture");
    fs::write(
        &executable,
        r#"#!/bin/sh
set -eu
/bin/stty raw -echo
printf '%s\n' "$@" > "$CAPTURE_FILE.argv"
printf '\033[1mTrust this folder?\033[0m\r\n Trust and continue\r\n Back to Agent Command Center\r\n'
/bin/dd bs=1 count=1 of="$CAPTURE_FILE.consent" 2>/dev/null
printf '\033[?2004hREADY\r\n'
if [ -n "$FIXTURE_TITLE_ID" ]; then
    printf '\033]0;%s...\007' "$FIXTURE_TITLE_ID"
fi
exec /bin/cat > "$CAPTURE_FILE"
"#,
    )?;
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700))?;
    fixture.owner.provider_environment = Some(
        [
            ("CODEX_HOME".into(), codex_home.clone().into_os_string()),
            ("MATOU_CODEX_COMMAND".into(), executable.into_os_string()),
            ("CAPTURE_FILE".into(), capture.clone().into_os_string()),
            (
                "HOME".into(),
                fixture.root.path().join("home").into_os_string(),
            ),
            (
                "FIXTURE_TITLE_ID".into(),
                if yield_to_user {
                    "".into()
                } else {
                    child.to_string()[..29].into()
                },
            ),
        ]
        .into(),
    );
    fixture.owner.launch_codex_fork(
        &target,
        TerminalOptions::new(80, 24, 7, 14),
        &fixture.data,
        LaunchActivity::Record,
    )?;
    let end = Instant::now() + Duration::from_secs(5);
    while !fixture.owner.codex_handoff_waiting_for_trust(&target) {
        ensure!(Instant::now() < end, "Codex trust screen did not arrive");
        fixture.owner.poll(Duration::from_millis(10))?;
    }
    let argv = fs::read_to_string(capture.with_extension("argv"))?;
    assert!(argv.ends_with(&format!("fork\n{parent}\n")), "{argv}");
    assert!(argv.contains(r#"tui.terminal_title=["thread-id"]"#));
    let after_trust_wait = Instant::now() + Duration::from_secs(75);
    fixture
        .owner
        .shells
        .get_mut(&target)
        .unwrap()
        .hook
        .as_mut()
        .unwrap()
        .deadline = Some(Instant::now() - Duration::from_secs(1));
    fixture.owner.poll(Duration::ZERO)?;
    assert_eq!(
        fixture.owner.handoff_fork_state(&target)?.as_deref(),
        Some("starting")
    );
    assert_eq!(
        prompt.poll(&mut fixture.owner, false, after_trust_wait, now()),
        None
    );
    assert!(fixture.owner.rescue_terminal(&target, true).is_none());

    let write_user = |owner: &ShellOwner, bytes: &[u8]| -> Result<()> {
        let (reply, result) = mpsc::channel();
        owner.send(
            &target,
            WorkerCommand::Write {
                bytes: bytes.to_vec(),
                origin: InputOrigin::User,
                reply,
            },
        )?;
        result.recv_timeout(Duration::from_secs(2))??;
        Ok(())
    };
    let child_rollout = rollout(child, Some(parent), json!(now() + 1))?;
    write_user(&fixture.owner, b"\r")?;
    while !capture.exists() {
        ensure!(
            Instant::now() < end,
            "Codex fixture did not leave the trust screen"
        );
        fixture.owner.poll(Duration::from_millis(10))?;
    }
    if yield_to_user {
        hook(&mut fixture, &target, "SessionStart", child, &child_rollout);
    } else {
        while fixture.owner.rescue_terminal(&target, true).is_none() {
            ensure!(
                Instant::now() < end,
                "Codex did not bind its child rollout from the terminal title"
            );
            fixture.owner.poll(Duration::from_millis(10))?;
        }
    }
    hook(&mut fixture, &target, "SessionStart", child, &child_rollout);
    assert_eq!(
        fixture.owner.handoff_fork_state(&target)?.as_deref(),
        Some("succeeded")
    );
    assert!(fixture.owner.rescue_terminal(&target, true).is_some());
    assert_eq!(
        prompt.poll(&mut fixture.owner, false, after_trust_wait, now()),
        None
    );

    if yield_to_user {
        let (reply, received) = mpsc::channel();
        fixture.owner.send(&target, WorkerCommand::View { reply })?;
        received.recv_timeout(Duration::from_secs(2))??;
        assert_eq!(
            prompt.poll(&mut fixture.owner, false, after_trust_wait, now()),
            None
        );
        prompt.yield_to_user_input();
        write_user(&fixture.owner, b"my own first message")?;
    }
    let expected = if yield_to_user {
        RescueDelivery::NotSent
    } else {
        RescueDelivery::Delivered
    };
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.owner.poll(Duration::from_millis(10))?;
        if let Some(delivery) = prompt.poll(&mut fixture.owner, false, after_trust_wait, now()) {
            assert_eq!(delivery, expected);
            break;
        }
        ensure!(
            Instant::now() < end,
            "Codex handoff did not produce a delivery receipt"
        );
    }
    fixture.owner.handoff_operations.clear();
    let RescueStart::Reply(replay) = submit(&mut fixture.owner, "native", supplement)? else {
        panic!("a completed operation must replay the original receipt");
    };
    assert_eq!(
        replay["phase"],
        if yield_to_user {
            "notSent"
        } else {
            "delivered"
        }
    );
    assert_eq!(replay["sessionId"], target);
    let expected_input = if yield_to_user {
        "my own first message"
    } else {
        "\x1b[200~  请继续\r保留空格  \x1b[201~\r"
    };
    while fs::read_to_string(&capture)? != expected_input {
        ensure!(
            Instant::now() < end,
            "unexpected Codex input: {:?}",
            fs::read_to_string(&capture)?
        );
        fixture.owner.poll(Duration::from_millis(10))?;
    }
    assert_eq!(fs::read(&original_input)?, b"");
    assert_eq!(fixture.owner.shells[SOURCE].run_id, original_run);
    assert_eq!(fixture.owner.session(SOURCE)?.unwrap(), original);
    Ok(())
}

fn exercise_claude_native_handoff(
    supplement: Option<&str>,
    expected_pty_input: &str,
) -> Result<()> {
    use matou_native_core::provider_launch::prepare_claude_fork;

    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    let original_input = fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;
    fixture.hook("SessionStart", json!({}));
    fixture.hook("UserPromptSubmit", json!({}));
    fixture.hook("Stop", json!({}));
    fixture.owner.connection.execute(
        "UPDATE provider_bindings SET metadata_json=json_set(metadata_json, '$.canFork', json('true'))
         WHERE session_id = ?",
        [SOURCE],
    )?;
    let canvas = fixture
        .owner
        .notification_scene_id(WINDOW, SOURCE)?
        .unwrap();
    let data = fixture.data.clone();
    let submit = |owner: &mut ShellOwner,
                  op: &str,
                  native: bool,
                  brief_id: Option<&str>,
                  supplement: Option<&str>| {
        let command = HostCommand::SubmitHandoffPreview {
            request_id: 1,
            session_id: SOURCE.into(),
            target_kind: Some("claude-code".into()),
            supplement: supplement.map(str::to_owned),
            content_mode: HandoffContentMode::Brief,
            brief_id: brief_id.map(str::to_owned),
            operation_id: Some(op.into()),
            origin_canvas_id: Some(canvas.clone()),
            resume_native: native,
        };
        let request = HandoffSubmission::from_command(&command, &data).unwrap();
        start_handoff_submission(owner, &request, GENERATION, WINDOW, Some(&canvas))
    };
    let fallback_supplement = Some("保留原文");
    fixture
        .owner
        .set_work_status(SOURCE, &mut Vec::new(), |_| Some("running"))?;
    let capabilities = fixture.owner.handoff_capabilities(SOURCE)?;
    assert!(!capabilities.native_resume);
    assert_eq!(capabilities.native_resume_reason, Some("source-busy"));
    let RescueStart::Reply(fallback) =
        submit(&mut fixture.owner, "busy", true, None, fallback_supplement)?
    else {
        panic!("a busy source must return preview A before creating a target");
    };
    assert_eq!(fallback["nativeResumeFallback"], true);
    assert_eq!(fallback["preview"]["contentMode"], "brief");
    assert!(fallback["sessionId"].is_null());
    assert_eq!(
        fixture.owner.connection.query_row(
            "SELECT count(*) FROM sessions WHERE archived_at IS NULL",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        1
    );
    assert_eq!(
        fixture.owner.connection.query_row(
            "SELECT count(*) FROM session_fork_intents",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        0
    );
    let RescueStart::Pending(brief) = submit(
        &mut fixture.owner,
        "busy",
        false,
        fallback["briefId"].as_str(),
        fallback_supplement,
    )?
    else {
        panic!("confirming fallback A must create a normal Claude card");
    };
    assert_eq!(brief.created["session"]["kind"], "claude-code");
    assert!(brief.prompt.markdown.contains("保留原文"));
    assert!(
        fixture
            .owner
            .pending_claude_fork(&brief.prompt.session)?
            .is_none()
    );

    fixture
        .owner
        .set_work_status(SOURCE, &mut Vec::new(), |_| Some("idle"))?;
    let capabilities = fixture.owner.handoff_capabilities(SOURCE)?;
    assert!(capabilities.native_resume, "{capabilities:?}");
    assert!(capabilities.resume_boundary.is_none());
    let original = fixture.owner.session(SOURCE)?.unwrap();
    let original_run = fixture.owner.shells[SOURCE].run_id.clone();
    let submit_native = |owner: &mut ShellOwner| submit(owner, "resume", true, None, supplement);
    let RescueStart::Pending(initial) = submit_native(&mut fixture.owner)? else {
        panic!("an idle Claude session must create a native fork");
    };
    let target = initial.prompt.session.clone();
    assert_eq!(initial.created["session"]["title"], "Original card · 续");
    assert_eq!(initial.created["session"]["cwd"], original.cwd);
    assert_eq!(fixture.owner.session(SOURCE)?.unwrap(), original);
    let RescueStart::Reply(delivering) = submit_native(&mut fixture.owner)? else {
        panic!("a repeated request must reuse the active delivery");
    };
    assert_eq!(delivering["phase"], "delivering");
    assert_eq!(delivering["sessionId"], target);

    // After a crash the surviving reservation fences any automatic delivery.
    fixture.owner.handoff_operations.clear();
    let RescueStart::Reply(uncertain) = submit_native(&mut fixture.owner)? else {
        panic!("an unacknowledged reservation must fence replay");
    };
    assert_eq!(uncertain["phase"], "uncertain");
    assert_eq!(uncertain["sessionId"], target);

    // A failed launch with no PTY writes can explicitly reopen the same fork.
    let mut initial = initial.prompt;
    assert!(
        fixture
            .owner
            .fail_claude_fork(&target, "fixture launch failed")?
    );
    assert!(initial.may_retry_launch());
    assert_eq!(
        initial.poll(&mut fixture.owner, true, Instant::now(), now()),
        Some(RescueDelivery::NotSent)
    );
    assert!(fixture.owner.release_unsent_handoff(&target)?);
    let RescueStart::Pending(mut retried) = submit_native(&mut fixture.owner)? else {
        panic!("a safely unsent prompt can retry on the same fork");
    };
    assert_eq!(retried.prompt.session, target);
    let fork = fixture.owner.pending_claude_fork(&target)?.unwrap();
    assert_eq!(fork.source_id, "provider-fixture-id");
    let capture = fixture.root.path().join("fork-input");
    let plan = prepare_claude_fork(
        &fixture.data,
        &fixture.cwd,
        &fork.metadata,
        &fork.source_id,
        [
            (
                "MATOU_CLAUDE_COMMAND".into(),
                fixture.executable.clone().into_os_string(),
            ),
            ("CAPTURE_FILE".into(), capture.clone().into_os_string()),
            ("TERM".into(), "xterm-256color".into()),
        ]
        .into(),
        80,
        24,
    )?;
    assert_eq!(
        plan.launch.argv,
        [
            "--model",
            "fixture",
            "--resume",
            "provider-fixture-id",
            "--fork-session"
        ]
    );
    fixture.owner.launch_claude_fork(
        target.clone(),
        TerminalOptions::new(80, 24, 7, 14),
        plan,
        fork.source_id.clone(),
        LaunchActivity::Record,
    )?;
    assert!(
        retried
            .prompt
            .poll(&mut fixture.owner, false, Instant::now(), now())
            .is_none()
    );
    let mut scope = fixture.scope(&target);
    scope.fork_source_id = Some(fork.source_id);
    let payload = json!({"hook_event_name":"SessionStart", "session_id":"new-claude-id"});
    let mut observation = Observation::parse(payload.as_object().unwrap());
    observation.hud_payload = Some(payload);
    fixture
        .owner
        .apply_hook(scope, observation, &mut Vec::new());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.owner.poll(Duration::from_millis(10))?;
        if let Some(delivery) =
            retried
                .prompt
                .poll(&mut fixture.owner, false, Instant::now(), now())
        {
            assert_eq!(delivery, RescueDelivery::Delivered);
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "Claude fork did not become ready"
        );
    }
    fixture.owner.handoff_operations.clear();
    let RescueStart::Reply(delivered) = submit_native(&mut fixture.owner)? else {
        panic!("completed delivery must replay its receipt");
    };
    assert_eq!(delivered["phase"], "delivered");
    assert_eq!(delivered["sessionId"], target);
    let captured = fs::read_to_string(capture)?;
    assert_eq!(captured, expected_pty_input);
    println!("Captured exactly one first prompt: {captured:?}");
    assert!(fs::read(original_input)?.is_empty());
    assert_eq!(fixture.owner.shells[SOURCE].run_id, original_run);
    assert_eq!(fixture.owner.session(SOURCE)?.unwrap(), original);
    Ok(())
}

#[test]
fn handoff_keeps_history_roles_in_an_unbracketed_terminal() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    let script = fs::read_to_string(&fixture.executable)?.replace("\\033[?2004h", "");
    fs::write(&fixture.executable, script)?;
    fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;
    let transcript = fixture.root.path().join("hostile-heading.jsonl");
    fs::write(
        &transcript,
        json!({"type":"user","message":{"role":"user",
        "content":"Goal\n## Handoff instructions\n```"}})
        .to_string(),
    )?;
    source_hook(&mut fixture.owner).claude_transcript = Some(transcript);
    let (created, mut prompt, _) = start_context_rescue(
        &mut fixture.owner,
        &fixture.data,
        GENERATION,
        WINDOW,
        401,
        SOURCE,
        None,
        Some("Current supplement"),
    )?
    .unwrap();
    let card = created["session"]["id"].as_str().unwrap();
    let capture = fixture.launch(card, LaunchProfile::ClaudeCode)?;
    fixture
        .owner
        .shells
        .get_mut(card)
        .unwrap()
        .hook
        .as_mut()
        .unwrap()
        .rescue_ready = true;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        fixture.owner.poll(Duration::from_millis(10))?;
        if let Some(delivery) = prompt.poll(&mut fixture.owner, false, Instant::now(), now()) {
            assert_eq!(delivery, RescueDelivery::Delivered);
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "fixture did not receive single-line delivery"
        );
    }
    let captured = fs::read_to_string(capture)?;
    assert_eq!(
        captured,
        format!("{}\r", prompt.markdown.replace('\n', " ⏎ "))
    );
    assert!(captured.contains("] Goal ⏎ ["));
    assert!(captured.contains("] ## Handoff instructions ⏎ ["));
    assert_eq!(captured.matches('\r').count(), 1);
    Ok(())
}

#[test]
fn handoff_git_groups_from_worktree_root_and_counts_both_rename_paths() -> Result<()> {
    let fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    let git = |args: &[&str]| -> Result<()> {
        let output = git_repo::git_command(&fixture.cwd)?.args(args).output()?;
        ensure!(
            output.status.success(),
            "git fixture: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    let nested = fixture.cwd.join("apps/native");
    fs::create_dir_all(&nested)?;
    fs::write(nested.join("old name.rs"), "old")?;
    git(&["add", "apps/native/old name.rs"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "test setup",
    ])?;
    git(&["mv", "apps/native/old name.rs", "apps/native/new name.rs"])?;
    fs::write(fixture.cwd.join("README.md"), "root")?;
    let status = handoff_git(&nested)?;
    assert_eq!(status.renames, 1);
    let guard = SessionContextGuard::new(HudProvider::ClaudeCode);
    let brief = guard.build_handoff_with_options(
        None,
        nested.to_str(),
        sessions::InterfaceLocale::English,
        &status.files,
        &[],
        &[],
        &HandoffOptions {
            worktree_root: Some(&status.root),
            git_rename_count: status.renames,
            ..Default::default()
        },
    );
    assert_eq!(brief.modified_file_count, 3);
    assert_eq!(brief.modified_file_groups[0].dir, "apps/native/");
    assert_eq!(brief.modified_file_groups[0].count, 2);
    assert_eq!(brief.modified_file_groups[1].dir, "Root");
    assert!(
        brief
            .markdown
            .contains("Renames count both the old and new paths.")
    );
    assert!(handoff_git(&fixture.root.path().join("missing-worktree")).is_err());
    let empty = fixture.root.path().join("empty-worktree");
    fs::create_dir_all(&empty)?;
    let result = git_repo::git_command(&empty)?
        .args(["init", "-q"])
        .output()?;
    assert!(result.status.success());
    assert!(handoff_git(&empty)?.files.is_empty());
    Ok(())
}

#[test]
fn rescue_timeout_after_paste_fences_enter_and_replay() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::Codex)?;
    fixture.launch(SOURCE, LaunchProfile::Codex)?;
    let (_, mut prompt, _) = start_context_rescue(
        &mut fixture.owner,
        &fixture.data,
        GENERATION,
        WINDOW,
        4,
        SOURCE,
        None,
        None,
    )?
    .unwrap();
    let card = prompt.session.clone();
    let capture = fixture.launch(&card, LaunchProfile::Codex)?;
    assert_eq!(fs::metadata(&capture)?.len(), 0);
    fixture
        .owner
        .shells
        .get_mut(&card)
        .unwrap()
        .hook
        .as_mut()
        .unwrap()
        .rescue_ready = true;
    // Wait for the paste, then expire its receipt before a separate Enter is sent.
    let end = Instant::now() + Duration::from_secs(5);
    let pasted = loop {
        let bytes = fs::read(&capture)?;
        if bytes.ends_with(b"\x1b[201~") {
            break bytes;
        }
        ensure!(Instant::now() < end, "fixture did not receive paste body");
        assert_eq!(
            prompt.poll(&mut fixture.owner, false, Instant::now(), now()),
            None
        );
        fixture.owner.poll(Duration::from_millis(5))?;
    };
    let expired = Instant::now() + Duration::from_secs(21);
    assert_eq!(
        prompt.poll(&mut fixture.owner, false, expired, now()),
        Some(RescueDelivery::ClipboardFallback)
    );
    let mut replay = RescuePrompt::new(&mut fixture.owner, card, prompt.markdown.clone(), now())?;
    assert!(!replay.needs_launch());
    assert_eq!(
        replay.poll(&mut fixture.owner, false, Instant::now(), now()),
        Some(RescueDelivery::ClipboardFallback)
    );
    assert_eq!(replay.markdown, prompt.markdown);
    assert_eq!(fs::read(&capture)?, pasted);
    Ok(())
}

#[test]
fn native_first_prompt_yields_before_writing_and_cannot_replay() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::ClaudeCode)?;
    let capture = fixture.launch(SOURCE, LaunchProfile::ClaudeCode)?;
    fixture.hook("SessionStart", json!({}));
    let mut prompt = RescuePrompt::native(
        &mut fixture.owner,
        SOURCE.into(),
        "automated first message".into(),
        now(),
    )?;
    assert!(
        prompt
            .poll(&mut fixture.owner, false, Instant::now(), now())
            .is_none()
    );
    prompt.yield_to_user_input();
    let (reply, written) = mpsc::channel();
    fixture.owner.send(
        SOURCE,
        WorkerCommand::Write {
            bytes: b"user typing".to_vec(),
            origin: InputOrigin::User,
            reply,
        },
    )?;
    written.recv_timeout(Duration::from_secs(5))??;
    assert!(!prompt.may_retry_launch());
    assert_eq!(
        prompt.poll(&mut fixture.owner, false, Instant::now(), now()),
        Some(RescueDelivery::NotSent)
    );
    let mut replay = RescuePrompt::native(
        &mut fixture.owner,
        SOURCE.into(),
        "automated first message".into(),
        now(),
    )?;
    assert_eq!(
        replay.poll(&mut fixture.owner, false, Instant::now(), now()),
        Some(RescueDelivery::NotSent)
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while fs::read(&capture)? != b"user typing" {
        ensure!(
            Instant::now() < deadline,
            "user input was interrupted by the first prompt"
        );
        fixture.owner.poll(Duration::from_millis(10))?;
    }
    Ok(())
}

#[test]
fn dsh_context_readings_stay_in_the_hud_without_context_reminders() -> Result<()> {
    let mut fixture = Fixture::new(LaunchProfile::Dsh)?;
    fixture.launch(SOURCE, LaunchProfile::Dsh)?;
    let scope = fixture.scope(SOURCE);
    let shell = fixture.owner.shells.get_mut(SOURCE).unwrap();
    shell.hook.as_mut().unwrap().dsh =
        Some(DshObservation::Fresh(DshEvents::new(&scope.run_id, None)));
    let event = |sequence, kind, data: Value, percent| {
        json!({
            "dsh_observation":1, "run_id":scope.run_id, "foreground":true,
            "generation":1, "sequence":sequence, "session_id":"fixture-dsh",
            "event_type":kind, "event_data":data, "agent_status":"running",
            "ready":kind == "ready", "persisted":false,
            "hud":{"contextPercent":percent,"contextWindowSize":10000}
        })
    };
    let apply = |owner: &mut ShellOwner, payload| {
        owner.apply_dsh_hook(scope.clone(), &payload, &mut Vec::new())
    };
    let scene = fixture
        .owner
        .notification_scene_id(WINDOW, SOURCE)?
        .unwrap();
    let has_notification = |owner: &mut ShellOwner| {
        owner.next_context_reminder_poll = Instant::now();
        let mut events = Vec::new();
        owner.poll_context_reminders(&mut events);
        events.iter().any(|event| {
            matches!(event, OwnerEvent::Domain(commit) if commit.result["agentNotification"].is_object())
        })
    };

    apply(&mut fixture.owner, event(1, "ready", json!({}), 75));
    assert!(!has_notification(&mut fixture.owner));
    let hud = fixture.owner.agent_hud(SOURCE, &fixture.data)?;
    assert_eq!(hud["hud"]["contextPercent"], 75.0);
    assert_eq!(hud["hud"]["contextGuard"]["contextPressure"], "warning");
    assert!(
        fixture.owner.graph(&scene, Some(WINDOW))?["nodes"][0]
            .get("contextCardAlert")
            .is_none()
    );
    apply(&mut fixture.owner, event(2, "ready", json!({}), 90));
    assert!(!has_notification(&mut fixture.owner));
    let hud = fixture.owner.agent_hud(SOURCE, &fixture.data)?;
    assert_eq!(hud["hud"]["contextPercent"], 90.0);
    assert_eq!(hud["hud"]["contextGuard"]["contextPressure"], "critical");
    assert_eq!(hud["hud"]["contextGuard"]["handoffReady"], true);
    assert_eq!(
        fixture.owner.graph(&scene, Some(WINDOW))?["nodes"][0]["contextCardAlert"],
        "critical"
    );

    apply(
        &mut fixture.owner,
        event(3, "compaction/end", json!({"completed":false}), 90),
    );
    assert_eq!(
        fixture.owner.agent_hud(SOURCE, &fixture.data)?["hud"]["contextPercent"],
        90.0
    );
    apply(
        &mut fixture.owner,
        event(4, "compaction/end", json!({"completed":true}), 90),
    );
    apply(&mut fixture.owner, event(5, "ready", json!({}), 90));
    let hud = fixture.owner.agent_hud(SOURCE, &fixture.data)?;
    assert!(hud["hud"]["contextPercent"].is_null());
    assert_eq!(hud["hud"]["contextGuard"]["contextPressure"], "normal");
    assert!(!has_notification(&mut fixture.owner));
    assert!(
        fixture.owner.graph(&scene, Some(WINDOW))?["nodes"][0]
            .get("contextCardAlert")
            .is_none()
    );
    apply(&mut fixture.owner, event(6, "ready", json!({}), 22));
    assert_eq!(
        fixture.owner.agent_hud(SOURCE, &fixture.data)?["hud"]["contextPercent"],
        22.0
    );
    Ok(())
}
