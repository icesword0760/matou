use super::*;
use matou_native_core::sessions::{ClaudeBinding, claude_binding, list_runs};
use matou_native_runtime::host::{ForkPlacement, ForkWorktreeMode, RecoveryState};
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
};

const PARENT_ID: &str = "gateway-parent-conversation";
const CHILD_ID: &str = "gateway-fork-conversation";
const RESTORED_MODEL: &str = "literal-restored-model";

struct Launch {
    settings: PathBuf,
    address: SocketAddr,
    url: String,
}

fn started(
    runtime: &mut RuntimeChild,
    stub: &Path,
    phase: &str,
    argv: &[&str],
) -> Result<(String, Launch)> {
    let marker = format!("gateway {phase} ready");
    let deadline = Instant::now() + TIMEOUT;
    let session = loop {
        match runtime
            .event(deadline, true)
            .with_context(|| format!("wait for the {phase} CLI"))?
        {
            Event::Frame {
                session_id, screen, ..
            } if screen_has_line(&screen, &marker) => {
                break session_id;
            }
            Event::Recovery {
                state: RecoveryState::Failed(error) | RecoveryState::StartFailed(error),
                ..
            }
            | Event::NavigationFailed { message: error, .. }
            | Event::Diagnostic(error) => bail!("{phase} startup: {error}"),
            Event::Graph(graph) if graph["forkSessionResult"].get("error").is_some() => {
                bail!("fork launch: {}", graph["forkSessionResult"]["error"]);
            }
            _ => {}
        }
    };
    let recorded = fs::read_to_string(stub.with_extension(phase))?;
    let lines: Vec<_> = recorded.lines().collect();
    let [url, "--settings", settings_path, args @ ..] = lines.as_slice() else {
        bail!("substitute CLI did not receive private settings");
    };
    assert_eq!(args, argv);
    let settings = PathBuf::from(settings_path);
    let payload: Value = serde_json::from_slice(&fs::read(&settings)?)?;
    let env = &payload["env"];
    assert_eq!(env["ANTHROPIC_BASE_URL"], *url);
    assert_eq!(env["ANTHROPIC_API_KEY"], "matou-local-role-gateway");
    assert_eq!(env["ANTHROPIC_DEFAULT_OPUS_MODEL"], "matou-role/opus");
    assert_eq!(env["ANTHROPIC_DEFAULT_SONNET_MODEL"], "matou-role/sonnet");
    assert_eq!(env["ANTHROPIC_DEFAULT_HAIKU_MODEL"], "matou-role/haiku");
    assert_eq!(env["ANTHROPIC_DEFAULT_FABLE_MODEL"], "matou-role/fable");
    assert_eq!(env["CLAUDE_CODE_GATEWAY_HINT_HEADERS"], "1");
    assert_eq!(env["NO_PROXY"], "fixture.invalid,127.0.0.1,localhost");
    assert_eq!(env["no_proxy"], env["NO_PROXY"]);
    assert_eq!(
        payload["modelPicker"]["options"].as_array().unwrap().len(),
        4
    );
    assert_eq!(
        payload["modelOverrides"]["claude-fable-5"],
        "matou-role/fable"
    );
    let parsed = url::Url::parse(url)?;
    assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    assert_eq!(parsed.path().len(), 65);
    let port = parsed.port().context("per-run gateway port")?;
    Ok((
        session,
        Launch {
            settings,
            address: (Ipv4Addr::LOCALHOST, port).into(),
            url: (*url).to_owned(),
        },
    ))
}

fn upstream_request(upstream: &TcpListener, provider: &str, expected: Value) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    let stream = loop {
        match upstream.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                ensure!(
                    Instant::now() < deadline,
                    "substitute CLI did not contact the upstream"
                );
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error.into()),
        }
    };
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line)?;
    assert_eq!(
        line.trim(),
        format!("POST /{provider}/v1/messages HTTP/1.1")
    );
    let mut content_length = None;
    let mut api_key = None;
    loop {
        line.clear();
        ensure!(stream.read_line(&mut line)? > 0, "unexpected upstream EOF");
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim().split_once(':').context("upstream header")?;
        match name.to_ascii_lowercase().as_str() {
            "content-length" => content_length = Some(value.trim().parse()?),
            "x-api-key" => api_key = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    assert_eq!(
        api_key.as_deref(),
        Some(format!("synthetic-restart-{provider}").as_str())
    );
    let mut body = vec![0; content_length.context("upstream body length")?];
    stream.read_exact(&mut body)?;
    assert_eq!(serde_json::from_slice::<Value>(&body)?, expected);
    stream
        .get_mut()
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")?;
    Ok(())
}

fn independent_request(
    upstream: &TcpListener,
    launch: &Launch,
    provider: &str,
    model: &str,
    marker: &str,
) -> Result<()> {
    let body = json!({
        "model": "matou-role/haiku",
        "tools": [{"type": "web_search_20250305", "name": "web_search"}],
        "messages": [{"role": "user", "content": "snapshot sentinel"}]
    });
    let mut client = TcpStream::connect_timeout(&launch.address, TIMEOUT)?;
    client.set_read_timeout(Some(TIMEOUT))?;
    let url = url::Url::parse(&launch.url)?;
    let bytes = body.to_string();
    write!(
        client,
        "POST {}/v1/messages HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n{marker}\r\n{bytes}",
        url.path(),
        bytes.len()
    )?;
    let mut expected = body;
    expected["model"] = json!(model);
    upstream_request(upstream, provider, expected)?;
    let mut status = String::new();
    BufReader::new(client).read_line(&mut status)?;
    assert!(status.starts_with("HTTP/1.1 200 "), "{status}");
    Ok(())
}

fn confirm(
    runtime: &mut RuntimeChild,
    db: &Connection,
    session: &str,
    launch: &Launch,
    identity: &str,
    mode: &str,
) -> Result<ClaudeBinding> {
    post_claude_identity(&launch.settings, identity, mode, RESTORED_MODEL)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = runtime
            .event(deadline, true)
            .context("wait for CLI identity confirmation")?
            && graph["providerIdentityEvents"]
                .as_array()
                .is_some_and(|events| {
                    events.iter().any(|event| {
                        event["result"] == "confirmed" && event["sessionId"] == session
                    })
                })
        {
            let binding = claude_binding(db, session)?.context("confirmed binding")?;
            assert_eq!(binding.provider_session_id, identity);
            assert_eq!(binding.metadata["model"], RESTORED_MODEL);
            assert_eq!(binding.metadata["permissionMode"], mode);
            return Ok(binding);
        }
    }
}

fn save_sonnet(
    runtime: &mut RuntimeChild,
    request_id: u64,
    provider: &str,
    model: &str,
    search: Option<(&str, &str)>,
    compaction: Option<(&str, &str)>,
) -> Result<()> {
    let assignments = json!({"sonnet": {"providerId": provider, "model": model}});
    let web_search =
        search.map(|(provider, model)| json!({"providerId": provider, "model": model}));
    let command = if let Some((provider, model)) = compaction {
        Command::SetClaudeModelPreferences {
            request_id,
            assignments,
            web_search,
            compaction: Some(json!({
                "mode": "custom", "providerId": provider, "model": model, "effort": "follow"
            })),
        }
    } else {
        Command::SetClaudeRoleAssignments {
            request_id,
            assignments,
            web_search,
        }
    };
    runtime.send(command)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = runtime.event(deadline, true)?
            && let Some(result) = graph.get("claudeRoleAssignmentsResult")
        {
            let reply: ClaudeRoleAssignmentsReply = serde_json::from_value(result.clone())?;
            assert_eq!(reply.request_id, request_id);
            assert!(reply.error.is_none(), "{:?}", reply.error);
            if let Some((provider, model)) = search {
                assert_eq!(
                    result["webSearch"],
                    json!({"providerId": provider, "model": model})
                );
            }
            if let Some((provider, model)) = compaction {
                assert_eq!(
                    result["compaction"],
                    json!({"mode": "custom", "providerId": provider, "model": model, "effort": "follow"})
                );
            }
            return Ok(());
        }
    }
}

fn refused(launch: &Launch) {
    let outcome = TcpStream::connect_timeout(&launch.address, Duration::from_secs(1));
    assert!(
        matches!(&outcome, Err(error) if error.kind() == io::ErrorKind::ConnectionRefused),
        "retired gateway did not refuse connections: {outcome:?}"
    );
}

#[test]
fn claude_gateway_rebuilds_on_cold_resume_fork_and_permission_restart() -> Result<()> {
    assert_gateway_restarts(None)
}

#[test]
fn claude_direct_resume_translates_legacy_selectors_and_uses_the_chosen_fallback() -> Result<()> {
    for (binding, expected) in [
        (
            json!({"providerConfigId":"a", "model":"matou-role/haiku"}),
            "direct-haiku",
        ),
        (
            json!({"providerConfigId":"a", "model":"matou-api/unknown"}),
            "direct-default",
        ),
        (
            json!({"providerConfigId":"b", "model":"selected-fable", "assignedRole":"fable",
                "effort":"high", "modelSelection":"exact"}),
            "direct-default",
        ),
    ] {
        let root = tempfile::tempdir()?;
        let no_shell = root.path().join("missing-shell");
        let mut seed = RuntimeChild::spawn_configured(root.path(), "", &no_shell, None)?;
        seed.ready()?;
        seed.send(Command::Shutdown)?;
        seed.closed()?;
        assert!(seed.wait()?.0.success());
        let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        upstream.set_nonblocking(true)?;
        fs::write(
            seed.data.join("provider-config.json"),
            json!({
                "version": 1, "activeProviderIds": {"claude-code": "a"},
                "claudeAllocationFallback": "a",
                "providers": {"claude-code": [
                    {"id":"a", "endpoint":format!("http://{}/a", upstream.local_addr()?),
                     "apiKey":"synthetic-restart-a", "model":"direct-default",
                     "modelMapping":{"haiku":"direct-haiku"}},
                    {"id":"b", "endpoint":format!("http://{}/b", upstream.local_addr()?),
                     "apiKey":"synthetic-restart-b", "model":"other-default"}
                ]}
            })
            .to_string(),
        )?;
        let db = Connection::open(seed.data.join("matou.sqlite"))?;
        db.execute(
            "UPDATE sessions SET kind='claude-code' WHERE id=?",
            [&seed.session],
        )?;
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                resume_state, metadata_json, created_at, updated_at, validated_at)
             VALUES ('saved', ?, 'claude-code', ?, 'available', ?, 1, 1, 1)",
            rusqlite::params![seed.session, PARENT_ID, binding.to_string()],
        )?;
        let stub = root.path().join("direct-claude");
        fs::write(
            &stub,
            r#"#!/bin/sh
set -eu
printf '%s\n' "$@" "${ANTHROPIC_MODEL-}" "${ANTHROPIC_DEFAULT_HAIKU_MODEL-}" > "$0.received"
test "$1" = --settings
printf '%s\n' "$2" > "$0.settings"
shift 2
test "$1" = --model
test "$3" = --resume
test -z "${ANTHROPIC_MODEL-}"
test "${ANTHROPIC_DEFAULT_HAIKU_MODEL-}" = direct-haiku
printf 'direct resume ready\n'
/usr/bin/curl --silent --fail --noproxy '*' --max-time 8 \
  -H "x-api-key: ${ANTHROPIC_AUTH_TOKEN:-${ANTHROPIC_API_KEY-}}" -H 'Content-Type: application/json' \
  --data "{\"model\":\"$2\"}" "$ANTHROPIC_BASE_URL/v1/messages"
exec /bin/sleep 60
"#,
        )?;
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
        let mut runtime = RuntimeChild::spawn_configured_with(
            root.path(),
            "",
            &no_shell,
            Some(&stub),
            |command| {
                command.env("ANTHROPIC_MODEL", "matou-role/haiku");
            },
        )?;
        runtime.connect()?;
        // A cold restore can withhold frames until SessionStart confirms it.
        let deadline = Instant::now() + TIMEOUT;
        let settings = loop {
            if let Ok(settings) = fs::read_to_string(stub.with_extension("settings"))
                && settings.ends_with('\n')
            {
                break settings;
            }
            ensure!(
                Instant::now() < deadline,
                "direct resume of {binding}, CLI received {:?}",
                fs::read_to_string(stub.with_extension("received"))
            );
            thread::sleep(Duration::from_millis(10));
        };
        upstream_request(&upstream, "a", json!({"model":expected}))?;
        post_claude_identity(Path::new(settings.trim()), PARENT_ID, "default", expected)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Graph(graph) = runtime.event(deadline, true)?
                && graph["providerIdentityEvents"]
                    .as_array()
                    .is_some_and(|events| events.iter().any(|event| event["result"] == "confirmed"))
            {
                break;
            }
        }
        let restored = claude_binding(&db, &runtime.session)?.context("direct binding")?;
        assert_eq!(restored.metadata["providerConfigId"], "a");
        assert_ne!(restored.metadata["modelSelection"], "exact");
        if expected == "direct-haiku" {
            assert_eq!(
                post_claude_hook(Path::new(settings.trim()), json!({
                    "hook_event_name":"PostModelSwitch", "session_id":PARENT_ID,
                    "transcript_path":runtime.workspace.join(format!("{PARENT_ID}.jsonl")),
                    "source":"command", "requested_model":"direct-other", "to_model":"direct-other",
                }))?,
                200
            );
            let deadline = Instant::now() + TIMEOUT;
            loop {
                let binding = claude_binding(&db, &runtime.session)?.context("direct selected binding")?;
                if binding.metadata["modelSelection"] == "exact" {
                    assert_eq!(binding.metadata["model"], "direct-other");
                    assert_eq!(binding.metadata["providerConfigId"], "a");
                    assert!(binding.metadata["assignedRole"].is_null());
                    break;
                }
                runtime.event(deadline, true)?;
            }
        }
        runtime.send(Command::Shutdown)?;
        runtime.closed()?;
        assert!(runtime.wait()?.0.success());
    }
    Ok(())
}

#[test]
fn web_search_gateway_rebuilds_on_cold_resume_fork_and_permission_restart() -> Result<()> {
    assert_gateway_restarts(Some("search"))
}

#[test]
fn compaction_gateway_rebuilds_on_cold_resume_fork_and_permission_restart() -> Result<()> {
    assert_gateway_restarts(Some("compaction"))
}

fn assert_gateway_restarts(independent: Option<&str>) -> Result<()> {
    let web_search = independent == Some("search");
    let compaction = independent == Some("compaction");
    // Respect the isolated TMPDIR so the control socket fits macOS sun_path.
    let root = tempfile::Builder::new().prefix("").rand_bytes(5).tempdir()?;
    let no_shell = root.path().join("missing-shell");
    let mut seed = RuntimeChild::spawn_configured(root.path(), "", &no_shell, None)?;
    seed.ready()?;
    seed.send(Command::Shutdown)?;
    seed.closed()?;
    assert!(seed.wait()?.0.success());

    let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    upstream.set_nonblocking(true)?;
    let provider = |id| -> Result<Value> {
        let mut provider = json!({
            "id": id, "endpoint": format!("http://{}/{id}", upstream.local_addr()?),
            "apiKey": format!("synthetic-restart-{id}"), "model": "initial-model"
        });
        if independent.is_some() {
            provider["modelMapping"] = json!({"opus": "default-opus", "sonnet": "default-sonnet", "haiku": "default-haiku"});
        }
        Ok(provider)
    };
    fs::write(
        seed.data.join("provider-config.json"),
        json!({
            "version": 1, "activeProviderIds": {"claude-code": "a"},
            "providers": {"claude-code": [provider("a")?, provider("b")?]}
        })
        .to_string(),
    )?;
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    db.execute(
        "UPDATE sessions SET kind='claude-code' WHERE id=?1",
        [&seed.session],
    )?;
    let mut preferences = json!({
        "contextWindows": {},
        "compaction": {"mode": "follow", "effort": "follow"},
        "claudeRoleAssignments": {
            "sonnet": {"providerId": "a", "model": "first-sonnet"},
            "haiku": {"providerId": "a", "model": "first-haiku"}
        }
    });
    if web_search {
        preferences["claudeWebSearch"] = json!({"providerId": "b", "model": "first-search"});
    }
    if compaction {
        preferences["compaction"] =
            json!({"mode": "custom", "providerId": "b", "model": "first-compaction"});
    }
    db.execute(
        "INSERT INTO preferences VALUES ('agent.modelPreferences', ?1, 1)",
        [preferences.to_string()],
    )?;
    let stub = root.path().join("gateway-restart-cli");
    fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
case "$*" in
  *--fork-session*) phase=fork ;;
  *'--permission-mode plan'*) phase=permission ;;
  *--resume*) phase=resume ;;
  *) phase=initial ;;
esac
test "$ANTHROPIC_API_KEY" = matou-local-role-gateway
test "$CLAUDE_CODE_GATEWAY_HINT_HEADERS" = 1
test "$NO_PROXY" = fixture.invalid,127.0.0.1,localhost
test "$no_proxy" = "$NO_PROXY"
printf '%s\n' "$ANTHROPIC_BASE_URL" "$@" > "$0.$phase"
printf 'gateway %s ready\n' "$phase"
/usr/bin/curl --silent --fail --max-time 8 --noproxy '*' \
    -H 'content-type: application/json' -H "x-api-key: $ANTHROPIC_API_KEY" \
    --data "{\"model\":\"$ANTHROPIC_DEFAULT_SONNET_MODEL\"}" "$ANTHROPIC_BASE_URL/v1/messages"
printf '\n'
exec /bin/sleep 60
"#,
    )?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
    let spawn = || {
        RuntimeChild::spawn_configured_with(root.path(), "", &no_shell, Some(&stub), |command| {
            command
                .env("no_proxy", "fixture.invalid")
                .env("NO_PROXY", "overridden.invalid");
        })
    };
    let check_independent = |launch: &Launch, provider: &str, phase: &str| -> Result<()> {
        if let Some(kind) = independent {
            let marker = if compaction {
                "x-claude-code-compaction: manual\r\n"
            } else {
                ""
            };
            let model = format!("{phase}-{kind}");
            independent_request(&upstream, launch, provider, &model, marker)?;
            println!("PASS {phase} gateway forwards {kind} to {provider}/{model}");
        }
        Ok(())
    };
    let mut parent = spawn()?;
    parent.connect()?;
    // Two tiers share the source and there is no Opus row. The main model
    // remains literal, while Sonnet still has its own gateway route.
    let (parent_session, initial) =
        started(&mut parent, &stub, "initial", &["--model", "initial-model"])?;
    assert_eq!(parent_session, seed.session);
    upstream_request(&upstream, "a", json!({"model": "first-sonnet"}))?;
    check_independent(&initial, "b", "first")?;
    let binding = confirm(
        &mut parent,
        &db,
        &parent_session,
        &initial,
        PARENT_ID,
        "default",
    )?;
    let initial_run = list_runs(&db, &parent_session)?.remove(0);
    save_sonnet(
        &mut parent,
        1,
        "b",
        "resumed-sonnet",
        web_search.then_some(("a", "resumed-search")),
        compaction.then_some(("a", "resumed-compaction")),
    )?;
    check_independent(&initial, "b", "first")?;
    parent.send(Command::Shutdown)?;
    parent.closed()?;
    assert!(parent.wait()?.0.success());
    refused(&initial);

    let mut runtime = spawn()?;
    runtime.connect()?;
    let (restored_session, resumed) = started(
        &mut runtime,
        &stub,
        "resume",
        &["--model", RESTORED_MODEL, "--resume", PARENT_ID],
    )?;
    assert_eq!(restored_session, parent_session);
    assert_ne!(initial.url, resumed.url);
    refused(&initial);
    upstream_request(&upstream, "b", json!({"model": "resumed-sonnet"}))?;
    check_independent(&resumed, "a", "resumed")?;
    assert_eq!(
        confirm(
            &mut runtime,
            &db,
            &parent_session,
            &resumed,
            PARENT_ID,
            "default"
        )?
        .id,
        binding.id
    );
    let resumed_run = list_runs(&db, &parent_session)?
        .into_iter()
        .find(|run| run.status == "running")
        .context("resumed run")?;
    assert_ne!(initial_run.id, resumed_run.id);
    println!(
        "Cold resume: new run used the updated Sonnet assignment, confirmed the original identity, and the old listener refused connections"
    );

    for event in ["UserPromptSubmit", "Stop"] {
        assert_eq!(
            post_claude_hook(
                &resumed.settings,
                json!({
                    "hook_event_name": event, "session_id": PARENT_ID, "model": RESTORED_MODEL
                })
            )?,
            200
        );
    }
    let deadline = Instant::now() + TIMEOUT;
    while claude_binding(&db, &parent_session)?
        .context("parent binding")?
        .metadata["canFork"]
        != true
    {
        runtime.event(deadline, true)?;
    }
    save_sonnet(
        &mut runtime,
        2,
        "a",
        "forked-sonnet",
        web_search.then_some(("b", "forked-search")),
        compaction.then_some(("b", "forked-compaction")),
    )?;
    runtime.send(Command::ForkSession {
        scene_id: runtime.scene.clone(),
        source_session_id: parent_session.clone(),
        expected_binding_id: None,
        placement: ForkPlacement::Child,
        name: "Gateway child fixture".into(),
        worktree_mode: ForkWorktreeMode::Current,
        submission_key: "gateway-child".into(),
    })?;
    let (child_session, forked) = started(
        &mut runtime,
        &stub,
        "fork",
        &[
            "--model",
            RESTORED_MODEL,
            "--resume",
            PARENT_ID,
            "--fork-session",
        ],
    )?;
    assert_ne!(child_session, parent_session);
    assert_ne!(forked.url, resumed.url);
    TcpStream::connect_timeout(&resumed.address, Duration::from_secs(1))?;
    upstream_request(&upstream, "a", json!({"model": "forked-sonnet"}))?;
    check_independent(&forked, "b", "forked")?;
    check_independent(&resumed, "a", "resumed")?;
    confirm(
        &mut runtime,
        &db,
        &child_session,
        &forked,
        CHILD_ID,
        "default",
    )?;
    assert_eq!(
        claude_binding(&db, &parent_session)?
            .context("parent binding")?
            .provider_session_id,
        PARENT_ID
    );
    println!(
        "Fork: child used the newly saved Sonnet assignment and confirmed its own identity, while the live parent listener stayed reachable"
    );

    save_sonnet(
        &mut runtime,
        3,
        "b",
        "permission-sonnet",
        web_search.then_some(("a", "permission-search")),
        compaction.then_some(("a", "permission-compaction")),
    )?;
    runtime.send(Command::SetProviderPermissionMode {
        session_id: parent_session.clone(),
        mode: "plan".into(),
    })?;
    let (permission_session, restarted) = started(
        &mut runtime,
        &stub,
        "permission",
        &[
            "--model",
            RESTORED_MODEL,
            "--resume",
            PARENT_ID,
            "--permission-mode",
            "plan",
        ],
    )?;
    assert_eq!(permission_session, parent_session);
    assert_ne!(restarted.url, resumed.url);
    assert_ne!(restarted.url, forked.url);
    refused(&resumed);
    TcpStream::connect_timeout(&forked.address, Duration::from_secs(1))?;
    assert_shell_gone(u32::try_from(
        resumed_run.pid.context("resumed CLI process id")?,
    )?).context("assert_shell_gone after Claude permission restart")?;
    upstream_request(&upstream, "b", json!({"model": "permission-sonnet"}))?;
    check_independent(&restarted, "a", "permission")?;
    check_independent(&forked, "b", "forked")?;
    post_claude_identity(&restarted.settings, PARENT_ID, "plan", RESTORED_MODEL)?;
    let result = permission_mode_result(&mut runtime, "plan")?;
    assert!(result.get("error").is_none(), "{result}");
    let confirmed = claude_binding(&db, &parent_session)?.context("permission restart binding")?;
    assert_eq!(confirmed.id, binding.id);
    assert_eq!(confirmed.provider_session_id, PARENT_ID);
    assert_eq!(confirmed.metadata["model"], RESTORED_MODEL);
    assert_eq!(confirmed.metadata["permissionMode"], "plan");
    println!(
        "Permission restart: the previous CLI exited and its listener refused connections by the new launch; the new run kept the original identity"
    );

    runtime.send(Command::Shutdown)?;
    runtime.closed()?;
    assert!(runtime.wait()?.0.success());
    refused(&restarted);
    refused(&forked);
    Ok(())
}

#[test]
fn compaction_preferences_wire_round_trip_is_atomic_and_validates_exact_targets() -> Result<()> {
    let root = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
    let mut runtime =
        RuntimeChild::spawn_configured(root.path(), "", &root.path().join("no-shell"), None)?;
    runtime.ready()?;
    let config_path = runtime.data.join("provider-config.json");
    let mut config = json!({
        "version": 1, "activeProviderIds": {"claude-code":"work"},
        "providers": {"claude-code": [
            {"id":"work", "apiKey":"test-secret", "endpoint":"http://127.0.0.1:1/work", "model":"normal",
                "modelMapping":{"opus":"normal","sonnet":"normal","haiku":"normal"}},
            {"id":"catalog", "apiKey":"test-secret", "endpoint":"http://127.0.0.1:1/catalog", "model":"listed",
                "modelMetadata":[{"id":"listed", "resolvedModel":"claude-listed", "supportedEfforts":["high"]}]},
            {"id":"manual", "apiKey":"test-secret", "endpoint":"http://127.0.0.1:1/manual", "model":"default"},
            {"id":"empty", "apiKey":"test-secret", "endpoint":"http://127.0.0.1:1/empty", "model":"none", "modelMetadata":[]},
            {"id":"no-key", "endpoint":"http://127.0.0.1:1/no-key", "model":"none"},
            {"id":"account", "kind":"subscription", "endpoint":"https://example.invalid", "model":"none"}
        ]}
    });
    fs::write(&config_path, config.to_string())?;
    let db = Connection::open(runtime.data.join("matou.sqlite"))?;
    let mut request_id = 0;
    let mut send = |runtime: &mut RuntimeChild,
                    assignments: Option<Value>,
                    search: Option<Value>,
                    compaction: Option<Value>|
     -> Result<Value> {
        request_id += 1;
        let wire = if let Some(assignments) = assignments {
            let mut body = json!({"request_id": request_id, "assignments": assignments});
            if let Some(search) = search {
                body["webSearch"] = search;
            }
            if let Some(compaction) = compaction {
                body["compaction"] = compaction;
            }
            json!({"SetClaudeModelPreferences": body})
        } else {
            json!({"GetClaudeModelPreferences":{"request_id":request_id}})
        };
        let command: Command = serde_json::from_value(wire.clone())?;
        assert_eq!(serde_json::to_value(&command)?, wire);
        runtime.send(command)?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Graph(graph) = runtime.event(deadline, true)?
                && let Some(reply) = graph.get("claudeRoleAssignmentsResult")
            {
                assert_eq!(reply["requestId"], request_id);
                assert!(!reply.to_string().contains("test-secret"));
                return Ok(reply.clone());
            }
        }
    };
    let read = || -> Result<String> {
        Ok(db.query_row(
            "SELECT value_json FROM preferences WHERE key='agent.modelPreferences'",
            [],
            |row| row.get(0),
        )?)
    };
    let default = json!({"mode":"follow","effort":"follow"});
    let assignments = json!({"sonnet":{"providerId":"work","model":"normal"}});
    let web = json!({"providerId":"catalog","model":"listed","effort":"high"});
    let custom = json!({"mode":"custom","providerId":"catalog","model":"listed","effort":"high"});
    assert_eq!(send(&mut runtime, None, None, None)?["compaction"], default);
    println!("PASS default settings read");
    let saved = send(
        &mut runtime,
        Some(assignments.clone()),
        Some(web.clone()),
        Some(json!({"mode":"custom","providerId":" catalog ","model":" listed ","effort":"high"})),
    )?;
    assert_eq!(saved["assignments"], assignments);
    assert_eq!(saved["webSearch"], web);
    assert_eq!(saved["compaction"], custom);
    let stored: Value = serde_json::from_str(&read()?)?;
    assert_eq!(stored["claudeRoleAssignments"], assignments);
    assert_eq!(stored["claudeWebSearch"], web);
    assert_eq!(stored["compaction"], custom);
    println!("PASS normalized cross-provider compaction, assignments and search saved together");

    let old = send(&mut runtime, Some(assignments.clone()), None, None)?;
    assert_eq!(old["compaction"], custom);
    assert_eq!(old["webSearch"], web);
    println!("PASS omission preserves compaction and search");
    let before = read()?;
    for (provider, model, effort, error) in [
        ("missing", "listed", "follow", "供应商已不存在"),
        ("no-key", "none", "follow", "API Key 未配置"),
        ("empty", "none", "follow", "模型目录暂不可用"),
        ("account", "none", "follow", "供应商已不存在"),
        ("catalog", "claude-listed", "follow", "模型已不可用"),
        ("catalog", "listed", "low", "当前模型不支持所选推理强度"),
        ("catalog", "listed", "invalid", "Invalid compaction effort"),
        (
            "in ternal",
            "listed",
            "follow",
            "Invalid compaction providerId",
        ),
        ("catalog", "lis\u{7f}ted", "follow", "control character"),
        ("catalog", "  ", "follow", "model is empty"),
    ] {
        let reply = send(
            &mut runtime,
            Some(json!({})),
            Some(Value::Null),
            Some(json!({"mode":"custom","providerId":provider,"model":model,"effort":effort})),
        )?;
        assert!(
            reply["error"].as_str().unwrap_or_default().contains(error),
            "{reply}"
        );
        assert_eq!(read()?, before);
        println!(
            "PASS {provider}/{model:?}/{effort}: rejected and whole preferences row unchanged"
        );
    }

    config["providers"]["claude-code"][1]
        .as_object_mut()
        .unwrap()
        .remove("apiKey");
    fs::write(&config_path, config.to_string())?;
    assert_eq!(send(&mut runtime, None, None, None)?["compaction"], custom);
    assert_eq!(read()?, before);
    println!("PASS target invalidated after save retains exact preference");

    let hand_entered = json!({"mode":"custom","providerId":"manual","model":"entered"});
    let value = send(
        &mut runtime,
        Some(assignments.clone()),
        None,
        Some(hand_entered),
    )?;
    assert_eq!(
        value["compaction"],
        json!({"mode":"custom","providerId":"manual","model":"entered","effort":"follow"})
    );
    println!("PASS hand-entered target with absent catalog and omitted effort");

    let mut damaged: Value = serde_json::from_str(&read()?)?;
    damaged["compaction"]["effort"] = json!(42);
    db.execute(
        "UPDATE preferences SET value_json=?1 WHERE key='agent.modelPreferences'",
        [damaged.to_string()],
    )?;
    let read_back = send(&mut runtime, None, None, None)?;
    assert_eq!(read_back["assignments"], json!({}));
    assert!(read_back.get("webSearch").is_none());
    assert_eq!(read_back["compaction"], default);
    println!("PASS malformed compaction reads default for the whole row");

    let cleared = send(
        &mut runtime,
        Some(json!({})),
        Some(Value::Null),
        Some(Value::Null),
    )?;
    assert_eq!(cleared["webSearch"], Value::Null);
    assert_eq!(cleared["compaction"], default);
    let stored: Value = serde_json::from_str(&read()?)?;
    assert_eq!(stored["claudeRoleAssignments"], json!({}));
    assert!(stored.get("claudeWebSearch").is_none());
    assert_eq!(stored["compaction"], default);
    println!(
        "PASS null restores compaction default in the same transaction as search and assignments"
    );
    runtime.send(Command::Shutdown)?;
    runtime.closed()?;
    assert!(runtime.wait()?.0.success());
    Ok(())
}
