use super::*;
use rusqlite::params;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufRead, BufReader},
    net::{Ipv4Addr, TcpListener, TcpStream},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn upstream_request(listener: &TcpListener) -> Result<(TcpStream, HashMap<String, String>, Value)> {
    let deadline = Instant::now() + TIMEOUT;
    let stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => return Err(error).context("accept local cache fixture request"),
        }
    };
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    assert_eq!(line.trim(), "POST /v1/messages HTTP/1.1");
    let mut headers = HashMap::new();
    loop {
        line.clear();
        ensure!(reader.read_line(&mut line)? != 0, "unexpected request EOF");
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim().split_once(':').context("read request header")?;
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let mut body = vec![0; headers["content-length"].parse()?];
    reader.read_exact(&mut body)?;
    Ok((reader.into_inner(), headers, serde_json::from_slice(&body)?))
}

fn reply(mut upstream: TcpStream, status: &str, body: Value) -> Result<()> {
    let body = body.to_string();
    write!(
        upstream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    )?;
    Ok(())
}

struct Card {
    session: String,
    conversation: Uuid,
    gateway: url::Url,
}

fn main_request(card: &Card, upstream: &TcpListener, model: &str, usage: Value) -> Result<Value> {
    let mut client =
        TcpStream::connect(("127.0.0.1", card.gateway.port().context("gateway port")?))?;
    client.set_read_timeout(Some(TIMEOUT))?;
    let body = json!({
        "model": model,
        "stream": true,
        "max_tokens": 2000,
        "thinking": {"type": "enabled", "budget_tokens": 1024},
        "system": [{"type":"text","text":"cached prefix","cache_control":{"type":"ephemeral"}}],
        "messages": [{"role":"user","content":"fixture request"}],
        "metadata": {"user_id": json!({"session_id": card.conversation.to_string()}).to_string()},
    });
    let bytes = body.to_string();
    write!(
        client,
        "POST {}/v1/messages HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAnthropic-Version: 2023-06-01\r\nAnthropic-Beta: fixture-beta\r\nX-Claude-Code-Request-Class: main\r\nAuthorization: Bearer client-placeholder\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{bytes}",
        card.gateway.path(),
        bytes.len(),
    )?;
    let (socket, headers, forwarded) = upstream_request(upstream)?;
    assert_eq!(headers["x-api-key"], "fixture-cache-key");
    assert_eq!(forwarded["model"], model);
    reply(socket, "200 OK", json!({"usage": usage}))?;
    let mut response = String::new();
    client.read_to_string(&mut response)?;
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    Ok(forwarded)
}

fn wiring(runtime: &mut RuntimeChild, name: &str, id: u64) -> Result<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = runtime.event(deadline, true)?
            && graph["type"] == name
            && graph["requestId"] == id
        {
            assert!(graph["nodes"].is_array(), "{graph}");
            return Ok(graph);
        }
    }
}

fn hud(runtime: &mut RuntimeChild, session: &str, id: u64) -> Result<Value> {
    runtime.send(Command::GetAgentHud {
        request_id: id,
        session_id: session.to_owned(),
        foreground: false,
    })?;
    let graph = wiring(runtime, "agentHudResult", id)?;
    Ok(graph["result"]["hud"]["contextGuard"]["cache"].clone())
}

fn warm(runtime: &mut RuntimeChild, session: &str, id: u64) -> Result<()> {
    runtime.send(Command::WarmSessionCache {
        request_id: id,
        session_id: session.to_owned(),
    })
}

fn heat<'a>(graph: &'a Value, session: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["sessionId"] == session)
        .map(|node| &node["cacheHeat"])
        .unwrap_or(&Value::Null)
}

#[test]
fn cache_hud_projects_multiple_cards_and_warms_only_the_bound_gateway_once_per_turn() -> Result<()>
{
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .context("fixture workspace root")?;
    let root = tempfile::tempdir_in(project)?;
    let mut seed = RuntimeChild::spawn(root.path())?;
    seed.hello()?;
    let shell = seed.session.clone();
    let mut sessions = Vec::new();
    for _ in 0..3 {
        seed.send(Command::CreateShellSibling {
            scene_id: seed.scene.clone(),
            source_session_id: shell.clone(),
            parent_session_id: None,
        })?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Navigation { hierarchy, .. } = seed.event(deadline, true)? {
                sessions.push(hierarchy.session.context("fixture card created")?.id);
                break;
            }
        }
    }
    seed.send(Command::Shutdown)?;
    seed.closed()?;
    assert!(seed.wait()?.0.success());

    let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    upstream.set_nonblocking(true)?;
    fs::write(
        seed.data.join("provider-config.json"),
        json!({
            "version": 1,
            "activeProviderIds": {"claude-code": "fixture"},
            "providers": {"claude-code": [{"id": "fixture", "model": "fixture-main",
                "endpoint": format!("http://{}", upstream.local_addr()?),
                "apiKey": "fixture-cache-key"}]}
        })
        .to_string(),
    )?;
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    db.execute(
        "INSERT INTO preferences VALUES ('agent.modelPreferences', ?, 1)",
        [
            json!({"contextWindows": {}, "compaction":{"mode":"follow","effort":"follow"},
            "claudeRoleAssignments":{
                "sonnet":{"providerId":"fixture","model":"fixture-default"},
                "haiku":{"providerId":"fixture","model":"fixture-haiku"}
            }})
            .to_string(),
        ],
    )?;
    drop(db);

    let stub = root.path().join("cache-cli");
    fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$ANTHROPIC_BASE_URL" "$@" > "$0.$$"
printf 'CACHE_READY_%s\n' "$$"
while IFS= read -r line; do
  printf 'USER_INPUT=%s\n' "$line"
done
"#,
    )?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;
    let mut runtime = RuntimeChild::spawn_configured_with(
        root.path(),
        &format!("PROMPT='{PROMPT} '\n"),
        Path::new("/bin/zsh"),
        Some(&stub),
        |command| {
            command.env("no_proxy", "127.0.0.1,localhost");
        },
    )?;
    runtime.connect()?;
    let mut cards = HashMap::new();
    for session in sessions.iter().chain(std::iter::once(&shell)) {
        runtime.send(Command::FocusSession {
            scene_id: runtime.scene.clone(),
            session_id: session.clone(),
        })?;
        runtime.send(Command::Resize {
            session_id: session.clone(),
            cols: 90,
            rows: 24,
            cell_width_px: 9,
            cell_height_px: 18,
        })?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Frame {
                session_id, screen, ..
            } = runtime.event(deadline, true)?
                && session_id == *session
                && screen_has_line(&screen, PROMPT)
            {
                break;
            }
        }
        if session == &shell {
            break;
        }
        runtime.send(Command::Input {
            session_id: session.clone(),
            bytes: b"claude\r".to_vec(),
            defer_ordering: false,
        })?;
        let deadline = Instant::now() + TIMEOUT;
        let pid = loop {
            if let Event::Frame {
                session_id, screen, ..
            } = runtime.event(deadline, true)?
                && session_id == *session
                && let Some(pid) = screen.cells.chunks(screen.cols).find_map(|cells| {
                    let row: String = cells.iter().map(|cell| cell.text.as_str()).collect();
                    row.trim().strip_prefix("CACHE_READY_")?.parse::<u32>().ok()
                })
            {
                break pid;
            }
        };
        let recorded = fs::read_to_string(stub.with_extension(pid.to_string()))?;
        let mut lines = recorded.lines();
        let gateway = url::Url::parse(lines.next().context("fixture gateway URL")?)?;
        assert_eq!(lines.next(), Some("--settings"));
        let settings = PathBuf::from(lines.next().context("fixture settings path")?);
        assert_eq!(lines.collect::<Vec<_>>(), ["--model", "fixture-main"]);
        let conversation = Uuid::new_v4();
        post_claude_identity(
            &settings,
            &conversation.to_string(),
            "default",
            "fixture-main",
        )?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Graph(graph) = runtime.event(deadline, true)?
                && graph["providerIdentityEvents"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|event| event["result"] == "confirmed" && event["sessionId"] == *session)
            {
                break;
            }
        }
        cards.insert(
            session.clone(),
            Card {
                session: session.clone(),
                conversation,
                gateway,
            },
        );
    }

    let first = &cards[&sessions[0]];
    let second = &cards[&sessions[1]];
    let small = &cards[&sessions[2]];
    assert!(hud(&mut runtime, &small.session, 9)?.is_null());
    let usage = |read, new, expiry| {
        json!({
            "cache_read_input_tokens":read, "input_tokens":new, "cache_expires_at_ms":expiry
        })
    };
    let match_before = now_ms() + 40_000;
    main_request(
        first,
        &upstream,
        "fixture-main",
        usage(90_000, 10_000, match_before),
    )?;
    main_request(
        second,
        &upstream,
        "fixture-main",
        usage(80_000, 5_000, now_ms() + 180_000),
    )?;
    main_request(
        small,
        &upstream,
        "fixture-main",
        usage(20_000, 1_000, now_ms() + 40_000),
    )?;
    let small_cache = hud(&mut runtime, &small.session, 10)?;
    assert_eq!(small_cache["usedTokens"], 21_000);
    let deadline = Instant::now() + TIMEOUT;
    let graph = loop {
        if let Event::Graph(graph) = runtime.event(deadline, true)?
            && graph["nodes"].is_array()
            && heat(&graph, &first.session)["expiringSoon"] == true
            && heat(&graph, &second.session)["usedTokens"] == 85_000
            && heat(&graph, &small.session)["expiringSoon"] == true
        {
            break graph;
        }
    };
    assert_eq!(heat(&graph, &first.session)["usedTokens"], 100_000);
    assert_eq!(heat(&graph, &small.session)["usedTokens"], 21_000);
    assert!(heat(&graph, &shell).is_null());

    warm(&mut runtime, &small.session, 29)?;
    let (socket, _, replay) = upstream_request(&upstream)?;
    assert_eq!(replay["max_tokens"], 1);
    reply(
        socket,
        "200 OK",
        json!({"usage": usage(20_000, 1_000, now_ms() + 240_000)}),
    )?;
    assert_eq!(
        wiring(&mut runtime, "warmSessionCacheResult", 29)?["result"]["refreshed"],
        true
    );

    for (id, model, expected) in [
        (11, "fixture-main", "none"),
        (12, "fixture-main", "prefix_anomaly"),
        (13, "fixture-other", "model_or_account_switched"),
    ] {
        main_request(
            second,
            &upstream,
            model,
            usage(10_000, 80_000, now_ms() + 180_000),
        )?;
        let cache = hud(&mut runtime, &second.session, id)?;
        assert_eq!(cache["dropReason"], expected, "{cache}");
    }
    main_request(
        second,
        &upstream,
        "fixture-other",
        usage(85_000, 5_000, now_ms() - 1_000),
    )?;
    let cold = hud(&mut runtime, &second.session, 14)?;
    assert_eq!(cold["dropReason"], "expired");
    assert_eq!(cold["warm"], false);
    assert!(cold["expiredAgoSec"].is_u64());

    warm(&mut runtime, &shell, 15)?;
    let rejected = wiring(&mut runtime, "warmSessionCacheResult", 15)?;
    assert!(
        rejected["error"]
            .as_str()
            .unwrap_or_default()
            .contains("isn't supported")
    );
    let cache = hud(&mut runtime, &first.session, 16)?;
    assert_eq!(cache["manualWarmSupported"], true);
    assert_eq!(cache["manualWarmUsedThisTurn"], 0);
    assert_eq!(cache["cacheReadTokens"], 90_000);
    assert_eq!(cache["newInputTokens"], 10_000);
    assert_eq!(cache["savedReadPercent"], 90.);
    let ttl_before = cache["remainingSec"].as_u64().context("previous TTL")?;

    warm(&mut runtime, &first.session, 17)?;
    let (socket, headers, replay) = upstream_request(&upstream)?;
    assert_eq!(headers["x-api-key"], "fixture-cache-key");
    assert_eq!(headers["anthropic-version"], "2023-06-01");
    assert_eq!(headers["anthropic-beta"], "fixture-beta");
    assert!(!headers.contains_key("authorization"));
    assert_eq!(replay["stream"], false);
    assert_eq!(replay["max_tokens"], 1);
    assert!(replay.get("thinking").is_none());
    assert_eq!(replay["system"][0]["cache_control"]["type"], "ephemeral");
    // The pending HTTP response does not block other commands or start a second request.
    assert_eq!(hud(&mut runtime, &small.session, 18)?["usedTokens"], 21_000);
    warm(&mut runtime, &first.session, 19)?;
    let duplicate = wiring(&mut runtime, "warmSessionCacheResult", 19)?;
    assert!(
        duplicate["error"]
            .as_str()
            .unwrap_or_default()
            .contains("already")
    );
    reply(
        socket,
        "200 OK",
        json!({"usage":usage(0, 100_000, now_ms() + 240_000)}),
    )?;
    let miss = wiring(&mut runtime, "warmSessionCacheResult", 17)?;
    assert_eq!(
        miss["result"],
        json!({"refreshed":false, "reason":"cache-missed",
        "cacheReadTokens":0, "usedThisTurn":1, "maxPerTurn":1})
    );
    let cache = hud(&mut runtime, &first.session, 20)?;
    assert!(cache["remainingSec"].as_u64().unwrap() <= ttl_before);
    assert_eq!(cache["cacheReadTokens"], 90_000);
    assert_eq!(cache["manualWarmUsedThisTurn"], 1);
    warm(&mut runtime, &first.session, 21)?;
    assert!(
        wiring(&mut runtime, "warmSessionCacheResult", 21)?["error"]
            .as_str()
            .unwrap_or_default()
            .contains("already been used")
    );

    runtime.send(Command::Input {
        session_id: first.session.clone(),
        bytes: b"new user round\r".to_vec(),
        defer_ordering: false,
    })?;
    assert_eq!(
        hud(&mut runtime, &first.session, 22)?["manualWarmUsedThisTurn"],
        0
    );
    warm(&mut runtime, &first.session, 23)?;
    let (socket, _, input_reset_replay) = upstream_request(&upstream)?;
    assert_eq!(input_reset_replay, replay);
    reply(
        socket,
        "503 Service Unavailable",
        json!({"error":"fixture outage"}),
    )?;
    assert!(
        wiring(&mut runtime, "warmSessionCacheResult", 23)?["error"]
            .as_str()
            .unwrap_or_default()
            .contains("503")
    );

    let main = main_request(
        first,
        &upstream,
        "fixture-main",
        usage(90_000, 10_000, now_ms() + 40_000),
    )?;
    assert_eq!(
        hud(&mut runtime, &first.session, 24)?["manualWarmUsedThisTurn"],
        0
    );
    warm(&mut runtime, &first.session, 25)?;
    let (socket, _, replay) = upstream_request(&upstream)?;
    let mut expected = main;
    expected["stream"] = json!(false);
    expected["max_tokens"] = json!(1);
    expected.as_object_mut().unwrap().remove("thinking");
    assert_eq!(replay, expected);
    reply(
        socket,
        "200 OK",
        json!({"usage": {"prompt_tokens":100_000,
        "prompt_tokens_details":{"cached_tokens":95_000},"completion_tokens":1,
        "cache_expires_at_ms":now_ms() + 240_000}}),
    )?;
    let hit = wiring(&mut runtime, "warmSessionCacheResult", 25)?;
    assert_eq!(hit["result"]["refreshed"], true);
    assert_eq!(hit["result"]["cacheReadTokens"], 95_000);
    assert_eq!(hit["result"]["usedThisTurn"], 1);
    assert!(hit["result"]["remainingSec"].as_u64().unwrap() >= 235);
    assert_eq!(heat(&hit, &first.session)["expiringSoon"], false);
    assert_eq!(
        hud(&mut runtime, &first.session, 26)?["savedReadPercent"],
        95.
    );
    main_request(
        first,
        &upstream,
        "fixture-main",
        usage(90_000, 10_000, now_ms() + 40_000),
    )?;
    warm(&mut runtime, &first.session, 27)?;
    let (socket, _, _) = upstream_request(&upstream)?;
    main_request(
        first,
        &upstream,
        "fixture-main",
        usage(97_000, 3_000, now_ms() + 40_000),
    )?;
    reply(
        socket,
        "200 OK",
        json!({"usage": usage(50_000, 50_000, now_ms() + 240_000)}),
    )?;
    let stale = wiring(&mut runtime, "warmSessionCacheResult", 27)?;
    assert!(
        stale["error"]
            .as_str()
            .unwrap_or_default()
            .contains("session changed")
    );
    let cache = hud(&mut runtime, &first.session, 28)?;
    assert_eq!(cache["cacheReadTokens"], 97_000);
    assert_eq!(cache["manualWarmUsedThisTurn"], 0);
    assert_eq!(
        upstream.accept().unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    runtime.send(Command::Shutdown)?;
    runtime.closed()?;
    assert!(runtime.wait()?.0.success());
    Ok(())
}

#[test]
fn cache_hud_recovers_gateway_ttl_from_saved_conversation_without_a_new_request() -> Result<()> {
    let project = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .context("fixture workspace root")?;
    let root = tempfile::tempdir_in(project)?;
    let no_shell = root.path().join("missing-shell");
    let mut seed = RuntimeChild::spawn_configured(root.path(), "", &no_shell, None)?;
    seed.ready()?;
    seed.send(Command::Shutdown)?;
    seed.closed()?;
    assert!(seed.wait()?.0.success());

    let conversation = Uuid::new_v4().to_string();
    let model = "claude-sonnet-fixture";
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    db.execute(
        "UPDATE sessions SET kind='claude-code' WHERE id=?",
        [&seed.session],
    )?;
    db.execute(
        "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
             resume_state, restore_state, metadata_json, created_at, updated_at, validated_at)
         VALUES ('cache-binding', ?, 'claude-code', ?, 'available', 'none', ?, 1, 1, 1)",
        params![
            seed.session,
            conversation,
            json!({"providerConfigId":"fixture", "model":model, "observedUserPrompt":true})
                .to_string(),
        ],
    )?;
    drop(db);

    let transcript = seed_catalog(root.path(), &seed.workspace, &conversation)?;
    let stub = root.path().join("cache-restore-cli");
    fs::write(
        &stub,
        r#"#!/bin/sh
set -eu
printf '%s\n' "$ANTHROPIC_BASE_URL" "$@" > "$0.launch"
printf 'CACHE_RESTORED\n'
exec /bin/sleep 60
"#,
    )?;
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o700))?;

    for (endpoint, elapsed_ms, read, created, timing, warm) in [
        (
            "https://api.deepseek.com/anthropic",
            30_000,
            20_000,
            0,
            "estimate",
            true,
        ),
        (
            "https://api.deepseek.com/anthropic",
            800_000,
            0,
            452_000,
            "estimate",
            false,
        ),
        (
            "https://unknown-cache.example",
            800_000,
            452_000,
            0,
            "unknown",
            false,
        ),
        (
            "https://api.deepseek.com/anthropic",
            800_000,
            0,
            0,
            "",
            false,
        ),
    ] {
        fs::write(
            seed.data.join("provider-config.json"),
            json!({
                "version":1, "activeProviderIds":{"claude-code":"fixture"},
                "providers":{"claude-code":[{"id":"fixture", "model":model,
                    "endpoint":endpoint, "apiKey":"fixture-cache-key", "reasoningEffort":"medium"}]}
            })
            .to_string(),
        )?;
        let observed_at = now_ms() - elapsed_ms;
        fs::write(
            &transcript,
            format!(
                "{}\n",
                json!({
                    "type":"assistant", "sessionId":conversation, "timestamp":observed_at,
                    "customTitle": timing.is_empty().then_some("Saved turn without cache"),
                    "cwd": seed.workspace, "message": {
                        "id":"msg_saved_cache", "role":"assistant", "model":model,
                        "content":[{"type":"text", "text":"Saved response"}],
                        "usage":{"input_tokens":1_000, "cache_read_input_tokens":read,
                                 "cache_creation_input_tokens":created, "output_tokens":1},
                    },
                })
            ),
        )?;
        let mut resumed = RuntimeChild::spawn_configured(root.path(), "", &no_shell, Some(&stub))?;
        resumed.connect()?;
        assert_eq!(resumed.session, seed.session);
        resumed.frame(|_, screen, _| screen_has_line(screen, "CACHE_RESTORED"))?;
        let launch = fs::read_to_string(stub.with_extension("launch"))?;
        assert!(
            launch
                .lines()
                .next()
                .unwrap()
                .starts_with("http://127.0.0.1:"),
            "{launch}"
        );
        assert!(
            launch
                .lines()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|args| args == ["--resume", &conversation]),
            "{launch}"
        );

        let settings = launch
            .lines()
            .zip(launch.lines().skip(1))
            .find_map(|(flag, value)| (flag == "--settings").then_some(Path::new(value)))
            .context("fixture hook settings")?;
        assert_eq!(
            post_claude_hook(
                settings,
                json!({
                    "hook_event_name":"SessionStart", "session_id":conversation,
                    "permission_mode":"default", "model":model, "transcript_path":transcript,
                })
            )?,
            200
        );

        let deadline = Instant::now() + TIMEOUT;
        let used = read + created + 1_001;
        let mut request_id = 0;
        loop {
            request_id += 1;
            resumed.send(Command::GetAgentHud {
                request_id,
                session_id: seed.session.clone(),
                foreground: false,
            })?;
            let graph = wiring(&mut resumed, "agentHudResult", request_id)?;
            let hud = &graph["result"]["hud"];
            let cache = &hud["contextGuard"]["cache"];
            let card_heat = heat(&graph, &seed.session);
            if timing.is_empty() {
                if graph["nodes"][0]["providerTitle"] == "Saved turn without cache" {
                    assert!(cache.is_null() && card_heat.is_null(), "{graph}");
                    break;
                }
            } else if !cache.is_null() && !card_heat.is_null() {
                assert_eq!(cache["timing"], timing, "{cache}");
                assert_eq!(cache["warm"], warm, "{cache}");
                assert_eq!(cache["usedTokens"], used, "{cache}");
                assert_eq!(cache["manualWarmSupported"], false, "{cache}");
                assert_eq!(card_heat["usedTokens"], used, "{card_heat}");
                assert_eq!(card_heat["timing"], timing, "{card_heat}");
                assert_eq!(card_heat["warm"], warm, "{card_heat}");
                if timing == "estimate" {
                    assert_eq!(cache["ttlSec"], 600, "{cache}");
                    if warm {
                        assert!(cache["remainingSec"].as_u64().unwrap() > 500, "{cache}");
                    } else {
                        let deadline_ms = observed_at + 600_000;
                        assert_eq!(cache["coldSinceMs"], deadline_ms, "{cache}");
                        assert_eq!(cache["dropReason"], "expired", "{cache}");
                        assert_eq!(card_heat["coldSinceMs"], deadline_ms, "{card_heat}");
                    }
                } else {
                    assert!(cache["coldSinceMs"].is_null(), "{cache}");
                }
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "restored transcript cache was never projected for {endpoint}: {graph}"
            );
            thread::sleep(Duration::from_millis(40));
        }
        resumed.send(Command::Shutdown)?;
        resumed.closed()?;
        let (status, stderr) = resumed.wait()?;
        ensure!(status.success(), "restored runtime shutdown: {stderr}");
    }
    Ok(())
}
