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
    Adapter, AdapterError, ConversationEvent, MessageRole, ProviderId, SendInput, SendIntent,
    StartSpec, TurnEndReason, antigravity::AntigravityAdapter,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

type Check<T> = Result<T, &'static str>;

const TURN_TIMEOUT: Duration = Duration::from_secs(180);
const FIRST_REPLY: &str = "已记住";
const PASSPHRASE: &str = "青柠";

const LAUNCH: &str = r#"
probe=$1
wire=$2
pid_file=$3
shift 3
printf '%s' "$$" > "$pid_file"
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
        .args(["-d", "/tmp/matou-agy-resume.XXXXXXXX"])
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "could not run mktemp")?;
    if !output.status.success() {
        return Err("mktemp failed");
    }

    let directory = Scratch(PathBuf::from(
        std::str::from_utf8(&output.stdout)
            .map_err(|_| "invalid temporary directory")?
            .trim_end(),
    ));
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
    let pid_file = root.join("agy.pid");
    let spec = StartSpec {
        provider: ProviderId::Antigravity,
        card_id: "manual-real-antigravity-resume".into(),
        generation: 1,
        cwd,
    };
    let probe = env::current_exe().map_err(|_| "cannot locate probe executable")?;
    let agent = AcpAgent::from_args([
        "/bin/bash",
        "-c",
        LAUNCH,
        "matou-agy-resume",
        probe.to_string_lossy().as_ref(),
        wire.to_string_lossy().as_ref(),
        pid_file.to_string_lossy().as_ref(),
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

    let started = Instant::now();
    let id = adapter.start(spec).map_err(log_adapter_error)?;
    let id_tag = tag(&id);
    ready(&mut adapter, &id, 1, started)?;
    println!("session_new=true session_id_tag={id_tag}");

    let first = turn(
        &mut adapter,
        &id,
        "first",
        "请记住：码头冒烟口令是青柠。只回复：已记住",
        Some(FIRST_REPLY),
    )?;
    println!(
        "first_turn=completed first_delta_ms={} reply_verified={}",
        first.first_delta.map_or(0, |elapsed| elapsed.as_millis()),
        first.reply.trim() == FIRST_REPLY
    );

    let stop_started = Instant::now();
    adapter.shutdown().map_err(log_adapter_error)?;
    let pid = read_pid(&pid_file)?;
    wait_for_process_exit(pid)?;
    println!(
        "clean_shutdown=true process_exited=true pid_tag={} elapsed_ms={}",
        tag(&pid.to_string()),
        stop_started.elapsed().as_millis()
    );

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
        "刚才的口令是什么？只回答口令",
        None,
    )?;
    let contains_passphrase = confirmation.reply.contains(PASSPHRASE);
    println!(
        "resume_turn=completed reply_contains_expected={} first_delta_ms={}",
        contains_passphrase,
        confirmation
            .first_delta
            .map_or(0, |elapsed| elapsed.as_millis())
    );
    if !contains_passphrase {
        return Err("resumed reply did not contain the first-turn passphrase");
    }
    adapter.shutdown().map_err(log_adapter_error)?;
    println!("final_shutdown=true");
    Ok(())
}

struct TurnResult {
    reply: String,
    first_delta: Option<Duration>,
}

fn turn(
    adapter: &mut AntigravityAdapter,
    session_id: &str,
    stage: &str,
    prompt: &str,
    expected_reply: Option<&str>,
) -> Check<TurnResult> {
    let started = Instant::now();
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
    };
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
                    if let Some(expected) = expected_reply
                        && result.reply.trim() != expected
                    {
                        return Err("first model reply differed from requested text");
                    }
                    return Ok(result);
                }
                _ => {}
            }
        }
    }
    Err("timed out waiting for turn completion")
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

fn read_pid(path: &Path) -> Check<u32> {
    let text = fs::read_to_string(path).map_err(|_| "agy pid file missing")?;
    text.trim().parse().map_err(|_| "agy pid file malformed")
}

fn wait_for_process_exit(pid: u32) -> Check<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        let alive = Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
        if !alive {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("agy acp process did not exit after shutdown")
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
        return json!({"direction": direction, "malformed_json": true});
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
