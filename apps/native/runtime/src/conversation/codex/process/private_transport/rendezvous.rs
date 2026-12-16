use super::*;
use serde_json::Value;
#[cfg(test)]
use serde_json::json;

mod local;
pub(in crate::conversation::codex) use local::{Once, Wire};

pub(in crate::conversation::codex) fn next(input: &mut BufReader<Wire>, output: &mut Wire) -> io::Result<Option<String>> {
    if input.buffer().is_empty() && !input.get_ref().pending()? { return Ok(None); }
    input.get_mut().renew();
    output.renew();
    websocket::read_message::<true>(input, |data| output.send(10, data))
}

// No bytes are consumed at the freeze barrier. A queued heartbeat cannot
// write to the service; any application data behind it stays frozen too.
pub(in crate::conversation::codex) fn pending_data(input: &mut BufReader<Wire>) -> io::Result<bool> {
    use std::io::BufRead;
    if input.buffer().is_empty() && !input.get_ref().pending()? { return Ok(false); }
    input.get_mut().renew();
    Ok(!heartbeat_only(input.fill_buf()?))
}

fn heartbeat_only(mut bytes: &[u8]) -> bool {
    if bytes.is_empty() { return false; }
    while !bytes.is_empty() {
        if !matches!(bytes[0], 0x89 | 0x8a)
            || !matches!(websocket::read_message::<true>(&mut bytes, |_| Ok(())), Ok(None)) {
            return false;
        }
    }
    true
}

#[test]
fn quit15_heartbeat_must_not_hide_a_buffered_request_or_partial_frame() {
    let mut bytes = Vec::new();
    websocket::send(&mut bytes, 9, b"ping").unwrap();
    websocket::send(&mut bytes, 10, b"").unwrap();
    assert!(heartbeat_only(&bytes));
    assert!(!heartbeat_only(&bytes[..bytes.len()-1]));
    websocket::send(&mut bytes, 1, b"request").unwrap();
    assert!(!heartbeat_only(&bytes));
}

#[cfg(test)]
use crate::conversation::{
    codex::{protocol::RequestId, settings},
    restore::RestoreFacts,
};

pub(in crate::conversation::codex) fn permitted(method: &str, params: &Value, id: &str, cwd: &Path) -> bool {
    let Some(fields) = params.as_object() else {
        return params.is_null() && matches!(method, "configRequirements/read" | "collaborationMode/list");
    };
    match method {
        "thread/resume" => {
            !id.is_empty()
                && params["threadId"] == id
                && fields.iter().all(|(key, v)| match key.as_str() {
                    "threadId" => true,
                    "excludeTurns" => v.is_boolean() || v.is_null(),
                    "cwd" => v.is_null() || v.as_str().is_some_and(|s| Path::new(s) == cwd),
                    "path" | "history" | "model" | "modelProvider" | "serviceTier" | "approvalPolicy"
                    | "approvalsReviewer" | "sandbox" | "config" | "baseInstructions" | "developerInstructions"
                    | "personality" | "persistExtendedHistory" | "threadSource" | "permissions"
                    | "initialTurnsPage" | "runtimeWorkspaceRoots" => v.is_null(),
                    _ => false,
                })
        }
        "thread/read" => {
            if !params["includeTurns"].is_null() && !params["includeTurns"].is_boolean() { return false; }
            params["threadId"] == id
                && fields
                    .keys()
                    .all(|k| matches!(k.as_str(), "threadId" | "includeTurns"))
        }
        "account/bedrock/checkGovCloudRequirements" => fields.is_empty(),
        "account/read" => fields
            .iter()
            .all(|(k, v)| k == "refreshToken" && (v.is_null() || v == false)),
        "hooks/list" => {
            fields.iter().all(|(k,v)| k == "cwds" || (k == "threadId" && v.is_null())) && params["cwds"].as_array().is_some_and(|dirs| {
                dirs.len() == 1 && dirs[0].as_str().is_some_and(|s| Path::new(s) == cwd)
            })
        },
        "configRequirements/read" | "collaborationMode/list" => fields.is_empty(),
        "model/list" => fields.iter().all(|(key, v)| match key.as_str() {
            "limit" => v.is_null() || v.as_u64().is_some_and(|n| (1..=1000).contains(&n)),
            "cursor" => v.is_null() || v.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 1024),
            "includeHidden" => v.is_null() || v.is_boolean(),
            "modelProvider" => v.is_null(),
            _ => false,
        }),
        _ => false,
    }
}
#[test]
fn startup_is_read_only_and_card_scoped() {
    let check = |method, params| permitted(method, &params, "t", Path::new("project"));
    for (method, params) in [
        ("thread/read", json!({"threadId":"t","includeTurns":1})),
        ("model/list", json!({"config":{}})),
        ("model/list", json!({"cursor":""})),
        ("collaborationMode/list", json!({"cwd":"other"})),
        ("configRequirements/read", json!({"refresh":true})),
        ("config/read", json!({"cwd":"other"})),
        ("skills/list", json!({"forceReload":true})),
        ("experimentalFeature/list", json!({})),
        ("account/read", json!({"refreshToken":true})),
    ] { assert!(!check(method, params), "{method}"); }
    assert!(check("thread/resume", json!({"threadId":"t","excludeTurns":true})));
    assert!(check("model/list", json!({"limit":100,"cursor":null,"includeHidden":false})));
}

#[test]
fn only_exact_resume_without_changes() {
    let check = |method, params| permitted(method, &params, "t", Path::new("project"));
    assert!(check(
        "thread/resume",
        json!({"threadId":"t","cwd":"project","model":null})
    ));
    for params in [
        json!({"threadId":"u"}),
        json!({"threadId":"t","cwd":"else"}),
        json!({"threadId":"t","model":"changed"}),
        json!({"threadId":"t","config":{}}),
        json!({"threadId":"t","history":[]}),
        json!({"threadId":"t","unexpected":null}),
    ] {
        assert!(!check("thread/resume", params));
    }
    for method in [
        "thread/start",
        "turn/start",
        "thread/settings/update",
        "account/login/start",
        "unknown",
    ] {
        assert!(!check(method, json!({"threadId":"t"})));
    }
}
#[test]
fn masked_client_frames_only() {
    let mut bytes = vec![];
    websocket::send(&mut bytes, 1, b"test").unwrap();
    assert!(websocket::message(&mut &bytes[..], |_| Ok(())).is_err());
    assert_eq!(
        websocket::client_message(&mut &bytes[..], |_| Ok(())).unwrap(),
        "test"
    );
}

#[cfg(test)]
mod isolated {
use super::*;
// No keyboard or interactive forwarding in this experiment. The native resume
// response remains withheld; receipt does NOT imply TUI readiness or account proof.
#[derive(PartialEq, Eq)]
struct Receipt(RestoreFacts, Value);
fn receipt(reply: &Value, id: &str, cwd: &Path) -> Option<Receipt> {
    let thread = &reply["thread"];
    let facts = RestoreFacts::codex(
        id.into(),
        reply,
        Some(settings::permission_fact(reply, "sandbox")?),
    );
    if id.is_empty()
        || thread["id"] != id
        || thread["modelProvider"] != reply["modelProvider"]
        || facts.model.is_none()
        || facts.route.is_none()
        || facts.network.is_none()
        || facts.cwd.as_deref() != Some(cwd)
        || Path::new(thread["cwd"].as_str()?) != cwd
        || reply["sandbox"]["type"] != "readOnly"
        || (!reply.get("reasoningEffort")?.is_null() && facts.effort.is_none())
    {
        return None;
    }
    Some(Receipt(facts, reply["sandbox"].clone()))
}
#[test]
fn missing_or_wrong_evidence_never_matches() {
    let sample = json!({"thread":{"id":"t","cwd":"p","modelProvider":"local"},"cwd":"p","model":"sample","modelProvider":"local","reasoningEffort":null,"sandbox":{"type":"readOnly","networkAccess":false},"approvalPolicy":"on-request","approvalsReviewer":"user"});
    let parse = |v: &Value| receipt(v, "t", Path::new("p"));
    assert!(parse(&sample).is_some());
    for key in sample.as_object().unwrap().keys() {
        let mut v = sample.clone();
        v.as_object_mut().unwrap().remove(key);
        assert!(parse(&v).is_none());
    }
    for key in ["id", "cwd", "modelProvider"] {
        let mut v = sample.clone();
        v["thread"][key] = json!("other");
        assert!(parse(&v).is_none());
    }
}

type Check<T> = Result<T, &'static str>;
fn rpc(
    server: &mut AppServer,
    id: RequestId,
    method: &str,
    params: Value,
    end: Instant,
) -> Check<Value> {
    server
        .write(&CodexOutbound::Request {
            id: id.clone(),
            method: method.into(),
            params,
        })
        .map_err(|_| "write")?;
    while Instant::now() < end {
        match server
            .read(end.saturating_duration_since(Instant::now()))
            .map_err(|_| "read")?
        {
            Some(CodexInbound::Response {
                id: got,
                result: Some(value),
                error: None,
            }) if got == id => return Ok(value),
            Some(CodexInbound::Notification { method, .. })
                if matches!(
                    method.as_str(),
                    "thread/started" | "thread/status/changed" | "warning" | "configWarning"
                        | "remoteControl/status/changed"
                ) =>
            {
                ()
            }
            Some(CodexInbound::ServerRequest { .. }) => {
                return Err("server request; no answer sent");
            }
            Some(CodexInbound::Notification { .. }) => {
                return Err("unexpected notification");
            }
            _ => return Err("missing or mismatched reply"),
        }
    }
    Err("deadline")
}
fn initialized(server: &AppServer) -> Check<()> {
    server
        .write(&CodexOutbound::Notification {
            method: "initialized".into(),
        })
        .map_err(|_| "initialized")
}
fn seed(service: &mut PrivateService, end: Instant) -> Check<(String, Receipt)> {
    let mut server = service
        .attach(Duration::from_secs(5))
        .map_err(|_| "seed attach")?;
    rpc(
        &mut server,
        RequestId::Number(1),
        "initialize",
        json!({"clientInfo":{"name":"matou","version":"1"},"capabilities":{"experimentalApi":true}}),
        end,
    )?;
    initialized(&server)?;
    let started = rpc(
        &mut server,
        RequestId::Number(2),
        "thread/start",
        json!({"cwd":service.cwd,"sandbox":"read-only","approvalPolicy":"on-request"}),
        end,
    )?;
    let id = started["thread"]["id"]
        .as_str()
        .filter(|s| uuid::Uuid::parse_str(s).is_ok())
        .ok_or("seed id")?
        .to_owned();
    let expected = receipt(&started, &id, &service.cwd).ok_or("seed facts")?;
    rpc(
        &mut server,
        RequestId::Number(3),
        "thread/inject_items",
        json!({"threadId":id,"items":[{"type":"message","role":"user","content":[{"type":"input_text","text":"offline sample"}]}]}),
        end,
    )?;
    server.shutdown().map_err(|_| "seed release")?;
    Ok((id, expected))
}
fn meet(
    wire: local::Wire,
    server: &mut AppServer,
    id: &str,
    cwd: &Path,
    end: Instant,
) -> Check<Receipt> {
    let (mut input, mut output) = wire.upgrade().map_err(|_| "upgrade")?;
    for step in 0..64 {
        let line = websocket::client_message(&mut input, |data| output.send(10, data))
            .map_err(|_| "frame")?;
        let frame = decode_inbound(&line).map_err(|_| "decode")?;
        if step == 1 {
            if !matches!(frame,CodexInbound::Notification{method,params} if method=="initialized" && (params.is_null() || params==json!({})))
            {
                return Err("expected initialized");
            }
            initialized(server)?;
            continue;
        }
        let CodexInbound::ServerRequest {
            id: request,
            method,
            params,
        } = frame
        else {
            return Err("not a request");
        };
        if step == 0 {
            if method != "initialize"
                || !["name", "version"].iter().all(|k| {
                    params["clientInfo"][k]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                })
            {
                return Err("expected initialize");
            }
        } else if !permitted(&method, &params, id, cwd) {
            return Err(match method.as_str() {
                "thread/resume" => "resume parameters rejected",
                "thread/start" => "new thread rejected",
                "turn/start" => "task rejected",
                "account/read" => "account refresh rejected",
                _ => "not allowlisted",
            });
        }
        let result = rpc(server, request.clone(), &method, params, end)?;
        if method == "thread/resume" {
            return receipt(&result, id, cwd).ok_or("invalid resume facts");
        }
        if method == "account/read" && !result["account"].is_null() {
            return Err("not isolated");
        }
        let response = encode_outbound(&CodexOutbound::Response {
            id: request,
            result,
        })
        .map_err(|_| "encode")?;
        output.send(1, response.as_bytes()).map_err(|_| "reply")?;
    }
    Err("request limit")
}

#[test]
#[ignore = "requires offline sandbox, MATOU_TEST_CODEX_NATIVE and empty MATOU_TEST_CODEX_ROOT on Windows"]
fn isolated_native_no_input() -> Check<()> {
    use portable_pty::{CommandBuilder, PtySize, native_pty_system};
    let (mut launch, home, root) = isolated_launch();
    launch.env.remove(std::ffi::OsStr::new("PATH"));
    launch
        .env
        .insert("PATH".into(), home.path().as_os_str().to_owned());
    // No account or model request: use a disposable local provider. Otherwise the
    // unauthenticated native TUI stops at sign-in and never requests a resume.
    let config = toml::to_string(&json!({
        "check_for_update_on_startup":false, "model":"deepseek-chat",
        "model_provider":"local-only", "model_providers":{"local-only":{
            "name":"Local test", "base_url":"http://127.0.0.1:1/v1", "wire_api":"responses"
        }},
        "model_reasoning_effort":"medium", "sandbox_mode":"read-only",
        "approval_policy":"on-request", "analytics":{"enabled":false},
        "projects":{(home.path().to_str().ok_or("home")?):{"trust_level":"trusted"}}
    })).map_err(|_|"config")?;
    std::fs::write(home.path().join("config.toml"), config).map_err(|_| "config")?;
    let mut service = PrivateService::start_in(launch, home.path(), &root, Duration::from_secs(10))
        .map_err(|_| "service")?;
    let (id, expected) = seed(&mut service, Instant::now() + Duration::from_secs(15))?;
    let mut server = service
        .attach(Duration::from_secs(5))
        .map_err(|_| "exclusive attach")?;
    assert!(service.remote().is_err());
    let once = local::Once::bind(&service).map_err(|_| "bind")?;
    let mut cmd = CommandBuilder::new(&service.launch.executable);
    cmd.cwd(home.path());
    cmd.env_clear();
    for (k, v) in &service.launch.env {
        cmd.env(k, v);
    }
    cmd.env("TERM", "xterm-256color");
    cmd.args(["resume", "--remote", once.address(), &id]);
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 32,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|_| "pty")?;
    let mut drain = pair.master.try_clone_reader().map_err(|_| "drain")?;
    let mut terminal = pair.master.take_writer().map_err(|_| "pty output")?;
    let drain = thread::Builder::new()
        .spawn(move || {
            // A headless PTY has no emulator to answer the cursor-position query.
            // Respond only to DSR, never with a keystroke or command.
            let mut buf = [0u8; 4096];
            let mut matched = 0;
            while let Ok(n) = io::Read::read(&mut drain, &mut buf) {
                if n == 0 { break; }
                for &byte in &buf[..n] {
                    if byte == b"\x1b[6n"[matched] { matched += 1; }
                    else { matched = usize::from(byte == 27); }
                    if matched == 4 {
                        matched = 0;
                        let _ = io::Write::write_all(&mut terminal, b"\x1b[1;1R");
                    }
                }
            }
        })
        .map_err(|_| "drain")?;
    let mut child = pair.slave.spawn_command(cmd).map_err(|_| "spawn")?;
    drop(pair.slave);
    let outcome = (|| {
        let end = Instant::now() + Duration::from_secs(20);
        let wire = once
            .accept(child.process_id().ok_or("pid")?, end)
            .map_err(|e| match e.kind() {
                io::ErrorKind::PermissionDenied => "peer unverified",
                io::ErrorKind::TimedOut => "no native connection",
                _ => "accept",
            })?;
        if child.try_wait().map_err(|_| "status")?.is_some() {
            return Err("early exit");
        }
        let observed = meet(wire, &mut server, &id, home.path(), end)?;
        if observed != expected {
            return Err("settings changed");
        }
        Ok(())
    })();
    // Disposable, never interactive. Stop the TUI before releasing its sole upstream.
    let _ = child.kill();
    let deadline = Instant::now() + Duration::from_secs(3);
    while child.try_wait().map_err(|_| "exit")?.is_none() {
        if Instant::now() >= deadline {
            return Err("exit timeout");
        }
        thread::sleep(Duration::from_millis(10));
    }
    drop(pair.master);
    while !drain.is_finished() {
        if Instant::now() >= deadline {
            return Err("drain timeout");
        }
        thread::sleep(Duration::from_millis(10));
    }
    drain.join().map_err(|_| "drain panic")?;
    server.shutdown().map_err(|_| "release")?;
    outcome
}

}
