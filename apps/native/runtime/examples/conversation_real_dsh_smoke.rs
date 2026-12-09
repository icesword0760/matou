//! Real DSH SDK smoke: one explicit `--live` run against `dsh --profile sdk`.
//!
//! Verifies initialize, one text turn, approval allow/deny when the installed
//! DSH asks for them, a native question when DSH asks one, stop by closing the
//! SDK process, and resume with the same session ID.
//!
//! The probe prints only booleans, counts and short protocol-level facts. It
//! never writes a transcript or reads DSH credentials.

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, ExitCode, Stdio},
    time::{Duration, Instant},
};

use matou_native_runtime::conversation::{
    Adapter, AdapterError, ApprovalDecision, ApprovalOptionKind, ConversationEvent, MessageRole,
    ProviderId, QuestionAnswer, SendInput, SendIntent, StartSpec, TurnEndReason,
    dsh::{DshAdapter, DshLaunch},
};

type Check<T> = Result<T, &'static str>;

const SECRET: &str = "青柠";
const FIRST_REPLY: &str = "冒烟成功";
const TURN_TIMEOUT: Duration = Duration::from_secs(240);
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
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
        .args(["-d", "/tmp/matou-dsh-smoke.XXXXXXXX"])
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "could not run mktemp")?;
    if !output.status.success() {
        return Err("mktemp failed");
    }
    let path = std::str::from_utf8(&output.stdout).map_err(|_| "invalid temporary directory")?;
    let root = PathBuf::from(path.trim_end());
    let result = smoke(&root);
    if let Err(error) = fs::remove_dir_all(&root) {
        println!("cleanup_failed={error}");
    }
    result
}

fn preflight() -> Check<()> {
    let version = Command::new("dsh")
        .arg("--version")
        .stderr(Stdio::null())
        .output()
        .map_err(|_| "dsh is not installed")?;
    if !version.status.success() {
        return Err("dsh --version failed");
    }
    let profiles = env::var_os("DSH_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".dsh"))
                .unwrap_or_default()
        })
        .join("profiles");
    if !profiles.join("sdk").is_dir() {
        return Err("DSH sdk profile is missing; boot dsh --profile sdk first");
    }
    let text = String::from_utf8_lossy(&version.stdout);
    let version = text
        .split_whitespace()
        .find(|word| word.chars().any(|ch| ch.is_ascii_digit()))
        .unwrap_or("unknown");
    println!("dsh_version={version} sdk_profile_present=true");
    Ok(())
}

fn smoke(root: &Path) -> Check<()> {
    let cwd = root.join("work");
    fs::create_dir(&cwd).map_err(|_| "could not create isolated working directory")?;
    let spec = StartSpec {
        provider: ProviderId::Dsh,
        card_id: "manual-real-dsh-smoke".into(),
        generation: 1,
        cwd: cwd.clone(),
    };
    let launch = DshLaunch::sdk_profile();
    println!("provider={} model={}", launch.provider, launch.model);
    let mut adapter = DshAdapter::new(launch, spec.clone())
        .with_timeouts(Duration::from_secs(30), Duration::from_secs(30));

    let started = Instant::now();
    let id = match adapter.start(spec.clone()) {
        Ok(id) => id,
        Err(error) => {
            for frame in adapter.take_diagnostics() {
                let text = format!("{frame:?}");
                println!("diagnostic={}", text.chars().take(400).collect::<String>());
            }
            return Err(log_adapter_error(error));
        }
    };
    ready(&mut adapter, &id, 1, started)?;
    println!(
        "initialize=true session_prefix={} elapsed_ms={}",
        id.split('-').next().unwrap_or("?"),
        started.elapsed().as_millis()
    );
    let server_info = adapter
        .initialization()
        .and_then(|value| value["serverInfo"].as_object().cloned())
        .ok_or("initialize omitted serverInfo")?;
    println!(
        "server_info_name={} server_info_version={}",
        server_info
            .get("name")
            .and_then(|value| value.as_str())
            .unwrap_or("?"),
        server_info
            .get("version")
            .and_then(|value| value.as_str())
            .unwrap_or("?")
    );

    let first = turn(
        &mut adapter,
        &id,
        "message",
        &format!(
            "记住一个口令：{SECRET}。以后我问你口令时，只回答这两个字。现在请只回复：{FIRST_REPLY}"
        ),
        None,
        false,
    )?;
    println!(
        "message assistant_messages={} reply_matched={} first_delta_ms={:?}",
        first.messages,
        first.reply.contains(FIRST_REPLY),
        first.first_delta.map(|value| value.as_millis())
    );
    if !first.reply.contains(FIRST_REPLY) {
        return Err("initial message reply did not contain the expected text");
    }

    // DSH defaults to workspace-write/ask, but its sandbox silently allows
    // workspace and temp writes. plugin_manager always asks for approval, so
    // it is the reliable real approval surface and stays read-only.
    let allow_turn = turn(
        &mut adapter,
        &id,
        "allow",
        "请调用 plugin_manager 工具，列出当前 profile 已安装的插件。工具返回后直接结束，不要调用其它工具。",
        Some((true, None)),
        false,
    )?;
    println!(
        "allow approval_triggered={} tool_started={} tool_ended={}",
        allow_turn.approval_seen, allow_turn.tool_started, allow_turn.tool_ended
    );
    if !allow_turn.approval_seen {
        return Err("no approval request appeared for the plugin_manager turn");
    }

    let deny_turn = turn(
        &mut adapter,
        &id,
        "deny",
        "请调用 plugin_manager 工具，列出当前 profile 已安装的插件。如果我拒绝权限，直接结束，不要重试或改用其它工具。",
        Some((false, None)),
        false,
    )?;
    println!(
        "deny approval_triggered={} tool_started={} tool_ended={}",
        deny_turn.approval_seen, deny_turn.tool_started, deny_turn.tool_ended
    );
    if !deny_turn.approval_seen {
        return Err("no approval request appeared for the deny turn");
    }

    let question_turn = turn(
        &mut adapter,
        &id,
        "question",
        "在继续之前，请先调用你的提问工具，向我提一个问题：问我接下来想做什么。等我回答后直接结束，不要调用其它工具。",
        None,
        true,
    )?;
    println!(
        "question triggered={} answered={}",
        question_turn.question_seen, question_turn.question_answered
    );

    let stop_started = Instant::now();
    let receipt = adapter
        .send(SendInput {
            text:
                "请持续输出从 1 到 100000 的数字，每个数字单独一行，直到我让你停止。不要提前结束。"
                    .into(),
            attachments: vec![],
            intent: SendIntent::NewTurn,
        })
        .map_err(log_adapter_error)?;
    if !receipt.accepted {
        return Err("long turn was not accepted");
    }
    std::thread::sleep(Duration::from_millis(1500));
    let stop = adapter.interrupt();
    println!(
        "stop process_closed={} elapsed_ms={}",
        stop.is_ok(),
        stop_started.elapsed().as_millis()
    );
    stop.map_err(log_adapter_error)?;
    if stop_started.elapsed() > STOP_TIMEOUT {
        return Err("stop took longer than the stop budget");
    }

    let resumed_at = Instant::now();
    let resumed = adapter.resume(id.clone()).map_err(log_adapter_error)?;
    if resumed != id {
        return Err("resume returned a different session ID");
    }
    ready(&mut adapter, &id, 2, resumed_at)?;
    println!(
        "resume same_session=true generation=2 elapsed_ms={}",
        resumed_at.elapsed().as_millis()
    );

    let confirmation = turn(
        &mut adapter,
        &id,
        "resume",
        "不要使用工具。请回答：刚才我让你记住的冒烟口令是什么？只输出口令本身。",
        None,
        false,
    )?;
    println!(
        "resume context_preserved={} reply_chars={}",
        confirmation.reply.contains(SECRET),
        confirmation.reply.chars().count()
    );
    if !confirmation.reply.contains(SECRET) {
        return Err("resumed reply did not contain the remembered secret");
    }
    adapter.shutdown().map_err(log_adapter_error)?;
    println!("shutdown=true");
    Ok(())
}

struct TurnResult {
    reply: String,
    first_delta: Option<Duration>,
    approval_seen: bool,
    question_seen: bool,
    question_answered: bool,
    tool_started: bool,
    tool_ended: bool,
    messages: usize,
}

fn turn(
    adapter: &mut DshAdapter,
    session_id: &str,
    stage: &str,
    prompt: &str,
    action: Option<(bool, Option<&Path>)>,
    expect_question: bool,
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
        question_seen: false,
        question_answered: false,
        tool_started: false,
        tool_ended: false,
        messages: 0,
    };
    let mut approval_done = false;
    let mut question_done = false;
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
                    result.messages += 1;
                }
                ConversationEvent::ApprovalRequested {
                    request_id,
                    options,
                    ..
                } => {
                    let Some((allow, path)) = action.filter(|_| !approval_done) else {
                        return Err("unexpected or repeated approval request");
                    };
                    approval_done = true;
                    result.approval_seen = true;
                    if let Some(path) = path {
                        require_absent(path)?;
                    }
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
                            message: Some("用户拒绝此文件创建，请直接结束且不要重试。".into()),
                        }
                    };
                    answered(adapter.answer_approval(&item.meta, &request_id, decision))?;
                    println!("stage={stage} approval_answered={allow}");
                }
                ConversationEvent::QuestionRequested {
                    request_id,
                    questions,
                    ..
                } => {
                    if !expect_question || question_done {
                        return Err("unexpected DSH question");
                    }
                    question_done = true;
                    result.question_seen = true;
                    let answers = questions
                        .into_iter()
                        .map(|question| QuestionAnswer {
                            question_id: question.id,
                            selected_option_ids: question
                                .options
                                .first()
                                .map(|option| option.id.clone())
                                .into_iter()
                                .collect(),
                            free_text: question
                                .options
                                .is_empty()
                                .then(|| "请继续，用 dsh-smoke-answer.txt 作为文件名".into()),
                        })
                        .collect();
                    answered(adapter.answer_question(&item.meta, &request_id, answers))?;
                    result.question_answered = true;
                    println!("stage={stage} question_answered=true");
                }
                ConversationEvent::ToolStarted { .. } => result.tool_started = true,
                ConversationEvent::ToolEnded { .. } => result.tool_ended = true,
                ConversationEvent::TurnEnded { reason, .. } => {
                    println!("stage={stage} turn_end_reason={reason:?}");
                    if matches!(reason, TurnEndReason::Failed) {
                        return Err("DSH turn ended as failed");
                    }
                    return Ok(result);
                }
                _ => {}
            }
        }
    }
    Err("DSH turn timed out")
}

fn answered(result: Result<(), AdapterError>) -> Check<()> {
    match result {
        Ok(()) => Ok(()),
        Err(error) if error.code == "delivery_unknown" => Ok(()),
        Err(error) => Err(log_adapter_error(error)),
    }
}

fn ready(
    adapter: &mut DshAdapter,
    session_id: &str,
    generation: u64,
    started: Instant,
) -> Check<()> {
    let deadline = started + Duration::from_secs(30);
    while Instant::now() < deadline {
        for item in adapter
            .poll(Duration::from_millis(100))
            .map_err(log_adapter_error)?
        {
            if item.meta.session_id != session_id || item.meta.generation != generation {
                return Err("ready event identity mismatch");
            }
            if matches!(item.event, ConversationEvent::Ready) {
                return Ok(());
            }
        }
    }
    Err("DSH did not become ready")
}

fn require_absent(path: &Path) -> Check<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err("smoke target file unexpectedly exists"),
    }
}

fn log_adapter_error(error: AdapterError) -> &'static str {
    let message = error.message.chars().take(200).collect::<String>();
    println!(
        "adapter_error code={} retryable={} message={message}",
        error.code, error.retryable
    );
    "adapter error"
}
