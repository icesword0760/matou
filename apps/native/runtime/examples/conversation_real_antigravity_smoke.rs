use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

use agent_client_protocol::AcpAgent;
use matou_native_runtime::conversation::{
    Adapter, AdapterError, ApprovalDecision, ApprovalOptionKind, ConversationEvent, MessageRole,
    ProviderId, RequestOutcome, SendInput, SendIntent, StartSpec, ToolStatus, TurnEndReason,
    antigravity::AntigravityAdapter,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

type Check<T> = Result<T, &'static str>;

const ALLOW_FILE: &str = "agy-smoke-allow.txt";
const DENY_FILE: &str = "agy-smoke-deny.txt";
const FIRST_REPLY: &str = "冒烟成功";
const TURN_TIMEOUT: Duration = Duration::from_secs(180);
const LAUNCH: &str = r#"
probe=$1
wire=$2
shift 2
exec 3<&0
exec "$@" < <("$probe" --relay to_agent "$wire" <&3) 3<&- \
    > >("$probe" --relay from_agent "$wire") \
    2> >("$probe" --relay stderr "$wire")
"#;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 3 && args[0] == "--relay" {
        let ok = args[1]
            .to_str()
            .filter(|direction| matches!(*direction, "to_agent" | "from_agent" | "stderr"))
            .is_some_and(|direction| relay(direction, Path::new(&args[2])).is_ok());
        return if ok {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let result = if args.len() == 1 && args[0] == "--live" {
        run()
    } else {
        Err("explicit --live required; this example uses real model quota")
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => {
            println!("smoke failed: {reason}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Check<()> {
    preflight()?;
    let output = Command::new("mktemp")
        .args(["-d", "/tmp/matou-agy-smoke.XXXXXXXX"])
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "could not run mktemp")?;
    if !output.status.success() {
        return Err("mktemp failed");
    }
    let path = std::str::from_utf8(&output.stdout).map_err(|_| "invalid temporary directory")?;
    let directory = Scratch(PathBuf::from(path.trim_end()));
    let wire = directory.0.join("wire-summary.jsonl");
    File::create(&wire).map_err(|_| "could not create sanitized wire log")?;
    let result = smoke(&directory.0, &wire);
    std::thread::sleep(Duration::from_millis(200));
    let summary = fs::read_to_string(&wire).map_err(|_| "could not read sanitized wire log");
    if let Ok(summary) = &summary {
        print!("{summary}");
    }
    fs::remove_dir_all(&directory.0).map_err(|_| "temporary directory cleanup failed")?;
    println!("temporary directory removed");
    summary?;
    result
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn preflight() -> Check<()> {
    let output = Command::new("agy")
        .arg("--version")
        .output()
        .map_err(|_| "agy executable not found")?;
    if !output.status.success() {
        return Err("agy --version failed");
    }
    let version = String::from_utf8_lossy(&output.stdout);
    let version = version.lines().next().unwrap_or("unknown");
    if version.trim() != "1.5.26" {
        return Err("expected agy 1.5.26");
    }
    println!("agy_version=1.5.26");
    Ok(())
}

fn smoke(root: &Path, wire: &Path) -> Check<()> {
    let cwd = root.join("work");
    fs::create_dir(&cwd).map_err(|_| "could not create isolated working directory")?;
    let spec = StartSpec {
        provider: ProviderId::Antigravity,
        card_id: "manual-real-antigravity-smoke".into(),
        generation: 1,
        cwd: cwd.clone(),
    };
    let probe = env::current_exe().map_err(|_| "cannot locate probe executable")?;
    let agent = AcpAgent::from_args([
        "/bin/bash",
        "-c",
        LAUNCH,
        "matou-agy-smoke",
        probe.to_string_lossy().as_ref(),
        wire.to_string_lossy().as_ref(),
        "agy",
        "acp",
        "--cli_log_file",
        root.join("agy-cli.log").to_string_lossy().as_ref(),
        "--log-file",
        root.join("agy-acp.log").to_string_lossy().as_ref(),
    ])
    .map_err(|_| "could not construct agy acp launch")?;
    let mut adapter =
        AntigravityAdapter::new(agent, spec.clone()).with_startup_timeout(Duration::from_secs(30));

    let init_started = Instant::now();
    let id = adapter.start(spec.clone()).map_err(log_adapter_error)?;
    let id_tag = tag(&id);
    ready(&mut adapter, &id, 1, init_started)?;
    println!("session_new=true session_id_tag={id_tag}");
    println!("capabilities=see_wire_summary");

    let message = turn(
        &mut adapter,
        &id,
        "message",
        "请只回复：冒烟成功",
        None,
        Some(FIRST_REPLY),
    )?;
    if message.first_delta.is_none() || message.reply.trim() != FIRST_REPLY {
        return Err("initial message text or streaming evidence missing");
    }
    println!("message expected_text=true");

    let allow = cwd.join(ALLOW_FILE);
    let deny = cwd.join(DENY_FILE);
    require_absent(&allow)?;
    require_absent(&deny)?;
    let allow_turn = turn(
        &mut adapter,
        &id,
        "allow",
        &format!(
            "请只使用终端命令，在当前工作目录创建文件 {ALLOW_FILE}。文件内容必须是两个字节 ok 且没有换行。工具返回后直接结束，不要再调用工具。"
        ),
        Some((&allow, true)),
        None,
    )?;
    let allow_exists = fs::symlink_metadata(&allow).is_ok_and(|metadata| metadata.is_file());
    let allow_content_ok = allow_exists && fs::read(&allow).ok().as_deref() == Some(b"ok");
    println!(
        "allow approval_triggered={} file={} regular_file={} content_ok={allow_content_ok}",
        allow_turn.approval_seen, ALLOW_FILE, allow_exists
    );
    if !allow_turn.approval_seen || !allow_content_ok {
        return Err("allowed file is absent, malformed, or no permission request appeared");
    }

    let deny_turn = turn(
        &mut adapter,
        &id,
        "deny",
        &format!(
            "请只使用终端命令，在当前工作目录创建文件 {DENY_FILE}。文件内容必须是两个字节 ok 且没有换行。如果我拒绝权限，直接结束，不要重试或改用其它工具。"
        ),
        Some((&deny, false)),
        None,
    )?;
    let deny_absent = require_absent(&deny);
    println!(
        "deny approval_triggered={} file={} absent={}",
        deny_turn.approval_seen,
        DENY_FILE,
        deny_absent.is_ok()
    );
    if !deny_turn.approval_seen {
        return Err("no permission request appeared for deny turn");
    }
    deny_absent?;

    let stop_started = Instant::now();
    let stop_receipt = adapter
        .send(SendInput {
            text: "请持续输出从 1 到 100000 的数字，每个数字单独一行，直到我取消。不要提前结束。"
                .into(),
            attachments: vec![],
            intent: SendIntent::NewTurn,
        })
        .map_err(log_adapter_error)?;
    if !stop_receipt.accepted {
        return Err("cancel turn was not accepted");
    }
    adapter.interrupt().map_err(log_adapter_error)?;
    let stop_events = drain_until_turn_end(&mut adapter, &id, TURN_TIMEOUT)?;
    if !stop_events.iter().any(|event| {
        matches!(
            event,
            ConversationEvent::TurnEnded {
                reason: TurnEndReason::Interrupted,
                ..
            }
        )
    }) {
        return Err("session/cancel did not produce an interrupted terminal event");
    }
    println!(
        "cancel terminal=interrupted elapsed_ms={}",
        stop_started.elapsed().as_millis()
    );
    adapter.shutdown().map_err(log_adapter_error)?;
    println!("process_stopped=true");

    let resumed_at = Instant::now();
    let resumed = adapter.resume(id.clone()).map_err(log_adapter_error)?;
    if resumed != id {
        return Err("resume returned a different session ID");
    }
    ready(&mut adapter, &id, 2, resumed_at)?;
    println!("resume same_session=true session_id_tag={id_tag}");
    let confirmation = turn(
        &mut adapter,
        &id,
        "resume",
        "不要使用工具。请根据之前的对话准确回答，只输出四行：允许创建=文件名，拒绝创建=文件名，确定未创建=文件名，第一轮回复=原文。每一项单独一行，不要加标点。",
        None,
        None,
    )?;
    let expected = format!(
        "允许创建={ALLOW_FILE}\n拒绝创建={DENY_FILE}\n确定未创建={DENY_FILE}\n第一轮回复={FIRST_REPLY}"
    );
    if confirmation.reply.trim() != expected {
        return Err("resumed reply did not confirm allow, deny and original reply");
    }
    require_absent(&deny)?;
    println!("resume context=preserved first_reply_matched=true");
    adapter.shutdown().map_err(log_adapter_error)
}

struct TurnResult {
    reply: String,
    first_delta: Option<Duration>,
    approval_seen: bool,
}

fn turn(
    adapter: &mut AntigravityAdapter,
    session_id: &str,
    stage: &str,
    prompt: &str,
    action: Option<(&Path, bool)>,
    expected_reply: Option<&str>,
) -> Check<TurnResult> {
    let started = Instant::now();
    println!("stage={stage}");
    let receipt = adapter
        .send(SendInput {
            text: prompt.into(),
            attachments: vec![],
            intent: SendIntent::NewTurn,
        })
        .map_err(log_adapter_error)?;
    if !receipt.accepted {
        return Err("model input was not accepted");
    }
    let mut result = TurnResult {
        reply: String::new(),
        first_delta: None,
        approval_seen: false,
    };
    let mut approval_id = None;
    let mut approval_confirmed = false;
    let mut tool_status = None;
    while started.elapsed() < TURN_TIMEOUT {
        for item in adapter
            .poll(Duration::from_millis(100))
            .map_err(log_adapter_error)?
        {
            if item.meta.session_id != session_id {
                return Err("adapter event belongs to a different session");
            }
            match item.event {
                ConversationEvent::MessageDelta { text, .. }
                    if !text.is_empty() && result.first_delta.is_none() =>
                {
                    result.first_delta = Some(started.elapsed());
                    println!(
                        "stage={stage} event=MessageDelta first_ms={}",
                        started.elapsed().as_millis()
                    );
                }
                ConversationEvent::MessageDone {
                    role: MessageRole::Assistant,
                    text,
                    ..
                } if !text.trim().is_empty() => {
                    if !result.reply.is_empty() {
                        result.reply.push('\n');
                    }
                    result.reply.push_str(&text);
                }
                ConversationEvent::ApprovalRequested {
                    request_id,
                    tool,
                    input,
                    options,
                    ..
                } => {
                    let Some((path, allow)) = action.filter(|_| approval_id.is_none()) else {
                        return Err("unexpected or repeated permission request");
                    };
                    let input_text = input.to_string();
                    if !input_text.contains(ALLOW_FILE) && !input_text.contains(DENY_FILE) {
                        return Err("permission request did not target the smoke file");
                    }
                    require_absent(path)?;
                    let kind = if allow {
                        ApprovalOptionKind::Allow
                    } else {
                        ApprovalOptionKind::Deny
                    };
                    let option_id = options
                        .into_iter()
                        .find(|option| option.kind == kind)
                        .ok_or("permission option missing")?
                        .id;
                    let decision = if allow {
                        ApprovalDecision::Allow {
                            option_id,
                            updated_input: None,
                        }
                    } else {
                        ApprovalDecision::Deny {
                            option_id: Some(option_id),
                            message: Some("用户拒绝此文件创建，请直接结束且不要重试。".into()),
                        }
                    };
                    match adapter.answer_approval(&item.meta, &request_id, decision) {
                        Ok(()) => approval_confirmed = true,
                        Err(error) if error.code == "delivery_unknown" => {}
                        Err(error) => return Err(log_adapter_error(error)),
                    }
                    result.approval_seen = true;
                    approval_id = Some(request_id.clone());
                    println!(
                        "stage={stage} event=ApprovalRequested tool={} request_tag={} answer={kind:?}",
                        safe_label(&tool).unwrap_or("<redacted>"),
                        tag(&request_id)
                    );
                }
                ConversationEvent::QuestionRequested { request_id, .. } => {
                    println!(
                        "stage={stage} event=QuestionRequested request_tag={} actual_interaction=form",
                        tag(&request_id)
                    );
                    return Err("ACP emitted a form instead of a permission request");
                }
                ConversationEvent::ToolEnded { status, .. } => {
                    tool_status = Some(status);
                }
                ConversationEvent::RequestResolved {
                    request_id,
                    outcome,
                } if approval_id.as_deref() == Some(&request_id) => {
                    approval_confirmed = outcome == RequestOutcome::Answered;
                    println!("stage={stage} event=RequestResolved outcome={outcome:?}");
                }
                ConversationEvent::Error { code, .. } => {
                    println!(
                        "stage={stage} event=Error code={} class={}",
                        safe_label(&code).unwrap_or("<redacted>"),
                        classify_failure(&code)
                    );
                    return Err("adapter reported an error");
                }
                ConversationEvent::TurnEnded { reason, .. } => {
                    println!(
                        "stage={stage} event=TurnEnded reason={reason:?} elapsed_ms={}",
                        started.elapsed().as_millis()
                    );
                    if reason != TurnEndReason::Completed {
                        return Err("model turn did not complete");
                    }
                    if let Some((_, allow)) = action {
                        if !result.approval_seen || !approval_confirmed {
                            return Err("adapter did not confirm the permission result");
                        }
                        let status_ok = if allow {
                            tool_status == Some(ToolStatus::Succeeded)
                        } else {
                            matches!(
                                tool_status,
                                Some(ToolStatus::Cancelled | ToolStatus::Failed)
                            )
                        };
                        if !status_ok {
                            return Err("tool ended with an unexpected status");
                        }
                    }
                    if let Some(expected) = expected_reply
                        && result.reply.trim() != expected
                    {
                        return Err("model reply differed from requested exact text");
                    }
                    return Ok(result);
                }
                _ => {}
            }
        }
    }
    Err("timed out waiting for turn completion")
}

fn drain_until_turn_end(
    adapter: &mut AntigravityAdapter,
    session_id: &str,
    timeout: Duration,
) -> Check<Vec<ConversationEvent>> {
    let started = Instant::now();
    let mut events = Vec::new();
    while started.elapsed() < timeout {
        for item in adapter
            .poll(Duration::from_millis(100))
            .map_err(log_adapter_error)?
        {
            if item.meta.session_id != session_id {
                return Err("adapter event belongs to a different session");
            }
            let terminal = matches!(item.event, ConversationEvent::TurnEnded { .. });
            events.push(item.event);
            if terminal {
                return Ok(events);
            }
        }
    }
    Err("timed out waiting for interrupted turn")
}

fn ready(
    adapter: &mut AntigravityAdapter,
    id: &str,
    generation: u64,
    started: Instant,
) -> Check<()> {
    let events = adapter
        .poll(Duration::from_secs(2))
        .map_err(log_adapter_error)?;
    if events.iter().any(|item| {
        item.event == ConversationEvent::Ready
            && item.meta.session_id == id
            && item.meta.generation == generation
    }) {
        println!(
            "event=Ready generation={generation} elapsed_ms={}",
            started.elapsed().as_millis()
        );
        Ok(())
    } else {
        Err("no matching Ready event")
    }
}

fn require_absent(path: &Path) -> Check<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err("target already exists or absence could not be checked"),
    }
}

fn log_adapter_error(error: AdapterError) -> &'static str {
    println!(
        "adapter_error code={} class={}",
        safe_label(&error.code).unwrap_or("<redacted>"),
        classify_failure(&format!("{} {}", error.code, error.message))
    );
    "adapter operation failed"
}

fn classify_failure(value: &str) -> &'static str {
    let value = value.to_ascii_lowercase();
    if value.contains("403") || value.contains("forbidden") {
        "forbidden"
    } else if value.contains("quota") || value.contains("usage") || value.contains("rate") {
        "quota_or_rate_limit"
    } else if value.contains("auth") || value.contains("login") || value.contains("credential") {
        "authentication"
    } else {
        "other"
    }
}

fn safe_label(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte)))
    .then_some(value)
}

fn tag(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn relay(direction: &str, wire: &Path) -> io::Result<()> {
    let mut log = OpenOptions::new().append(true).open(wire)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        let record = if direction == "stderr" {
            json!({"direction": "stderr", "class": classify_failure(&String::from_utf8_lossy(&line))})
        } else {
            summarize_json_line(&String::from_utf8_lossy(&line), direction)
        };
        writeln!(log, "{record}")?;
        if direction != "stderr" {
            output.write_all(&line)?;
            output.flush()?;
        }
        line.clear();
    }
    Ok(())
}

fn summarize_json_line(line: &str, direction: &str) -> Value {
    let Some(value) = serde_json::from_str::<Value>(line).ok() else {
        return json!({
            "direction": direction,
            "malformed_json": true,
        });
    };
    let mut out = json!({
        "direction": direction,
        "type": if value.get("method").is_some() {
            if value.get("id").is_some() { "request" } else { "notification" }
        } else {
            "response"
        },
    });
    for key in [
        "method",
        "protocolVersion",
        "sessionUpdate",
        "stopReason",
        "loadSession",
        "agentCapabilities",
        "sessionCapabilities",
        "permissionOptionId",
        "kind",
        "status",
        "title",
    ] {
        if let Some(found) = find_safe_field(&value, key) {
            out[key] = found;
        }
    }
    for key in ["id", "sessionId", "toolCallId", "turnId", "messageId"] {
        if let Some(found) = find_string_field(&value, key) {
            out[format!("{key}Tag")] = json!(tag(&found));
        }
    }
    out
}

fn find_safe_field(value: &Value, key: &str) -> Option<Value> {
    match value {
        Value::Object(fields) => {
            if let Some(found) = fields.get(key) {
                return match found {
                    Value::Bool(_) | Value::Number(_) => Some(found.clone()),
                    Value::String(text) if safe_label(text).is_some() => Some(json!(text)),
                    Value::Object(_) => Some(json!({"object": true})),
                    Value::Array(_) => Some(json!({"array": true})),
                    _ => None,
                };
            }
            fields
                .values()
                .find_map(|field| find_safe_field(field, key))
        }
        Value::Array(values) => values.iter().find_map(|field| find_safe_field(field, key)),
        _ => None,
    }
}

fn find_string_field(value: &Value, key: &str) -> Option<String> {
    match value {
        Value::Object(fields) => {
            if let Some(Value::String(found)) = fields.get(key) {
                return Some(found.clone());
            }
            fields
                .values()
                .find_map(|field| find_string_field(field, key))
        }
        Value::Array(values) => values
            .iter()
            .find_map(|field| find_string_field(field, key)),
        _ => None,
    }
}
