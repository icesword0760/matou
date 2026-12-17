use super::*;
use matou_native_core::sessions::{get_session, list_runs};
use matou_native_runtime::{handoff::HandoffContentMode, host::RecoveryState};
use serde_json::{Value, json};

fn handoff_reply(child: &mut RuntimeChild, request_id: u64, kind: &str) -> Result<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child
            .event(deadline, true)
            .with_context(|| format!("waiting for {kind} on handoff request {request_id}"))?
        {
            Event::Graph(reply) if reply["requestId"] == request_id => {
                ensure!(
                    reply["type"] == kind && reply["error"].is_null(),
                    "expected {kind}, got {} (phase: {}, reason: {}, error: {})",
                    reply["type"],
                    reply["result"]["phase"],
                    reply["result"]["reason"],
                    reply["error"],
                );
                return Ok(reply["result"].clone());
            }
            Event::Closed => bail!("runtime exited while waiting for {kind}"),
            _ => {}
        }
    }
}

#[test]
fn claude_native_handoff_main_loop_starts_the_fork_and_delivers_the_default_once() -> Result<()> {
    const SOURCE_PROVIDER_ID: &str = "handoff-source-provider-id";
    const TARGET_PROVIDER_ID: &str = "handoff-target-provider-id";
    const OPERATION_ID: &str = "native-handoff-process-contract";
    const EXPECTED_INPUT: &str =
        "\x1b[200~接着上一段继续；先说你停在哪，有活就干，完成就说完成并等我指令。\x1b[201~\r";

    let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .canonicalize()?;
    let root = tempfile::tempdir_in(workspace_root)?;
    let stub = root.path().join("claude-handoff-stub");
    fs::write(
        &stub,
        r#"#!/bin/sh
set -e
case " $* " in
  *' --fork-session '*)
    kind=fork
    printf '%s\n' "$@" > "$0.argv"
    ;;
  *) kind=source ;;
esac
printf '%s' "$2" > "$0.$kind-settings"
/bin/stty raw -echo
: > "$0.$kind-input"
printf '\033[?2004h%s awaits identity\r\n' "$kind"
exec /bin/cat >> "$0.$kind-input"
"#,
    )?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
    let mut child = spawn_fresh_permission_card(root.path(), &stub, None, None)?;
    child.frame(|_, screen, _| screen_has_line(screen, "source awaits identity"))?;
    let source_settings = stub.with_extension("source-settings");
    let source_settings = PathBuf::from(fs::read_to_string(source_settings)?);
    post_permission_identity(&source_settings, SOURCE_PROVIDER_ID, "default")?;
    wait_permission_identity(&mut child)?;
    for event in [
        json!({
            "hook_event_name": "UserPromptSubmit", "session_id": SOURCE_PROVIDER_ID,
            "prompt": "fixture turn",
        }),
        json!({
            "hook_event_name": "Stop", "session_id": SOURCE_PROVIDER_ID,
            "last_assistant_message": "fixture turn finished",
        }),
    ] {
        assert_eq!(post_claude_hook(&source_settings, event)?, 200);
    }
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = child
            .event(deadline, true)
            .context("waiting for the source turn to become forkable and idle")?
            && let Some(node) = codex_events::node(&graph, &child.session)
            && node["workStatus"] == "idle"
            && node["canFork"] == true
        {
            break;
        }
    }
    child.send(Command::GetHandoffCapabilities {
        request_id: 1,
        session_id: child.session.clone(),
    })?;
    let capabilities = handoff_reply(&mut child, 1, "handoffCapabilitiesResult")?;
    assert_eq!(capabilities["nativeResume"], true, "{capabilities}");

    let db = Connection::open_with_flags(
        child.data.join("matou.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let source = get_session(&db, &child.session)?.context("source session")?;
    let source_runs = list_runs(&db, &child.session)?;
    assert_eq!(source_runs.len(), 1);
    assert_eq!(source_runs[0].status, "running");

    let source_id = child.session.clone();
    let scene = child.scene.clone();
    let submit = |request_id| Command::SubmitHandoffPreview {
        target_workspace: None,
        request_id,
        session_id: source_id.clone(),
        target_kind: Some("claude-code".into()),
        supplement: None,
        content_mode: HandoffContentMode::Brief,
        brief_id: None,
        operation_id: Some(OPERATION_ID.into()),
        origin_canvas_id: Some(scene.clone()),
        resume_native: true,
    };
    child.send(submit(2))?;
    let created = handoff_reply(&mut child, 2, "rescueSessionCreated")?;
    assert_eq!(created["nativeResume"], true);
    assert_eq!(created["phase"], "cardCreated");
    assert_eq!(created["operationId"], OPERATION_ID);
    let target_id = created["sessionId"].as_str().context("native fork card")?;
    assert_ne!(target_id, source_id);

    // The runtime child must start the fork without a Focus, RetryFork or launch command.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child
            .event(deadline, true)
            .context("waiting for automatic fork launch")?
        {
            Event::Frame {
                session_id, screen, ..
            } if session_id == target_id && screen_has_line(&screen, "fork awaits identity") => {
                break;
            }
            Event::Recovery {
                session_id,
                state: RecoveryState::Failed(reason) | RecoveryState::StartFailed(reason),
                ..
            } if session_id == target_id => {
                bail!("automatic fork launch failed: {reason}");
            }
            Event::Closed => bail!("runtime closed before the fork launched"),
            _ => {}
        }
    }
    let argv = fs::read_to_string(stub.with_extension("argv"))?;
    assert!(argv.lines().collect::<Vec<_>>().ends_with(&[
        "--resume",
        SOURCE_PROVIDER_ID,
        "--fork-session",
    ]));
    let fork_input = stub.with_extension("fork-input");
    assert!(fs::read(&fork_input)?.is_empty());
    let target_settings = PathBuf::from(fs::read_to_string(stub.with_extension("fork-settings"))?);
    post_permission_identity(&target_settings, TARGET_PROVIDER_ID, "default")?;

    let delivered = handoff_reply(&mut child, 2, "rescueSessionWithHandoffResult")?;
    assert_eq!(delivered["sessionId"], target_id);
    assert_eq!(delivered["phase"], "delivered", "{delivered}");
    let deadline = Instant::now() + TIMEOUT;
    while fs::metadata(&fork_input)?.len() < EXPECTED_INPUT.len() as u64 {
        ensure!(
            Instant::now() < deadline,
            "fork PTY did not record its first prompt"
        );
        thread::sleep(Duration::from_millis(10));
    }
    child.send(submit(3))?;
    let replay = handoff_reply(&mut child, 3, "rescueSessionWithHandoffResult")?;
    assert_eq!(replay["phase"], "delivered", "{replay}");
    assert_eq!(replay["sessionId"], target_id);

    let fork: (String, String, String) = db.query_row(
        "SELECT source_session_id, source_provider_session_id, state
         FROM session_fork_intents WHERE session_id = ?",
        [target_id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(
        fork,
        (source_id, SOURCE_PROVIDER_ID.into(), "succeeded".into())
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM session_fork_intents", [], |row| row
            .get::<_, i64>(
            0
        ))?,
        1
    );
    assert_eq!(list_runs(&db, target_id)?.len(), 1);
    assert_eq!(
        get_session(&db, target_id)?.context("target session")?.cwd,
        source.cwd
    );
    assert_eq!(get_session(&db, &child.session)?, Some(source));
    assert_eq!(list_runs(&db, &child.session)?, source_runs);

    child.send(Command::Shutdown)?;
    child.closed()?;
    let (status, stderr) = child.wait()?;
    ensure!(status.success(), "runtime shutdown: {stderr}");
    let captured = fs::read_to_string(&fork_input)?;
    assert_eq!(captured, EXPECTED_INPUT);
    assert!(fs::read(stub.with_extension("source-input"))?.is_empty());
    println!("Automatic fork argv: --resume {SOURCE_PROVIDER_ID} --fork-session");
    println!("Exactly one default prompt captured by the fork PTY: {captured:?}");
    Ok(())
}
