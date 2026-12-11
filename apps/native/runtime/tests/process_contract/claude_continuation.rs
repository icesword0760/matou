use super::*;
use matou_native_core::{
    hierarchy::canvas::{ForkPlacement, ForkWorktreeMode},
    sessions::{claude_binding, get_session, list_runs},
};
use rusqlite::params;
use serde_json::{Value, json};

const OLD: &str = "restored-conversation";
const NEW: &str = "continued-conversation";

fn append(path: &Path, row: Value) -> Result<()> {
    writeln!(fs::OpenOptions::new().append(true).open(path)?, "\n{row}")?;
    Ok(())
}

fn link(path: &Path, from: &str, to: &str) -> Result<()> {
    append(
        path,
        json!({"type": "continued-in", "sessionId": from, "continuedInSessionId": to}),
    )
}

fn post(url: &str, event: &str, id: &str) -> Result<()> {
    assert_eq!(
        post_claude_hook_url(url, json!({"hook_event_name": event, "session_id": id}))?,
        200
    );
    Ok(())
}

fn wait_until(mut check: impl FnMut() -> Result<bool>) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    while !check()? {
        ensure!(
            Instant::now() < deadline,
            "Claude continuation condition did not arrive"
        );
        thread::sleep(Duration::from_millis(15));
    }
    Ok(())
}

fn work_status(db: &Connection, id: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT work_status FROM sessions WHERE id = ?",
        [id],
        |row| row.get(0),
    )?)
}

fn shutdown(mut child: RuntimeChild) -> Result<()> {
    child.send(Command::Shutdown)?;
    child.closed()?;
    let (status, stderr) = child.wait()?;
    ensure!(status.success(), "runtime shutdown: {stderr}");
    Ok(())
}

fn model_switch(url: &str, id: &str, path: &Path, model: &str) -> Result<()> {
    assert_eq!(
        post_claude_hook_url(
            url,
            json!({
                "hook_event_name": "PostModelSwitch", "session_id": id, "transcript_path": path,
                "source": "picker", "to_model": model,
            })
        )?,
        200
    );
    Ok(())
}

fn identity_for(child: &mut RuntimeChild, id: &str, result: &str) -> Result<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = child.event(deadline, true)?
            && let Some(row) = graph["providerIdentityEvents"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|row| {
                    row["sessionId"] == id
                        && (row["result"] == result
                            || row["result"] == "restore-failed"
                            || row["result"] == "fork-failed")
                })
        {
            assert_eq!(row["result"], result, "{row}");
            return Ok(row.clone());
        }
    }
}

#[test]
fn confirmed_claude_continuation_delivers_first_stop_and_permission_hooks() -> Result<()> {
    for (first_hook, expected, notice) in [
        ("Stop", "idle", "completed"),
        ("PermissionRequest", "needs-input", "permission"),
    ] {
        let root = tempfile::tempdir()?;
        let (mut child, url) = start_claude_restore_hook_fixture(root.path())?;
        let db = Connection::open(child.data.join("matou.sqlite"))?;
        let session = child.session.clone();
        let binding = || claude_binding(&db, &session)?.context("Claude continuation binding");
        let old = seed_catalog(root.path(), &child.workspace, OLD)?;
        let new = seed_catalog(root.path(), &child.workspace, NEW)?;
        append(
            &new,
            json!({"type": "custom-title", "customTitle": "Continued transcript title"}),
        )?;
        assert_eq!(
            post_claude_hook_url(
                &url,
                json!({
                    "hook_event_name": "SessionStart", "session_id": OLD, "transcript_path": old
                })
            )?,
            200
        );
        let confirmed = identity_for(&mut child, &session, "confirmed")?;
        let selected_model = "claude-sonnet-4-5";
        model_switch(&url, OLD, &old, selected_model)?;
        wait_until(|| Ok(binding()?.metadata["model"] == selected_model))?;
        assert_eq!(binding()?.metadata["modelSelection"], "exact");
        child.input("Prompt before handoff")?;
        child.frame(|_, screen, _| screen_has_line(screen, "received: Prompt before handoff"))?;
        post(&url, "UserPromptSubmit", OLD)?;
        wait_until(|| {
            Ok(work_status(&db, &session)? == "running"
                && binding()?.metadata["lastHookEvent"] == "UserPromptSubmit")
        })?;
        link(&old, OLD, NEW)?;
        let agent_file = old
            .parent()
            .unwrap()
            .join("old/subagents")
            .join(format!("{NEW}.jsonl"));
        fs::create_dir_all(agent_file.parent().unwrap())?;
        fs::write(&agent_file, "")?;
        assert_eq!(
            post_claude_hook_url(
                &url,
                json!({
                    "hook_event_name": first_hook, "session_id": NEW, "transcript_path": agent_file,
                })
            )?,
            200
        );
        assert_eq!(
            identity_for(&mut child, &session, "rejected")?["reason"],
            "unexpected-child-identity"
        );
        assert_eq!(binding()?.provider_session_id, OLD);
        let before_seq: i64 =
            db.query_row("SELECT MAX(seq) FROM domain_events", [], |row| row.get(0))?;
        // Claude need not include a transcript_path in the handoff callback.
        assert_eq!(
            post_claude_hook_url(
                &url,
                json!({
                    "hook_event_name": first_hook, "session_id": NEW, "model": "stale-startup-model",
                })
            )?,
            200
        );
        wait_until(|| {
            Ok(binding()?.provider_session_id == NEW && work_status(&db, &session)? == expected)
        })?;
        let current = binding()?;
        assert_eq!(current.metadata["model"], selected_model);
        assert_eq!(current.metadata["lastHookEvent"], first_hook);
        if first_hook == "Stop" {
            assert_eq!(current.metadata["canFork"], true);
        }
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Graph(graph) = child.event(deadline, true)? {
                assert!(
                    graph["providerIdentityEvents"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .all(|row| row["sessionId"] != session || row["result"] != "confirmed"),
                    "{graph}"
                );
                if graph["agentNotifications"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|row| row["sessionId"] == session && row["eventType"] == notice)
                {
                    break;
                }
            }
        }
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM domain_events WHERE seq > ? AND session_id = ?
                 AND event_type = 'session.restore-state-changed'",
                params![before_seq, session],
                |row| row.get::<_, i64>(0),
            )?,
            0
        );
        wait_until(|| {
            Ok(get_session(&db, &session)?
                .unwrap()
                .provider_title
                .as_deref()
                == Some("Continued transcript title"))
        })?;

        post(&url, "SessionEnd", OLD)?;
        post(&url, "Stop", OLD)?;
        assert_eq!(
            identity_for(&mut child, &session, "rejected")?["reason"],
            "unexpected-child-identity"
        );
        assert_eq!(work_status(&db, &session)?, expected);
        let next_model = "claude-opus-4-5";
        model_switch(&url, NEW, &new, next_model)?;
        wait_until(|| Ok(binding()?.metadata["model"] == next_model))?;
        assert_eq!(
            post_claude_hook_url(
                &format!("{url}?kind=statusline"),
                json!({
                    "session_id": NEW, "model": {"display_name": "Continued HUD model"}, "transcript_path": new,
                })
            )?,
            200
        );
        assert_eq!(
            post_claude_hook_url(
                &format!("{url}?kind=statusline"),
                json!({
                    "session_id": OLD, "model": {"display_name": "Late old HUD model"}
                })
            )?,
            200
        );
        if first_hook == "Stop" {
            child.input("Prompt after handoff")?;
            child
                .frame(|_, screen, _| screen_has_line(screen, "received: Prompt after handoff"))?;
        }
        post(&url, "UserPromptSubmit", NEW)?;
        wait_until(|| {
            Ok(binding()?.metadata["lastHookEvent"] == "UserPromptSubmit"
                && work_status(&db, &session)? == "running")
        })?;
        child.send(Command::GetAgentHud {
            request_id: 17,
            session_id: session.clone(),
            foreground: false,
        })?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Graph(graph) = child.event(deadline, true)?
                && graph["type"] == "agentHudResult"
                && graph["requestId"] == 17
            {
                assert_eq!(graph["result"]["hud"]["model"], "Continued HUD model");
                break;
            }
        }
        assert_eq!(binding()?.provider_session_id, NEW);
        assert_eq!(
            db.query_row(
                "SELECT COUNT(*) FROM domain_events WHERE seq > ? AND session_id = ?
                 AND event_type = 'agent.notification'",
                params![before_seq, session],
                |row| row.get::<_, i64>(0),
            )?,
            1
        );
        assert_eq!(
            list_runs(&db, &session)?.last().unwrap().id,
            confirmed["runId"]
        );
        shutdown(child)?;
    }
    Ok(())
}

#[test]
fn claude_continuation_cannot_confirm_an_unconfirmed_restore() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut child, url) = start_claude_restore_hook_fixture(root.path())?;
    let old = seed_catalog(root.path(), &child.workspace, OLD)?;
    seed_catalog(root.path(), &child.workspace, NEW)?;
    link(&old, OLD, NEW)?;
    post(&url, "SessionStart", NEW)?;
    let failure = wait_claude_restore_hook_result(&mut child, "restore-failed")?;
    assert!(
        failure["restoreError"]
            .as_str()
            .unwrap()
            .contains("does not match the session being restored")
    );
    let db = Connection::open(child.data.join("matou.sqlite"))?;
    let binding = claude_binding(&db, &child.session)?.unwrap();
    assert_eq!(binding.provider_session_id, OLD);
    assert_eq!(binding.restore_state, "failed");
    post(&url, "SessionStart", OLD)?;
    assert_eq!(
        wait_claude_restore_hook_result(&mut child, "rejected")?["reason"],
        "retired-run"
    );
    shutdown(child)
}

fn launch_stub(root: &Path) -> Result<PathBuf> {
    let stub = root.join("claude-continuation-stub");
    fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
fork=''
while [ "$#" -gt 0 ]; do
  case "$1" in
    --settings) settings="$2"; shift ;;
    --resume) conversation="$2"; shift ;;
    --fork-session) fork='fork-' ;;
  esac
  shift
done
printf '%s' "$settings" > "$0.${fork}settings"
printf '%s\n' "$conversation" >> "$0.${fork}resumes"
printf 'CLAUDE-%sready: %s\n' "$fork" "$conversation"
exec /bin/sleep 60
"#,
    )?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
    Ok(stub)
}

fn load_old(child: &mut RuntimeChild, stub: &Path) -> Result<String> {
    child.send(Command::LoadProviderSession {
        session_id: child.session.clone(),
        provider_session_id: OLD.into(),
        takeover_from: None,
    })?;
    child.frame(|_, screen, _| screen_has_line(screen, &format!("CLAUDE-ready: {OLD}")))?;
    let settings = fs::read_to_string(stub.with_extension("settings"))?;
    let url = claude_hook_url(Path::new(&settings))?;
    post(&url, "SessionStart", OLD)?;
    assert_eq!(
        wait_claude_restore_hook_result(child, "confirmed")?["providerSessionId"],
        OLD
    );
    Ok(url)
}

#[test]
fn confirmed_claude_fork_follows_continuation_but_refuses_the_source_and_foreign_hooks()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let stub = launch_stub(root.path())?;
    let mut child = RuntimeChild::spawn_configured(
        root.path(),
        &format!("PROMPT='{PROMPT} '\n"),
        Path::new("/bin/zsh"),
        Some(&stub),
    )?;
    child.hello()?;
    seed_catalog(root.path(), &child.workspace, OLD)?;
    let source_url = load_old(&mut child, &stub)?;
    post(&source_url, "UserPromptSubmit", OLD)?;
    post(&source_url, "Stop", OLD)?;
    let db = Connection::open(child.data.join("matou.sqlite"))?;
    wait_until(|| Ok(claude_binding(&db, &child.session)?.unwrap().metadata["canFork"] == true))?;
    child.send(Command::ForkSession {
        scene_id: child.scene.clone(),
        source_session_id: child.session.clone(),
        expected_binding_id: None,
        placement: ForkPlacement::Child,
        name: "Continued fork".into(),
        worktree_mode: ForkWorktreeMode::Current,
        submission_key: "continued-fork".into(),
    })?;
    let deadline = Instant::now() + TIMEOUT;
    let fork = loop {
        match child.event(deadline, true)? {
            Event::Frame {
                session_id, screen, ..
            } if screen_has_line(&screen, &format!("CLAUDE-fork-ready: {OLD}")) => {
                break session_id;
            }
            Event::Graph(graph) if graph["forkSessionResult"].get("error").is_some() => {
                bail!("{}", graph["forkSessionResult"])
            }
            _ => {}
        }
    };
    let settings = fs::read_to_string(stub.with_extension("fork-settings"))?;
    let url = claude_hook_url(Path::new(&settings))?;
    let fork_transcript = seed_catalog(root.path(), &child.workspace, "fork-child")?;
    let continued = seed_catalog(root.path(), &child.workspace, NEW)?;
    post(&url, "SessionStart", "fork-child")?;
    assert_eq!(
        identity_for(&mut child, &fork, "confirmed")?["providerSessionId"],
        "fork-child"
    );
    link(&fork_transcript, "fork-child", NEW)?;
    post(&url, "Stop", NEW)?;
    wait_until(|| Ok(claude_binding(&db, &fork)?.unwrap().provider_session_id == NEW))?;
    // There is even a marker pointing at the source. A fork can never claim it.
    link(&continued, NEW, OLD)?;
    for foreign in [OLD, "unrelated-conversation"] {
        post(&url, "UserPromptSubmit", foreign)?;
        assert_eq!(
            identity_for(&mut child, &fork, "rejected")?["reason"],
            "fork-identity-changed"
        );
    }
    assert_eq!(
        claude_binding(&db, &fork)?.unwrap().provider_session_id,
        NEW
    );
    assert_eq!(
        claude_binding(&db, &child.session)?
            .unwrap()
            .provider_session_id,
        OLD
    );
    shutdown(child)
}

#[test]
fn cold_claude_restore_advances_or_safely_discards_the_prepared_continuation() -> Result<()> {
    for case in ["advance", "occupied", "empty fork"] {
        let root = tempfile::tempdir()?;
        let stub = launch_stub(root.path())?;
        let shell = root.path().join("no-shell");
        let spawn = || RuntimeChild::spawn_configured(root.path(), "", &shell, Some(&stub));
        let mut seed = spawn()?;
        seed.ready()?;
        let old = seed_catalog(root.path(), &seed.workspace, OLD)?;
        let middle = seed_catalog(root.path(), &seed.workspace, "intermediate-conversation")?;
        let latest = seed_catalog(root.path(), &seed.workspace, NEW)?;
        append(
            &latest,
            json!({"type": "custom-title", "customTitle": "Latest history"}),
        )?;
        link(&old, OLD, "intermediate-conversation")?;
        link(&middle, "intermediate-conversation", NEW)?;
        let db = Connection::open(seed.data.join("matou.sqlite"))?;
        let session = seed.session.clone();
        shutdown(seed)?;
        db.execute(
            "UPDATE sessions SET kind = 'claude-code' WHERE id = ?",
            [&session],
        )?;
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                 resume_state, metadata_json, validated_at, created_at, updated_at)
             VALUES ('old-binding', ?, 'claude-code', ?, 'available', ?, 1, 1, 1)",
            params![
                session,
                OLD,
                json!({"observedUserPrompt": case != "empty fork"}).to_string()
            ],
        )?;
        if case != "advance" {
            db.execute(
                "INSERT INTO sessions (id, task_id, execution_context_id, kind, status, title, cwd,
                     created_at, updated_at, last_activity_at)
                 SELECT 'other-card', task_id, execution_context_id, kind, 'created', 'Other', cwd,
                     created_at, updated_at, last_activity_at FROM sessions WHERE id = ?",
                [&session],
            )?;
            if case == "occupied" {
                db.execute(
                    "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                         resume_state, validated_at, created_at, updated_at)
                     VALUES ('occupied-target', 'other-card', 'claude-code', ?, 'available', 1, 1, 1)",
                    [NEW],
                )?;
            } else {
                db.execute(
                    "INSERT INTO session_fork_intents (session_id, source_session_id, source_provider,
                         source_provider_session_id, state, stage, created_at)
                     VALUES (?, 'other-card', 'claude-code', 'parent-conversation', 'succeeded', 'succeeded', 1)",
                    [&session],
                )?;
            }
        }
        let expected = if case == "advance" { NEW } else { OLD };
        let mut child = spawn()?;
        child.connect()?;
        assert_eq!(child.session, session);
        child
            .frame(|_, screen, _| screen_has_line(screen, &format!("CLAUDE-ready: {expected}")))
            .with_context(|| format!("cold restore case: {case}"))?;
        assert_eq!(
            fs::read_to_string(stub.with_extension("resumes"))?
                .lines()
                .collect::<Vec<_>>(),
            [expected]
        );
        assert!(!stub.with_extension("fork-resumes").exists());
        let current = claude_binding(&db, &session)?.unwrap();
        assert_eq!(current.provider_session_id, expected);
        assert_eq!(current.id == "old-binding", case != "advance");
        let old_states: (String, Option<i64>) = db.query_row(
            "SELECT resume_state, invalidated_at FROM provider_bindings WHERE id = 'old-binding'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(
            old_states.0,
            if case == "advance" {
                "expired"
            } else {
                "available"
            }
        );
        assert_eq!(old_states.1.is_some(), case == "advance");
        if case == "occupied" {
            assert_eq!(
                claude_binding(&db, "other-card")?.unwrap().id,
                "occupied-target"
            );
        }
        let settings = fs::read_to_string(stub.with_extension("settings"))?;
        post(
            &claude_hook_url(Path::new(&settings))?,
            "SessionStart",
            expected,
        )?;
        let confirmed = wait_claude_restore_hook_result(&mut child, "confirmed")?;
        assert_eq!(confirmed["providerSessionId"], expected);
        assert_eq!(confirmed["bindingId"], current.id);
        if case == "advance" {
            wait_until(|| {
                Ok(get_session(&db, &session)?
                    .unwrap()
                    .provider_title
                    .as_deref()
                    == Some("Latest history"))
            })?;
        }
        assert_eq!(list_runs(&db, &session)?.last().unwrap().status, "running");
        shutdown(child)?;
    }
    Ok(())
}

#[test]
fn explicit_claude_catalog_load_stays_on_the_selected_historical_id() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stub = launch_stub(root.path())?;
    let mut child = RuntimeChild::spawn_configured(
        root.path(),
        &format!("PROMPT='{PROMPT} '\n"),
        Path::new("/bin/zsh"),
        Some(&stub),
    )?;
    child.hello()?;
    let old = seed_catalog(root.path(), &child.workspace, OLD)?;
    seed_catalog(root.path(), &child.workspace, NEW)?;
    link(&old, OLD, NEW)?;
    load_old(&mut child, &stub)?;
    assert_eq!(
        fs::read_to_string(stub.with_extension("resumes"))?
            .lines()
            .collect::<Vec<_>>(),
        [OLD]
    );
    let db = Connection::open(child.data.join("matou.sqlite"))?;
    assert_eq!(
        claude_binding(&db, &child.session)?
            .unwrap()
            .provider_session_id,
        OLD
    );
    shutdown(child)
}
