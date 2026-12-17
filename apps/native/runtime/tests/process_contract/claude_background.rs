use super::*;
use matou_native_core::sessions::claude_binding;
use rusqlite::params;
use serde_json::json;

const ORIGINAL: &str = "6154d895-cac0-4797-a0fe-1065ff60dcc0";
const TARGET: &str = "d1c239dc-8175-4279-b7e0-14788274ea62";
const PREFIX_JOB: &str = "d1c239dc";
const OTHER_JOB: &str = "babe0123";

fn stub(root: &Path) -> Result<PathBuf> {
    let path = root.join("claude-background-stub");
    fs::write(
        &path,
        r#"#!/bin/sh
set -eu
if [ "${1:-}" = stop ]; then
    [ "$#" -eq 2 ]
    [ -z "${CLAUDECODE:-}" ]
    [ "$CLAUDE_CONFIG_DIR" = "$HOME/claude" ]
    [ "$PWD" -ef "$HOME/../工作 区" ]
    printf 'stop %s\n' "$2" >> "$0.calls"
    if [ -f "$0.hang" ]; then
        printf '%s' "$$" > "$0.pid"
        exec /bin/sleep 60
    fi
    exit 0
fi
fork=''
while [ "$#" -gt 0 ]; do
    case "$1" in
        --settings) settings="$2"; shift ;;
        --resume) conversation="$2"; shift ;;
        --fork-session) fork='fork-' ;;
    esac
    shift
done
printf '%s\n' "${fork}resume $conversation" >> "$0.calls"
printf '%s' "$settings" > "$0.${fork}settings"
printf 'background-%sready: %s\n' "$fork" "$conversation"
exec /bin/sleep 60
"#,
    )?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
    Ok(path)
}

fn job(root: &Path, job_id: &str, state: &str, session: &str, resumed: &str) -> Result<()> {
    let dir = root.join("Shell 家目录/claude/jobs").join(job_id);
    fs::create_dir_all(&dir)?;
    fs::write(
        dir.join("state.json"),
        json!({"state":state, "sessionId":session, "resumeSessionId":resumed}).to_string(),
    )?;
    Ok(())
}

fn spawn(root: &Path, stub: &Path) -> Result<RuntimeChild> {
    RuntimeChild::spawn_configured_with(root, "", &root.join("no-shell"), Some(stub), |command| {
        command.env("CLAUDECODE", "outer-fixture");
    })
}

fn bind(db: &Connection, card: &str, provider_id: &str, failed: bool) -> Result<()> {
    let (resume, state, error) = if failed {
        (
            "failed",
            "failed",
            Some("provider session running in background"),
        )
    } else {
        ("available", "none", None)
    };
    db.execute(
        "UPDATE sessions SET kind = 'claude-code', work_status = 'starting' WHERE id = ?",
        [card],
    )?;
    db.execute(
        "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id, resume_state,
            restore_state, restore_error, metadata_json, validated_at, created_at, updated_at)
         VALUES (?, ?, 'claude-code', ?, ?, ?, ?, '{\"observedUserPrompt\":true}', 1, 1, 1)",
        params![format!("background-binding-{card}"), card, provider_id, resume, state, error],
    )?;
    Ok(())
}

fn confirm(child: &mut RuntimeChild, stub: &Path, target: &str) -> Result<String> {
    child.frame(|_, screen, _| screen_has_line(screen, &format!("background-ready: {target}")))?;
    let settings = fs::read_to_string(stub.with_extension("settings"))?;
    let url = claude_hook_url(Path::new(&settings))?;
    assert_eq!(
        post_claude_hook_url(
            &url,
            json!({"hook_event_name":"SessionStart", "session_id":target})
        )?,
        200
    );
    assert_eq!(
        wait_claude_restore_hook_result(child, "confirmed")?["providerSessionId"],
        target
    );
    Ok(url)
}

fn shutdown(mut child: RuntimeChild) -> Result<()> {
    child.send(Command::Shutdown)?;
    child.closed()?;
    let (status, stderr) = child.wait()?;
    ensure!(status.success(), "runtime shutdown: {stderr}");
    Ok(())
}

#[test]
fn claude_resumes_stop_the_matching_job_before_cold_retry_and_catalog_launches() -> Result<()> {
    for entry in ["cold", "retry", "catalog"] {
        for (state, job_id, job_session, resumed) in [
            ("done", PREFIX_JOB, TARGET, ""),
            ("blocked", OTHER_JOB, ORIGINAL, TARGET),
            ("stopped", PREFIX_JOB, TARGET, ""),
        ] {
            let root = tempfile::tempdir()?;
            let stub = stub(root.path())?;
            let mut child = spawn(root.path(), &stub)?;
            child.ready()?;
            seed_catalog(root.path(), &child.workspace, TARGET)?;
            let db = Connection::open(child.data.join("matou.sqlite"))?;
            let session = child.session.clone();
            shutdown(child)?;
            let binding = if entry == "catalog" { ORIGINAL } else { TARGET };
            bind(&db, &session, binding, entry != "cold")?;
            job(root.path(), job_id, state, job_session, resumed)?;

            let mut child = spawn(root.path(), &stub)?;
            child.connect()?;
            match entry {
                "retry" => child.send(Command::RetryProviderRestore {
                    session_id: session.clone(),
                })?,
                "catalog" => child.send(Command::LoadProviderSession {
                    session_id: session.clone(),
                    provider_session_id: TARGET.into(),
                    takeover_from: None,
                })?,
                _ => {}
            }
            confirm(&mut child, &stub, TARGET)
                .with_context(|| format!("{entry} restore with {state} background job {job_id}"))?;
            let mut expected = String::new();
            if state != "stopped" {
                expected.push_str(&format!("stop {job_id}\n"));
            }
            expected.push_str(&format!("resume {TARGET}\n"));
            assert_eq!(
                fs::read_to_string(stub.with_extension("calls"))?,
                expected,
                "{entry}, {state}"
            );
            let binding = claude_binding(&db, &session)?.context("confirmed binding")?;
            assert_eq!(binding.provider_session_id, TARGET);
            assert_eq!(binding.restore_state, "none");
            shutdown(child)?;
        }
    }
    Ok(())
}

#[test]
fn claude_continuation_does_not_stop_a_job_owned_by_another_card() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stub = stub(root.path())?;
    let mut seed = spawn(root.path(), &stub)?;
    seed.ready()?;
    let original = seed_catalog(root.path(), &seed.workspace, ORIGINAL)?;
    seed_catalog(root.path(), &seed.workspace, TARGET)?;
    writeln!(
        fs::OpenOptions::new().append(true).open(original)?,
        "\n{}",
        json!({"type":"continued-in", "sessionId":ORIGINAL, "continuedInSessionId":TARGET})
    )?;
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    let session = seed.session.clone();
    shutdown(seed)?;
    bind(&db, &session, ORIGINAL, false)?;
    db.execute(
        "INSERT INTO sessions (id, task_id, execution_context_id, kind, status, title, cwd,
             created_at, updated_at, last_activity_at)
         SELECT 'other-card', task_id, execution_context_id, kind, 'created', 'Other', cwd,
             created_at, updated_at, last_activity_at FROM sessions WHERE id = ?",
        [&session],
    )?;
    bind(&db, "other-card", TARGET, false)?;
    job(root.path(), PREFIX_JOB, "working", TARGET, "")?;

    let mut child = spawn(root.path(), &stub)?;
    child.connect()?;
    confirm(&mut child, &stub, ORIGINAL)?;
    assert_eq!(
        fs::read_to_string(stub.with_extension("calls"))?,
        format!("resume {ORIGINAL}\n")
    );
    assert_eq!(
        claude_binding(&db, "other-card")?
            .unwrap()
            .provider_session_id,
        TARGET
    );
    shutdown(child)
}

#[test]
fn claude_fork_leaves_its_source_background_job_alone() -> Result<()> {
    use matou_native_core::hierarchy::canvas::{ForkPlacement, ForkWorktreeMode};

    let root = tempfile::tempdir()?;
    let stub = stub(root.path())?;
    let mut seed = spawn(root.path(), &stub)?;
    seed.ready()?;
    seed_catalog(root.path(), &seed.workspace, TARGET)?;
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    let session = seed.session.clone();
    shutdown(seed)?;
    bind(&db, &session, TARGET, false)?;
    let mut child = spawn(root.path(), &stub)?;
    child.connect()?;
    let url = confirm(&mut child, &stub, TARGET)?;
    for hook in ["UserPromptSubmit", "Stop"] {
        assert_eq!(
            post_claude_hook_url(&url, json!({"hook_event_name":hook, "session_id":TARGET}))?,
            200
        );
    }
    let deadline = Instant::now() + TIMEOUT;
    while claude_binding(&db, &session)?.unwrap().metadata["canFork"] != true {
        ensure!(Instant::now() < deadline, "fork eligibility never arrived");
        thread::sleep(Duration::from_millis(15));
    }
    job(root.path(), PREFIX_JOB, "done", TARGET, "")?;
    child.send(Command::ForkSession {
        scene_id: child.scene.clone(),
        source_session_id: session.clone(),
        expected_binding_id: None,
        placement: ForkPlacement::Child,
        name: "Background source fork".into(),
        worktree_mode: ForkWorktreeMode::Current,
        submission_key: "background-source-fork".into(),
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.event(deadline, true)? {
            Event::Frame {
                session_id, screen, ..
            } if session_id != session
                && screen_has_line(&screen, &format!("background-fork-ready: {TARGET}")) =>
            {
                break;
            }
            Event::Graph(graph) if graph["forkSessionResult"].get("error").is_some() => {
                bail!("{}", graph["forkSessionResult"]);
            }
            _ => {}
        }
    }
    assert_eq!(
        fs::read_to_string(stub.with_extension("calls"))?,
        format!("resume {TARGET}\nfork-resume {TARGET}\n")
    );
    shutdown(child)
}

#[test]
fn claude_background_stop_timeout_reaps_the_child_and_resumes_without_blocking_the_host()
-> Result<()> {
    let root = tempfile::tempdir()?;
    let stub = stub(root.path())?;
    fs::write(stub.with_extension("hang"), "")?;
    let mut seed = spawn(root.path(), &stub)?;
    seed.ready()?;
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    let session = seed.session.clone();
    shutdown(seed)?;
    bind(&db, &session, TARGET, false)?;
    job(root.path(), PREFIX_JOB, "failed", TARGET, "")?;

    let start = Instant::now();
    let mut child = spawn(root.path(), &stub)?;
    child.connect()?;
    let pid_file = stub.with_extension("pid");
    while !pid_file.exists() {
        ensure!(start.elapsed() < TIMEOUT, "background stop never started");
        thread::sleep(Duration::from_millis(15));
    }
    child.send(Command::GetAgentHud {
        request_id: 314,
        session_id: session,
        foreground: false,
    })?;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Event::Graph(graph) = child.event(deadline, true)?
            && graph["type"] == "agentHudResult"
            && graph["requestId"] == 314
        {
            break;
        }
    }
    confirm(&mut child, &stub, TARGET)?;
    assert!(start.elapsed() >= Duration::from_secs(5));
    assert_eq!(
        fs::read_to_string(stub.with_extension("calls"))?,
        format!("stop {PREFIX_JOB}\nresume {TARGET}\n")
    );
    let pid = fs::read_to_string(&pid_file)?.parse::<i32>()?;
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    shutdown(child)
}
