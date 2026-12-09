use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    net::{IpAddr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, AdapterError, ApprovalDecision, ApprovalOptionKind, ConversationEvent, MessageRole,
    ProviderId, RequestOutcome, SendInput, SendIntent, StartSpec, ToolStatus, TurnEndReason,
    claude::{ClaudeAdapter, ClaudeLaunch},
};
use serde_json::{Value, json};
use url::{Host, Url};
use uuid::Uuid;

type Check<T> = Result<T, &'static str>;

const ALLOW_FILE: &str = "smoke-allow.txt";
const DENY_FILE: &str = "smoke-deny.txt";
const FIRST_REPLY: &str = "冒烟成功";
const TURN_TIMEOUT: Duration = Duration::from_secs(45);

// The adapter owns the actual CLI PID after exec. The relays forward frames
// unchanged and write only selected metadata, including on startup failure.
const LAUNCH: &str = r#"
probe=$1
wire=$2
shift 2
exec 3<&0
exec claude "$@" < <("$probe" --relay to_cli "$wire" <&3) 3<&- \
    > >("$probe" --relay from_cli "$wire") \
    2> >("$probe" --relay stderr "$wire")
"#;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 3 && args[0] == "--relay" {
        let relay_result = args[1]
            .to_str()
            .filter(|direction| matches!(*direction, "to_cli" | "from_cli" | "stderr"))
            .is_some_and(|direction| relay(direction, Path::new(&args[2])).is_ok());
        return if relay_result {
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

fn preflight() -> Check<()> {
    let base = env::var("ANTHROPIC_BASE_URL").map_err(|_| "missing ANTHROPIC_BASE_URL")?;
    let url = Url::parse(&base).map_err(|_| "invalid router URL")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid local router URL");
    }
    let host = match url.host() {
        Some(Host::Ipv4(ip)) if ip.is_loopback() => IpAddr::V4(ip),
        Some(Host::Ipv6(ip)) if ip.is_loopback() => IpAddr::V6(ip),
        Some(Host::Domain("localhost")) => IpAddr::from([127, 0, 0, 1]),
        _ => return Err("router must be on loopback"),
    };
    let port = url.port_or_known_default().ok_or("missing router port")?;
    if !["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]
        .into_iter()
        .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
    {
        return Err("router credential missing");
    }
    for name in [
        "CLAUDE_CODE_OAUTH_TOKEN",
        "CLAUDE_CODE_USE_BEDROCK",
        "CLAUDE_CODE_USE_VERTEX",
        "CLAUDE_CODE_USE_FOUNDRY",
    ] {
        if env::var_os(name).is_some_and(|value| !value.is_empty() && value != "0") {
            return Err("conflicting Claude authentication or provider override");
        }
    }
    if !env::var("ANTHROPIC_DEFAULT_OPUS_MODEL_NAME")
        .is_ok_and(|name| name.to_ascii_lowercase().contains("deepseek"))
        || !env::var("ANTHROPIC_DEFAULT_OPUS_MODEL").is_ok_and(|model| !model.is_empty())
    {
        return Err("Opus route was not identified as the existing DeepSeek assignment");
    }
    let start = Instant::now();
    TcpStream::connect_timeout(&SocketAddr::new(host, port), Duration::from_secs(3))
        .map_err(|_| "local router TCP connection failed")?;
    println!(
        "router loopback {host}:{port} reachable elapsed_ms={}",
        start.elapsed().as_millis()
    );
    Ok(())
}

fn run() -> Check<()> {
    preflight()?;
    let output = Command::new("mktemp")
        .args(["-d", "/tmp/matou-claude-smoke.XXXXXXXX"])
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "could not run mktemp")?;
    if !output.status.success() {
        return Err("mktemp failed");
    }
    let path = std::str::from_utf8(&output.stdout).map_err(|_| "invalid temporary directory")?;
    let directory = Scratch(PathBuf::from(path.trim_end()));
    let wire = directory.0.join("wire.jsonl");
    File::create(&wire).map_err(|_| "could not create sanitized wire log")?;
    let result = smoke(&directory.0, &wire);
    // A bounded wait lets the stdout/stderr relays flush any final lines after
    // the adapter has reaped the CLI. They log before forwarding each frame.
    std::thread::sleep(Duration::from_millis(150));
    let summary = fs::read_to_string(&wire).map_err(|_| "could not read the sanitized wire log");
    let cleanup =
        fs::remove_dir_all(&directory.0).map_err(|_| "temporary directory cleanup failed");
    if let Ok(summary) = &summary {
        print!("{summary}");
    }
    cleanup?;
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

fn smoke(root: &Path, wire: &Path) -> Check<()> {
    let cwd = root.join("work");
    let config = root.join("config");
    fs::create_dir(&cwd).map_err(|_| "could not create isolated working directory")?;
    fs::create_dir(&config).map_err(|_| "could not create isolated Claude config directory")?;
    let spec = StartSpec {
        provider: ProviderId::Claude,
        card_id: "manual-real-claude-smoke".into(),
        generation: 1,
        cwd,
    };
    let launch = ClaudeLaunch {
        executable: "/bin/bash".into(),
        args: [
            "-c".into(),
            LAUNCH.into(),
            "matou-claude-smoke".into(),
            env::current_exe()
                .map_err(|_| "cannot locate probe executable")?
                .into_os_string(),
            wire.as_os_str().into(),
            "--setting-sources".into(),
            "".into(),
            "--strict-mcp-config".into(),
            "--mcp-config".into(),
            r#"{"mcpServers":{}}"#.into(),
            "--disable-slash-commands".into(),
            "--permission-mode".into(),
            "manual".into(),
            "--model".into(),
            "opus".into(),
            "--tools".into(),
            "Write".into(),
            "--max-budget-usd".into(),
            "0.20".into(),
        ]
        .into(),
        env: [
            ("CLAUDE_CONFIG_DIR".into(), config.into_os_string()),
            ("CLAUDE_CODE_MAX_RETRIES".into(), "0".into()),
            (
                "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".into(),
                "1".into(),
            ),
        ]
        .into(),
        inherit_env: true,
    };
    let mut adapter = ClaudeAdapter::new(launch, spec.clone())
        .with_timeouts(Duration::from_secs(15), Duration::from_secs(2));

    let init_started = Instant::now();
    let id = adapter.start(spec.clone()).map_err(log_adapter_error)?;
    ready(&mut adapter, &id, 1, init_started)?;
    let message = turn(&mut adapter, &id, "message", "请只回复：冒烟成功", None)?;
    if message.first_delta.is_none() || message.reply.trim() != FIRST_REPLY {
        return Err("initial message text or streaming evidence missing");
    }
    println!("message expected_text=true");

    let allow = spec.cwd.join(ALLOW_FILE);
    let deny = spec.cwd.join(DENY_FILE);
    require_absent(&allow)?;
    require_absent(&deny)?;
    let allow_turn = turn(
        &mut adapter,
        &id,
        "allow",
        &format!(
            "只调用一次 Write，把文件 {} 写成两个字节 ok（没有换行）。工具返回后直接结束，不要再调用工具。",
            allow.display()
        ),
        Some((&allow, true)),
    );
    let allow_exists = fs::symlink_metadata(&allow).is_ok_and(|metadata| metadata.is_file());
    let allow_content_ok = allow_exists && fs::read(&allow).ok().as_deref() == Some(b"ok");
    println!("allow file={ALLOW_FILE} regular_file={allow_exists} content_ok={allow_content_ok}");
    allow_turn?;
    if !allow_content_ok {
        return Err("allowed file is absent or contains different bytes");
    }
    let deny_turn = turn(
        &mut adapter,
        &id,
        "deny",
        &format!(
            "只调用一次 Write，把文件 {} 写成两个字节 ok（没有换行）。如果我拒绝，直接结束，不要重试或改用其它工具。",
            deny.display()
        ),
        Some((&deny, false)),
    );
    let deny_absent = require_absent(&deny);
    println!("deny file={DENY_FILE} absent={}", deny_absent.is_ok());
    deny_turn?;
    deny_absent?;

    let stop_started = Instant::now();
    let interrupt = adapter.interrupt();
    adapter.shutdown().map_err(log_adapter_error)?;
    println!(
        "adapter shutdown=completed elapsed_ms={}",
        stop_started.elapsed().as_millis()
    );
    interrupt.map_err(log_adapter_error)?;

    let resumed_at = Instant::now();
    let resumed = adapter.resume(id.clone()).map_err(log_adapter_error)?;
    if resumed != id {
        return Err("resume returned a different session ID");
    }
    ready(&mut adapter, &id, 2, resumed_at)?;
    println!("resume same_session=true");
    let confirmation = turn(
        &mut adapter,
        &id,
        "resume",
        "不要使用工具。请根据之前的对话准确回答，只输出四行：允许创建=文件名，拒绝创建=文件名，确定未创建=文件名，第一轮回复=原文。每一项单独一行，不要加标点。",
        None,
    )?;
    let expected = format!(
        "允许创建={ALLOW_FILE}\n拒绝创建={DENY_FILE}\n确定未创建={DENY_FILE}\n第一轮回复={FIRST_REPLY}"
    );
    if confirmation.reply.trim() != expected {
        return Err("resumed reply did not confirm allow, deny and original reply");
    }
    require_absent(&deny)?;
    println!(
        "resume allowed_created={ALLOW_FILE} denied_not_created={DENY_FILE} first_reply_matched=true"
    );
    adapter.shutdown().map_err(log_adapter_error)
}

fn ready(adapter: &mut ClaudeAdapter, id: &str, generation: u64, started: Instant) -> Check<()> {
    let events = adapter.poll(Duration::ZERO).map_err(log_adapter_error)?;
    if events.iter().any(|item| {
        item.event == ConversationEvent::Ready
            && item.meta.session_id == id
            && item.meta.generation == generation
    }) {
        println!(
            "event=Ready session_id={id} generation={generation} elapsed_ms={}",
            started.elapsed().as_millis()
        );
        Ok(())
    } else {
        Err("no matching Ready event")
    }
}

struct Turn {
    reply: String,
    first_delta: Option<Duration>,
}

fn turn(
    adapter: &mut ClaudeAdapter,
    id: &str,
    stage: &str,
    prompt: &str,
    action: Option<(&Path, bool)>,
) -> Check<Turn> {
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
    let mut turn = Turn {
        reply: String::new(),
        first_delta: None,
    };
    let mut approval_id = None;
    let mut confirmed = false;
    let mut tool_status = None;
    while started.elapsed() < TURN_TIMEOUT {
        for item in adapter
            .poll(Duration::from_millis(50))
            .map_err(log_adapter_error)?
        {
            if item.meta.session_id != id {
                return Err("adapter event belongs to a different session");
            }
            match item.event {
                ConversationEvent::MessageDelta { text, .. }
                    if !text.is_empty() && turn.first_delta.is_none() =>
                {
                    let elapsed = started.elapsed();
                    println!(
                        "stage={stage} event=MessageDelta first_ms={}",
                        elapsed.as_millis()
                    );
                    turn.first_delta = Some(elapsed);
                }
                ConversationEvent::MessageDone {
                    role: MessageRole::Assistant,
                    text,
                    ..
                } if !text.trim().is_empty() => {
                    println!(
                        "stage={stage} event=MessageDone elapsed_ms={}",
                        started.elapsed().as_millis()
                    );
                    if !turn.reply.is_empty() {
                        turn.reply.push('\n');
                    }
                    turn.reply.push_str(&text);
                }
                ConversationEvent::ApprovalRequested {
                    request_id,
                    tool,
                    input,
                    options,
                    ..
                } => {
                    println!(
                        "stage={stage} event=ApprovalRequested request_id={} tool={} elapsed_ms={}",
                        safe_id(&request_id).unwrap_or("<redacted>"),
                        safe_label(&tool).unwrap_or("<redacted>"),
                        started.elapsed().as_millis()
                    );
                    let (path, allow) = action
                        .filter(|_| approval_id.is_none())
                        .ok_or("unexpected approval request")?;
                    let Some(input_path) = input["file_path"].as_str().map(Path::new) else {
                        return Err("Write request had no file_path");
                    };
                    if tool != "Write"
                        || (input_path != path && Some(input_path.as_os_str()) != path.file_name())
                        || input["content"] != "ok"
                    {
                        return Err("approval did not target only the expected file and bytes");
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
                        .ok_or("approval option missing")?
                        .id;
                    let decision = if allow {
                        ApprovalDecision::Allow {
                            option_id,
                            updated_input: None,
                        }
                    } else {
                        ApprovalDecision::Deny {
                            option_id: Some(option_id),
                            message: Some("User denied this write; do not retry.".into()),
                        }
                    };
                    match adapter.answer_approval(&item.meta, &request_id, decision) {
                        Ok(()) => {}
                        Err(error)
                            if error.code == "delivery_unknown"
                                && error.message == "Claude has not confirmed the answer" =>
                        {
                            // The frame was written. Wait for the correlated tool result.
                        }
                        Err(error) => return Err(log_adapter_error(error)),
                    }
                    approval_id = Some(request_id);
                    println!("stage={stage} approval_answer={kind:?}");
                }
                ConversationEvent::ToolEnded { status, .. } => {
                    tool_status = Some(status);
                    println!("stage={stage} event=ToolEnded status={status:?}");
                }
                ConversationEvent::RequestResolved {
                    request_id,
                    outcome,
                } => {
                    if approval_id.as_deref() == Some(&request_id)
                        && outcome == RequestOutcome::Answered
                    {
                        confirmed = true;
                    }
                    println!(
                        "stage={stage} event=RequestResolved request_id={} outcome={outcome:?}",
                        safe_id(&request_id).unwrap_or("<redacted>")
                    );
                }
                ConversationEvent::QuestionRequested { .. } => {
                    return Err("unexpected AskUserQuestion");
                }
                ConversationEvent::Error { code, .. } => {
                    println!(
                        "stage={stage} event=Error code={}",
                        safe_label(&code).unwrap_or("<redacted>")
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
                        if approval_id.is_none() {
                            return Err("model did not produce the expected permission request");
                        }
                        let expected = if allow {
                            ToolStatus::Succeeded
                        } else {
                            ToolStatus::Failed
                        };
                        if tool_status != Some(expected) || !confirmed {
                            return Err("adapter did not confirm the expected permission result");
                        }
                    }
                    return Ok(turn);
                }
                _ => {}
            }
        }
    }
    Err("timed out waiting for turn completion")
}

fn require_absent(path: &Path) -> Check<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err("target already exists or absence could not be checked"),
    }
}

fn log_adapter_error(error: AdapterError) -> &'static str {
    println!(
        "adapter_error code={}",
        safe_label(&error.code).unwrap_or("<redacted>")
    );
    "adapter operation failed"
}

fn safe_label(value: &str) -> Option<&str> {
    let credential = ["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .any(|secret| !secret.is_empty() && value.contains(&secret));
    (!credential
        && !value.is_empty()
        && value.len() <= 96
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._:-".contains(&c)))
    .then_some(value)
}

fn safe_id(id: &str) -> Option<&str> {
    if Uuid::parse_str(id).is_ok()
        || id.strip_prefix("req_").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
    {
        safe_label(id)
    } else {
        None
    }
}

fn relay(direction: &str, wire: &Path) -> io::Result<()> {
    let mut log = OpenOptions::new().append(true).open(wire)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        let frame = if direction == "stderr" {
            let class = diagnostic_class(&String::from_utf8_lossy(&line));
            json!({"diagnostic": class})
        } else if let Ok(value) = serde_json::from_slice::<Value>(&line) {
            summarize(&value)
        } else {
            json!({"malformed_frame": true})
        };
        let record = json!({"direction": direction, "wire": frame});
        log.write_all(format!("{record}\n").as_bytes())?;
        if direction != "stderr" {
            output.write_all(&line)?;
            output.flush()?;
        }
        line.clear();
    }
    Ok(())
}

fn summarize(value: &Value) -> Value {
    fn label(value: &Value) -> Option<&str> {
        value.as_str().and_then(safe_label)
    }
    let mut out = json!({"type": label(&value["type"])});
    for key in ["subtype", "state", "model"] {
        if let Some(value) = label(&value[key]) {
            out[key] = json!(value);
        }
    }
    if let Some(id) = value["session_id"].as_str().and_then(safe_id) {
        out["session_id"] = json!(id);
    }
    for (container, key) in [("request", "request_id"), ("response", "request_id")] {
        let nested = &value[container];
        if let Some(subtype) = label(&nested["subtype"]) {
            out[container] = json!({"subtype": subtype});
            if let Some(id) = nested[key].as_str().and_then(safe_id) {
                out[container][key] = json!(id);
            }
        }
    }
    if let Some(id) = value["request_id"].as_str().and_then(safe_id) {
        out["request_id"] = json!(id);
    }
    match value["type"].as_str() {
        Some("system") if value["subtype"] == "init" => {
            out["capabilities_present"] = json!(value["capabilities"].is_array());
        }
        Some("control_request") if value["request"]["subtype"] == "can_use_tool" => {
            out["tool_name"] = json!(label(&value["request"]["tool_name"]));
            out["input_object"] = json!(value["request"]["input"].is_object());
            out["tool_use_id_present"] = json!(value["request"]["tool_use_id"].is_string());
            out["permission_suggestions_present"] =
                json!(value["request"]["permission_suggestions"].is_array());
        }
        Some("control_response") => {
            let response = &value["response"]["response"];
            out["command_catalog_present"] = json!(response["commands"].is_array());
            if let Some(behavior) = label(&response["behavior"]) {
                out["behavior"] = json!(behavior);
                out["updated_input_present"] = json!(response["updatedInput"].is_object());
            }
        }
        Some("stream_event") => {
            out["event_type"] = json!(label(&value["event"]["type"]));
            if let Some(model) = label(&value["event"]["message"]["model"]) {
                out["model"] = json!(model);
            }
        }
        Some("assistant") => {
            out["model"] = json!(label(&value["message"]["model"]));
            if let Some(error) = label(&value["error"]) {
                out["error"] = json!(error);
            }
        }
        Some("user") => {
            if let Some(blocks) = value["message"]["content"].as_array() {
                let tool_results: Vec<_> = blocks
                    .iter()
                    .filter(|block| block["type"] == "tool_result")
                    .map(|block| json!({"type": "tool_result", "is_error": block["is_error"].as_bool()}))
                    .collect();
                if !tool_results.is_empty() {
                    out["tool_results"] = json!(tool_results);
                }
            }
        }
        Some("result") => {
            out["is_error"] = json!(value["is_error"].as_bool());
            out["num_turns"] = json!(value["num_turns"].as_u64());
            if let Some(errors) = value["errors"].as_array() {
                out["error_classes"] = json!(
                    errors
                        .iter()
                        .filter_map(Value::as_str)
                        .map(diagnostic_class)
                        .collect::<Vec<_>>()
                );
            }
        }
        _ => {}
    }
    out
}

fn diagnostic_class(raw: &str) -> &'static str {
    let text = raw.to_ascii_lowercase();
    if [
        "401",
        "403",
        "unauthorized",
        "authentication",
        "invalid api key",
        "not logged in",
    ]
    .iter()
    .any(|marker| text.contains(marker))
    {
        "authentication"
    } else if ["429", "402", "quota", "rate limit", "credit", "budget"]
        .iter()
        .any(|marker| text.contains(marker))
    {
        "quota_or_rate_limit"
    } else if [
        "econn",
        "network",
        "500",
        "502",
        "503",
        "connection",
        "timeout",
    ]
    .iter()
    .any(|marker| text.contains(marker))
    {
        "network_or_provider"
    } else {
        "unclassified"
    }
}
