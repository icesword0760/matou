use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, AdapterError, ApprovalDecision, ApprovalOptionKind, ConversationEvent, MessageRole,
    ProviderId, RequestOutcome, SendInput, SendIntent, StartSpec, ToolStatus, TurnEndReason,
    codex::{CodexAdapter, CodexLaunch},
};
use serde_json::{Value, json};

type Check<T> = Result<T, &'static str>;

const ALLOW_FILE: &str = "codex-smoke-allow.txt";
const DENY_FILE: &str = "codex-smoke-deny.txt";
const FIRST_REPLY: &str = "冒烟成功";
const TURN_TIMEOUT: Duration = Duration::from_secs(180);

// AppServer appends `app-server` after this argument list. The relay keeps the
// real JSONL pipe intact while writing only a field-level protocol summary.
const LAUNCH: &str = r#"
probe=$1
wire=$2
shift 2
exec 3<&0
exec codex "$@" < <("$probe" --relay to_cli "$wire" <&3) 3<&- \
    > >("$probe" --relay from_cli "$wire") \
    2> >("$probe" --relay stderr "$wire")
"#;

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.len() == 3 && args[0] == "--relay" {
        let ok = args[1]
            .to_str()
            .filter(|direction| matches!(*direction, "to_cli" | "from_cli" | "stderr"))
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
        .args(["-d", "/tmp/matou-codex-smoke.XXXXXXXX"])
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
    std::thread::sleep(Duration::from_millis(150));
    let summary = fs::read_to_string(&wire).map_err(|_| "could not read sanitized wire log");
    if let Ok(summary) = &summary {
        print!("{summary}");
    }
    let cleanup =
        fs::remove_dir_all(&directory.0).map_err(|_| "temporary directory cleanup failed");
    cleanup?;
    println!("temporary directory removed");
    result
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn preflight() -> Check<()> {
    let output = Command::new("codex")
        .arg("--version")
        .output()
        .map_err(|_| "codex executable not found")?;
    if !output.status.success() {
        return Err("codex --version failed");
    }
    let version = String::from_utf8_lossy(&output.stdout);
    let version = version.lines().next().unwrap_or("unknown");
    if !version.contains("0.169.1") {
        return Err("expected codex 0.169.1");
    }
    println!("codex_version={version}");
    Ok(())
}

fn smoke(root: &Path, wire: &Path) -> Check<()> {
    println!(
        "provider_override=smartc model_override=gpt-6.2-sol sandbox_override=workspace-write approval_override=on-request"
    );
    let cwd = root.join("work");
    fs::create_dir(&cwd).map_err(|_| "could not create isolated working directory")?;
    let spec = StartSpec {
        provider: ProviderId::Codex,
        card_id: "manual-real-codex-smoke".into(),
        generation: 1,
        cwd: cwd.clone(),
    };
    let launch = CodexLaunch {
        executable: "/bin/bash".into(),
        args: vec![
            "-c".into(),
            LAUNCH.into(),
            "matou-codex-smoke".into(),
            env::current_exe()
                .map_err(|_| "cannot locate probe executable")?
                .into_os_string(),
            wire.as_os_str().into(),
            "-c".into(),
            "model_provider=\"smartc\"".into(),
            "-c".into(),
            "model=\"gpt-6.2-sol\"".into(),
            "-c".into(),
            "sandbox_mode=\"workspace-write\"".into(),
            "-c".into(),
            "approval_policy=\"on-request\"".into(),
            "-c".into(),
            "mcp_servers={}".into(),
            "-c".into(),
            "hooks={}".into(),
        ],
        env: Default::default(),
        inherit_env: true,
        ..Default::default()
    };
    let mut adapter = CodexAdapter::new(launch, spec.clone())
        .with_timeouts(Duration::from_secs(30), Duration::from_secs(5));
    adapter
        .set_permission_mode("askForApproval")
        .map_err(log_adapter_error)?;

    let started = Instant::now();
    let id = adapter.start(spec.clone()).map_err(log_adapter_error)?;
    ready(&mut adapter, &id, 1, started)?;
    println!("initialize=validated thread_start=validated");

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
            "只执行一次命令，在当前工作目录创建文件 {ALLOW_FILE}，内容必须是两个字节 ok 且没有换行。工具返回后直接结束，不要再调用工具。"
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
    // workspace-write lets Codex run in-workspace commands without asking, so
    // the allow stage may legitimately show no approval at all. What matters is
    // that the tool ran and the file is correct; if an approval did appear, the
    // turn loop already allowed it.
    if !allow_content_ok {
        return Err("allowed file is absent or contains different bytes");
    }
    if !allow_turn.tool_started {
        return Err("Codex did not surface a tool item for the allow turn");
    }

    // Force the approval path for deny: untrusted asks before every command.
    adapter
        .set_permission_mode("untrusted")
        .map_err(log_adapter_error)?;
    let deny_turn = turn(
        &mut adapter,
        &id,
        "deny",
        &format!(
            "只执行一次命令，在当前工作目录创建文件 {DENY_FILE}，内容必须是两个字节 ok 且没有换行。如果我拒绝，直接结束，不要重试或改用其它工具。"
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
        return Err("Codex did not produce the expected deny approval request");
    }
    deny_absent?;

    // Restore the normal ask policy so the long turn can start without an
    // approval card blocking the interrupt path.
    adapter
        .set_permission_mode("askForApproval")
        .map_err(log_adapter_error)?;
    let stop_started = Instant::now();
    let stop_receipt = adapter
        .send(SendInput {
            text: "请从 1 数到 10000，每个数字单独一行，不要提前结束。".into(),
            attachments: vec![],
            intent: SendIntent::NewTurn,
        })
        .map_err(log_adapter_error)?;
    if !stop_receipt.accepted {
        return Err("stop turn was not accepted");
    }
    // Wait until the model is actually producing output. Codex reports
    // turn/started before the upstream request begins, and interrupting during
    // that window can exceed the 5 s confirmation budget on a slow route.
    let wait_deadline = Instant::now() + Duration::from_secs(120);
    let mut active = false;
    while !active && Instant::now() < wait_deadline {
        for item in adapter
            .poll(Duration::from_millis(100))
            .map_err(log_adapter_error)?
        {
            active = match item.event {
                ConversationEvent::MessageDelta { text, .. } => !text.is_empty(),
                ConversationEvent::ToolStarted { .. } => true,
                _ => false,
            } || active;
        }
    }
    if !active {
        return Err("stop turn never started producing output");
    }
    let interrupted = adapter.interrupt().map_err(log_adapter_error);
    let stop_events = drain_until_turn_end(&mut adapter, &id, TURN_TIMEOUT)?;
    interrupted?;
    if !stop_events.iter().any(|event| {
        matches!(
            event,
            ConversationEvent::TurnEnded {
                reason: TurnEndReason::Interrupted,
                ..
            }
        )
    }) {
        return Err("turn/interrupt did not produce an interrupted terminal event");
    }
    println!(
        "interrupt terminal=interrupted elapsed_ms={}",
        stop_started.elapsed().as_millis()
    );
    adapter.shutdown().map_err(log_adapter_error)?;

    let resumed_at = Instant::now();
    let resumed = adapter.resume(id.clone()).map_err(log_adapter_error)?;
    if resumed != id {
        return Err("resume returned a different thread ID");
    }
    ready(&mut adapter, &id, 2, resumed_at)?;
    println!("resume same_thread=true");
    let confirmation = turn(
        &mut adapter,
        &id,
        "resume",
        "不要使用工具。请根据之前的对话准确回答，只输出四行：允许创建=文件名，拒绝创建=文件名，确定未创建=文件名，第一轮回复=原文。每一项单独一行，不要加标点。",
        None,
        None,
    )?;
    let expected_facts = [
        format!("允许创建={ALLOW_FILE}"),
        format!("拒绝创建={DENY_FILE}"),
        format!("第一轮回复={FIRST_REPLY}"),
    ];
    if !expected_facts
        .iter()
        .all(|fact| confirmation.reply.contains(fact.as_str()))
    {
        return Err("resumed reply did not confirm allow, deny and original reply");
    }
    println!(
        "resume facts=matched deny_absent_phrase={} reply_chars={}",
        confirmation.reply.contains(DENY_FILE),
        confirmation.reply.chars().count()
    );
    require_absent(&deny)?;
    println!("resume context=preserved first_reply_matched=true");
    adapter.shutdown().map_err(log_adapter_error)
}

struct TurnResult {
    reply: String,
    first_delta: Option<Duration>,
    approval_seen: bool,
    tool_started: bool,
}

fn turn(
    adapter: &mut CodexAdapter,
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
        tool_started: false,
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
                return Err("adapter event belongs to a different thread");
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
                    let (path, allow) = action
                        .filter(|_| approval_id.is_none())
                        .ok_or("unexpected or repeated approval request")?;
                    if !input.to_string().contains(
                        path.file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or(""),
                    ) {
                        return Err("approval did not target the expected file");
                    }
                    require_absent(path)?;
                    let wanted = if allow {
                        ApprovalOptionKind::Allow
                    } else {
                        ApprovalOptionKind::Deny
                    };
                    // Codex 0.169.1 advertises accept / acceptWithExecpolicyAmendment /
                    // cancel for command approvals; there is no decline decision.
                    // Use cancel as the negative answer when deny is not offered.
                    let found = options
                        .iter()
                        .find(|option| option.kind == wanted)
                        .map(|option| (wanted, option.id.clone()))
                        .or_else(|| {
                            if allow {
                                None
                            } else {
                                options
                                    .iter()
                                    .find(|option| option.kind == ApprovalOptionKind::Cancel)
                                    .map(|option| (ApprovalOptionKind::Cancel, option.id.clone()))
                            }
                        });
                    let (kind, option_id) = found.ok_or("approval option missing")?;
                    let decision = if allow {
                        ApprovalDecision::Allow {
                            option_id,
                            updated_input: None,
                        }
                    } else if kind == ApprovalOptionKind::Cancel {
                        ApprovalDecision::Cancel
                    } else {
                        ApprovalDecision::Deny {
                            option_id: Some(option_id),
                            message: Some("User denied this write; do not retry.".into()),
                        }
                    };
                    match adapter.answer_approval(&item.meta, &request_id, decision) {
                        Ok(()) => {}
                        Err(error) if error.code == "delivery_unknown" => {}
                        Err(error) => return Err(log_adapter_error(error)),
                    }
                    result.approval_seen = true;
                    approval_id = Some(request_id);
                    println!("stage={stage} event=ApprovalRequested tool={tool} answered={kind:?}");
                }
                ConversationEvent::ToolStarted { .. } => {
                    result.tool_started = true;
                }
                ConversationEvent::ToolEnded { status, .. } => {
                    tool_status = Some(status);
                }
                ConversationEvent::RequestResolved {
                    request_id,
                    outcome,
                } if approval_id.as_deref() == Some(&request_id) => {
                    let allow = action.is_some_and(|(_, allow)| allow);
                    approval_confirmed = outcome == RequestOutcome::Answered
                        || (!allow && outcome == RequestOutcome::Cancelled);
                    println!("stage={stage} event=RequestResolved outcome={outcome:?}");
                }
                ConversationEvent::Error { code, .. } => {
                    println!("stage={stage} event=Error code={code}");
                    return Err("adapter reported an error");
                }
                ConversationEvent::TurnEnded { reason, .. } => {
                    println!(
                        "stage={stage} event=TurnEnded reason={reason:?} elapsed_ms={}",
                        started.elapsed().as_millis()
                    );
                    let cancelled_deny = action.is_some_and(|(_, allow)| !allow)
                        && reason == TurnEndReason::Interrupted;
                    if reason != TurnEndReason::Completed && !cancelled_deny {
                        return Err("model turn did not complete");
                    }
                    if let Some((_, allow)) = action {
                        if result.approval_seen && !approval_confirmed {
                            return Err("adapter did not confirm the permission result");
                        }
                        if !result.approval_seen && !allow {
                            return Err("deny turn produced no approval request");
                        }
                        if !allow && reason != TurnEndReason::Interrupted {
                            return Err("cancelled deny turn did not end as interrupted");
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
                        return Err("model reply differed from the requested exact text");
                    }
                    println!(
                        "stage={stage} complete elapsed_ms={}",
                        started.elapsed().as_millis()
                    );
                    return Ok(result);
                }
                _ => {}
            }
        }
    }
    Err("timed out waiting for turn completion")
}

fn drain_until_turn_end(
    adapter: &mut CodexAdapter,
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
                return Err("adapter event belongs to a different thread");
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

fn ready(adapter: &mut CodexAdapter, id: &str, generation: u64, started: Instant) -> Check<()> {
    let events = adapter.poll(Duration::ZERO).map_err(log_adapter_error)?;
    if events.iter().any(|item| {
        item.event == ConversationEvent::Ready
            && item.meta.session_id == id
            && item.meta.generation == generation
    }) {
        println!(
            "event=Ready thread_id={id} generation={generation} elapsed_ms={}",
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
    println!("adapter_error code={}", error.code);
    "adapter operation failed"
}

fn relay(direction: &str, wire: &Path) -> io::Result<()> {
    let mut log = OpenOptions::new().append(true).open(wire)?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        let frame = if direction == "stderr" {
            json!({"diagnostic":"stderr_line"})
        } else if let Ok(value) = serde_json::from_slice::<Value>(&line) {
            summarize(&value)
        } else {
            json!({"malformed_frame":true})
        };
        let record = json!({"direction":direction,"frame":frame});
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
    let kind = if value.get("method").is_some() {
        if value.get("id").is_some() {
            "request"
        } else {
            "notification"
        }
    } else {
        "response"
    };
    let mut out = json!({"type":kind});
    if let Some(method) = value["method"].as_str() {
        out["method"] = json!(method);
    }
    for key in [
        "threadId",
        "turnId",
        "itemId",
        "requestId",
        "decision",
        "model",
        "approvalPolicy",
        "approval_policy",
    ] {
        if let Some(value) = find_key(value, key) {
            out[key] = json!(value);
        }
    }
    if let Some(policy_type) = find_nested_string(value, "sandbox_policy", "type")
        .or_else(|| find_nested_string(value, "sandboxPolicy", "type"))
    {
        out["sandbox_policy_type"] = json!(policy_type);
    }
    if value["method"]
        .as_str()
        .is_some_and(|method| method.ends_with("requestApproval"))
        && let Some(id) = safe_wire_id(&value["id"])
    {
        out["approvalId"] = json!(id);
    }
    if let Some(id) = value["result"]["thread"]["id"].as_str() {
        out["threadId"] = json!(id);
    }
    if let Some(id) = value["result"]["turn"]["id"].as_str() {
        out["turnId"] = json!(id);
    }
    out
}

fn find_key(value: &Value, key: &str) -> Option<Value> {
    match value {
        Value::Object(fields) => {
            if let Some(value) = fields.get(key) {
                return safe_wire_id(value)
                    .map(Value::String)
                    .or_else(|| (key == "decision").then(|| value.clone()));
            }
            fields.values().find_map(|value| find_key(value, key))
        }
        Value::Array(values) => values.iter().find_map(|value| find_key(value, key)),
        _ => None,
    }
}

fn find_nested_string(value: &Value, parent: &str, child: &str) -> Option<String> {
    match value {
        Value::Object(fields) => {
            if let Some(nested) = fields.get(parent)
                && let Some(found) = nested.get(child).and_then(Value::as_str)
            {
                return Some(found.to_owned());
            }
            fields
                .values()
                .find_map(|value| find_nested_string(value, parent, child))
        }
        Value::Array(values) => values
            .iter()
            .find_map(|value| find_nested_string(value, parent, child)),
        _ => None,
    }
}

fn safe_wire_id(value: &Value) -> Option<String> {
    match value {
        Value::Number(number) => number.as_i64().map(|id| id.to_string()),
        Value::String(id)
            if !id.is_empty()
                && id.len() <= 96
                && id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte)) =>
        {
            Some(id.clone())
        }
        _ => None,
    }
}
