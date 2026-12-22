//! Native reader for the Foreman run directories shared with existing supervisors.

use crate::agent_hud_projection::timestamp_ms;
use anyhow::{Context, Result, anyhow, bail, ensure};
use matou_native_core::dispatch_roles::{
    BUILTIN_AGENTS as AGENTS, DispatchDocument, DispatchRolesConfig, DispatchRolesStore,
    ROLES_FILENAME, format_roles_markdown,
};
use serde_json::{Map, Value, json};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[path = "foreman_mail.rs"]
mod mail;
#[path = "foreman_process.rs"]
mod process;
#[path = "foreman_transcript.rs"]
mod transcript;

pub use process::{agent_examples, common_example};

const SKILL: &str =
    include_str!("../control-assets/providers/claude-plugin/skills/agent-foreman/SKILL.md");
pub const PARALLEL: &str =
    include_str!("../control-assets/providers/claude-plugin/skills/agent-foreman/parallel.md");
pub const REFERENCE: &str =
    include_str!("../control-assets/providers/claude-plugin/skills/agent-foreman/reference.md");
const USAGE: &str = "Usage:
  mt-foreman guide [kickoff|brief|report|review|parallel|reference]
  mt-foreman guide <kickoff|report|review> <任务名> <轮次>
  mt-foreman roles
  mt-foreman config
  mt-foreman models [--model M] [--effort E] [--refresh-models]
  mt-foreman status [任务名]
  mt-foreman owned  （本卡派出的任务）
  mt-foreman transcript <任务名> [--last N | --all]
  mt-foreman review <任务名> <轮次> accept|rework|decision [--message <文件>]
  mt-foreman watch <任务名> [--watch-min N]
  mt-foreman start <任务名> [--role <岗位>] --cd <目录> [--brief <文件>] [--image <文件>]... [选项]
  mt-foreman stop <任务名>
  mt-foreman send|resume <任务名> [--message <文件>] [--image <文件>]... [选项]
  mt-foreman ask|inbox|answer|note <任务名>";
const DEFAULT_WATCH_MINUTES: f64 = 29.0;

pub(crate) fn run(args: impl IntoIterator<Item = OsString>) -> i32 {
    let result =
        (|| {
            let args = args
                .into_iter()
                .map(|arg| {
                    arg.into_string()
                        .map_err(|_| anyhow!("参数必须是有效的 Unicode"))
                })
                .collect::<Result<Vec<_>>>()?;
            let args = args.iter().map(String::as_str).collect::<Vec<_>>();
            match args.as_slice() {
                [] | ["--help" | "-h" | "help"] => {
                    println!("{USAGE}");
                    Ok(0)
                }
                ["guide", "brief"] => {
                    emit(&Store::from_environment()?.document(DispatchDocument::Brief)?)
                }
                ["guide", "report"] => {
                    emit(&Store::from_environment()?.document(DispatchDocument::Report)?)
                }
                [
                    "guide",
                    topic @ ("kickoff" | "report" | "review"),
                    task,
                    round,
                ] => {
                    let dir = Store::from_environment()?.task_dir(task)?;
                    let round: u64 = round.parse().context("无效的交付轮次")?;
                    ensure!(round > 0, "无效的交付轮次");
                    let text = fs::read_to_string(dir.join(format!("turn-{round}.{topic}.md")))
                        .with_context(|| format!("此轮没有留存 {topic}，请核对当时的交代"))?;
                    emit(&text)
                }
                ["guide", "kickoff"] => {
                    emit(&Store::from_environment()?.document(DispatchDocument::Kickoff)?)
                }
                ["guide", "review"] => {
                    emit(&Store::from_environment()?.document(DispatchDocument::Review)?)
                }
                ["guide", "parallel"] => emit(PARALLEL),
                ["guide", "reference"] => emit(REFERENCE),
                ["guide"] => {
                    let store = Store::from_environment()?;
                    let handbook = store.document(DispatchDocument::Handbook)?;
                    let mut guide =
                        format!("{}\n## 当前协作手册\n\n{handbook}\n", SKILL.trim_end());
                    if let Some(roles) = store.roles() {
                        guide.push_str(&format!("\n{roles}\n"));
                    }
                    emit(&guide)
                }
                ["roles"] => {
                    println!("{}", Store::from_environment()?.roles().unwrap_or_else(|| {
                    "当前未配置 Matou 自定义 Agent 生态位，按内置 SKILL.md 默认分工执行。".into()
                }));
                    Ok(0)
                }
                ["config"] => process::config(&Store::from_environment()?),
                ["models", options @ ..] => process::models(&Store::from_environment()?, options),
                ["status"] => {
                    Store::from_environment()?.list(None)?;
                    Ok(0)
                }
                ["owned"] => {
                    let caller = mail::current_caller()?.context("无法确认当前卡片")?;
                    Store::from_environment()?.list(Some(&caller["ref"]))?;
                    Ok(0)
                }
                ["status", task] => {
                    Store::from_environment()?.status(task)?;
                    Ok(0)
                }
                ["transcript", task, options @ ..] => {
                    transcript::run(&Store::from_environment()?, task, options)
                }
                ["watch", task, options @ ..] => {
                    let minutes = match options {
                        [] => DEFAULT_WATCH_MINUTES,
                        ["--watch-min", value] => value.parse().context("无效的 --watch-min")?,
                        _ => bail!("{USAGE}"),
                    };
                    Store::from_environment()?.watch(task, None, minutes)
                }
                ["start", task, options @ ..] => {
                    process::start(&Store::from_environment()?, task, options)
                }
                ["__supervise", task] => process::supervise(&Store::from_environment()?, task),
                ["stop", task] => process::stop(&Store::from_environment()?, task),
                [
                    "review" | "send" | "resume" | "ask" | "inbox" | "answer" | "note"
                    | "__notify-owner",
                    ..,
                ] => mail::run(&Store::from_environment()?, &args),
                _ => bail!("{USAGE}"),
            }
        })();
    match result {
        Ok(code) => code,
        Err(error) => {
            eprintln!("{error:#}");
            1
        }
    }
}

fn emit(text: &str) -> Result<i32> {
    let mut out = io::stdout().lock();
    out.write_all(text.as_bytes())?;
    out.flush()?;
    Ok(0)
}

pub(crate) struct Store {
    root: PathBuf,
    has_override: bool,
    legacy: Option<PathBuf>,
}

impl Store {
    pub(crate) fn from_environment() -> Result<Self> {
        let default = std::env::home_dir().map(|home| home.join(".agent-foreman/runs"));
        let override_dir = std::env::var_os("FOREMAN_RUN_DIR")
            .filter(|value| !value.is_empty())
            .map(std::path::absolute)
            .transpose()?;
        let has_override = override_dir.is_some() && override_dir != default;
        let root = override_dir
            .or(default)
            .context("无法确定 Foreman 任务目录")?;
        let legacy = if has_override {
            None
        } else {
            std::env::home_dir().map(|home| home.join(".claude/agent-foreman/runs"))
        };
        Ok(Self {
            root,
            has_override,
            legacy,
        })
    }

    pub(crate) fn task_dir(&self, task: &str) -> Result<PathBuf> {
        let path = Path::new(task);
        ensure!(
            matches!(path.components().next(), Some(Component::Normal(_)))
                && path.components().count() == 1
                && !task.starts_with('.')
                && (!cfg!(windows) || !task.contains(':'))
                && task.chars().count() <= 40
                && !task
                    .chars()
                    .any(|ch| ch.is_whitespace()
                        || matches!(ch, '\'' | '"' | '`' | '/' | '\\' | '\0')),
            "任务名不能包含空格、引号或斜杠，最长 40 个字"
        );
        let current = self.root.join(path);
        if let Some(legacy) = &self.legacy {
            let old = legacy.join(path);
            if old.join("state.json").try_exists()? {
                ensure!(
                    !current.join("state.json").try_exists()?,
                    "新旧目录中都有任务 {task}，请用 FOREMAN_RUN_DIR 指定目录"
                );
                return Ok(old);
            }
        }
        Ok(current)
    }

    // Dispatch settings are owned by the existing configuration store.
    fn config_path(&self) -> PathBuf {
        let root = self.legacy.as_ref().unwrap_or(&self.root);
        root.parent().unwrap_or(root).join("config.json")
    }

    pub(crate) fn load(&self, task: &str) -> Result<Value> {
        read_json(&self.task_dir(task)?.join("state.json"))
    }

    fn document(&self, kind: DispatchDocument) -> Result<String> {
        let Some(path) = std::env::var_os("MATOU_FOREMAN_ROLES_FILE").map(PathBuf::from) else {
            return Ok(kind.default_text().into());
        };
        if path.file_name().is_none_or(|name| name != ROLES_FILENAME) {
            return Ok(kind.default_text().into());
        }
        DispatchRolesStore::for_data_root(path.parent().context("缺少派活配置目录")?)
            .document(kind)
            .with_context(|| format!("无法读取派活文档 {kind:?}"))
    }

    fn roles(&self) -> Option<String> {
        self.role_config().as_ref().map(format_roles_markdown)
    }

    fn role_config(&self) -> Option<DispatchRolesConfig> {
        let path = PathBuf::from(std::env::var_os("MATOU_FOREMAN_ROLES_FILE")?);
        let content = fs::read_to_string(&path).ok()?;
        let document: Value = serde_json::from_str(&content).ok()?;
        let has_default = document.get("defaultRole").is_some()
            || document.get("defaultAgent").is_some();
        let mut config = if path.file_name().is_some_and(|name| name == ROLES_FILENAME) {
            let snapshot = DispatchRolesStore::for_data_root(path.parent()?)
                .snapshot()
                .ok()?;
            if !snapshot.exists {
                return None;
            }
            snapshot.config
        } else {
            DispatchRolesConfig::parse_json(&content)?
        };
        if !has_default && let Some(agent) = self.legacy_default_agent() {
            config.default_agent = agent;
            config.normalize_default_agent();
        }
        Some(config)
    }

    fn legacy_default_agent(&self) -> Option<String> {
        let config = read_json(&self.config_path()).ok()?;
        let agent = config["defaults"]["agent"].as_str()?;
        (config["version"].as_u64() == Some(1) && AGENTS.contains(&agent)).then(|| agent.into())
    }

    fn list(&self, owner: Option<&Value>) -> Result<()> {
        let mut entries = Vec::new();
        for root in std::iter::once(&self.root).chain(&self.legacy) {
            match fs::read_dir(root) {
                Ok(files) => entries.extend(files.collect::<io::Result<Vec<_>>>()?),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).with_context(|| root.display().to_string()),
            }
        }
        entries.sort_by_cached_key(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            (name.to_lowercase(), name)
        });
        let mut rows = Vec::new();
        for entry in entries {
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let file = entry.path().join("state.json");
            let bytes = match fs::read(&file) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).with_context(|| file.display().to_string()),
            };
            let state: Value =
                serde_json::from_slice(&bytes).with_context(|| file.display().to_string())?;
            if let Some(owner) = owner {
                if &state["ownerSession"]["ref"] != owner {
                    continue;
                }
                let dir = entry.path();
                let status = if orphaned(&state) {
                    "failed".into()
                } else if state["status"] == "completed" {
                    mail::last_review(&dir, &state)
                        .map(|review| shown(&review["verdict"]))
                        .unwrap_or_else(|| "pending-review".into())
                } else if let Some(question) = blocking_question(&dir, &state) {
                    format!("waiting-answer #{}", question["n"])
                } else {
                    shown(&state["status"])
                };
                rows.push(format!(
                    "{}\t{status}\t{}\t{}",
                    entry.file_name().to_string_lossy(),
                    agent_id(&state),
                    turns(&state).len()
                ));
                continue;
            }
            rows.push(format!(
                "{}\t{}\t{}",
                entry.file_name().to_string_lossy(),
                state["status"].as_str().unwrap_or("undefined"),
                agent_id(&state)
            ));
        }
        if rows.is_empty() {
            println!("暂无任务");
        } else {
            println!("{}", rows.join("\n"));
        }
        Ok(())
    }

    fn status(&self, task: &str) -> Result<()> {
        let directory = self.task_dir(task)?;
        let state = self.load(task)?;
        let agent = agent_id(&state);
        let turns = turns(&state)
            .iter()
            .map(|turn| {
                let mut row = Map::new();
                copy_fields(turn, &mut row, &["n", "error"]);
                row.insert(
                    "result".into(),
                    turn.get("result")
                        .filter(|value| !value.is_null())
                        .cloned()
                        .unwrap_or(json!("running")),
                );
                row
            })
            .collect::<Vec<_>>();
        let idle = timestamp_ms(&state["lastActivityAt"])
            .map(|last| ((now_ms() - last) / 1000.0 + 0.5).floor() as i64);
        let mut view = json!({
            "task": task,
            "agent": agent,
            "alive": pid_alive(&state["pid"]),
            "idleSeconds": idle,
            "turns": turns,
            "lastExternalSend": state["lastExternalSend"],
            "pendingOwnerNotifications": owner_notifications(&directory)
        })
        .as_object()
        .expect("status view is a JSON object")
        .clone();
        copy_fields(
            &state,
            &mut view,
            &["status", "threadId", "error", "modelNotice"],
        );
        if let Some(cwd) = state["options"]["cd"].as_str() {
            view.insert("workDir".into(), json!(cwd));
            view.insert("artifactsDir".into(), json!(materials(&directory, &state)));
        }
        if state["status"] == "completed" {
            view.insert(
                "review".into(),
                mail::last_review(&directory, &state)
                    .unwrap_or_else(|| json!({"verdict": "pending"})),
            );
        }
        if let Some((_, decisions)) = worker_decisions(&directory, &state) {
            view.insert("decisions".into(), json!(decisions));
        }
        copy_fields(&state["options"], &mut view, &["model"]);
        if agent == "agy" {
            let effort = state["options"]["model"].as_str().and_then(|model| {
                let (_, suffix) = model.rsplit_once('-')?;
                matches!(suffix, "low" | "medium" | "high" | "xhigh").then_some(suffix)
            });
            view.insert("effort".into(), json!(effort));
        } else {
            copy_fields(&state["options"], &mut view, &["effort"]);
        }
        if orphaned(&state) {
            view.insert("status".into(), json!("failed"));
            view.insert("error".into(), json!("监工进程意外退出（未留下结束状态）"));
        }
        println!("{}", serde_json::to_string_pretty(&view)?);
        let (_, reply) = last_reply(&state);
        if !reply.is_empty() {
            let reply =
                String::from_utf16_lossy(&reply.encode_utf16().take(2000).collect::<Vec<_>>());
            println!("\n--- last message ---\n{reply}");
        }
        Ok(())
    }

    pub(crate) fn watch(&self, task: &str, offset: Option<u64>, minutes: f64) -> Result<i32> {
        ensure!(minutes > 0.0, "无效的 --watch-min");
        let max = Duration::try_from_secs_f64(minutes * 60.0).context("无效的 --watch-min")?;
        let start = Instant::now();
        let directory = self.task_dir(task)?;
        let feed = directory.join("feed.log");
        let mut state = self.load(task)?;
        let mut out = io::stdout().lock();
        let log_path = directory.join("supervisor.log");
        let unexpected_exit = |out: &mut io::StdoutLock<'_>| {
            writeln!(
                out,
                "{} ❌ {task} 监督进程意外退出，详见 {}",
                clock(now_ms()),
                log_path.display()
            )?;
            Ok(6)
        };

        if offset.is_none() {
            for notice in owner_notifications(&directory) {
                let at = saved_clock(&notice["at"]);
                let round = shown(&notice["round"]);
                let caller = notice["caller"]["title"].as_str().unwrap_or_default();
                let caller = caller.replace(
                    |ch: char| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'),
                    " ",
                );
                let reason = shown(&notice["reason"]);
                writeln!(
                    out,
                    "{at} ✉ 第 {round} 轮由 {caller} 拉起（{reason}，未注入）"
                )?;
            }
        }
        if orphaned(&state) || (state["status"] == "failed" && state["exitCode"] == 6) {
            clear_watcher(&directory);
            return unexpected_exit(&mut out);
        }
        let mut offset = match offset {
            Some(offset) => offset,
            None => {
                if let Some(code) = terminal_code(&state) {
                    clear_watcher(&directory);
                    mark_final_seen(&directory, &state);
                    out.write_all(final_text(&directory, task, &state).as_bytes())?;
                    return Ok(code);
                }
                if let Some(question) = blocking_question(&directory, &state) {
                    set_watcher_answering(&directory, &question);
                    self.question_notice(&mut out, task, materials(&directory, &state), &question)?;
                    return Ok(7);
                }
                let offset = fs::metadata(&feed).map(|file| file.len()).unwrap_or(0);
                activity(&mut out, task, &directory, &state)?;
                out.flush()?;
                offset
            }
        };
        let initial_offset = offset;
        let mut drain = |state: &Value, out: &mut io::StdoutLock<'_>| {
            // Recover a final record skipped at attachment, not one already streamed
            // by an earlier poll while state.json still said running.
            if offset == initial_offset
                && let Some(start) = state["finalFeedOffset"].as_u64()
                && start < initial_offset
                && terminal_code(state).is_some()
            {
                offset = start;
            }
            drain_feed(&feed, &mut offset, out)
        };
        set_watcher_attached(&directory);
        loop {
            state = self.load(task)?;
            drain(&state, &mut out)?;
            if let Some(code) = terminal_code(&state) {
                clear_watcher(&directory);
                mark_final_seen(&directory, &state);
                return if code == 6 {
                    unexpected_exit(&mut out)
                } else {
                    Ok(code)
                };
            }
            if let Some(question) = blocking_question(&directory, &state) {
                let seen = question["n"].as_u64().is_some_and(|number| {
                    state["mailboxSeen"][format!("q-{number}")]
                        .as_bool()
                        .unwrap_or(false)
                });
                if seen || start.elapsed() >= max {
                    set_watcher_answering(&directory, &question);
                    self.question_notice(&mut out, task, materials(&directory, &state), &question)?;
                    return Ok(7);
                }
            }
            if !pid_alive(&state["supervisorPid"]) {
                clear_watcher(&directory);
                // The old supervisor may have published its final state as it exited.
                state = self.load(task)?;
                drain(&state, &mut out)?;
                return match terminal_code(&state) {
                    Some(code) if code != 6 => Ok(code),
                    _ => unexpected_exit(&mut out),
                };
            }
            let remaining = max.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                set_watcher_detached(&directory, "watch-limit");
                writeln!(
                    out,
                    "⏳ {task} 仍在运行（跟踪满 {minutes} 分钟自动交回，任务不受影响）；继续跟踪：{}mt-foreman watch {}",
                    self.command_prefix(),
                    task_argument(task)
                )?;
                return Ok(8);
            }
            thread::sleep(remaining.min(Duration::from_millis(500)));
        }
    }

    fn question_notice(
        &self,
        out: &mut impl Write,
        task: &str,
        directory: &Path,
        question: &Value,
    ) -> Result<()> {
        let number = shown(&question["n"]);
        let prefix = self.command_prefix();
        let argument = task_argument(task);
        let path = mailbox_path(directory, "questions", &format!("q-{number}"));
        let answer = format!("{prefix}mt-foreman answer {argument} {number}");
        writeln!(
            out,
            "❓ {task} 正在等你回答 #{number}：{}\n完整问题：{}\n从标准输入传入回答和理由，运行：{answer}\n回答后用 Monitor 运行 {prefix}mt-foreman watch {argument} 继续跟踪",
            short(question["text"].as_str().unwrap_or_default(), 300),
            path.display()
        )?;
        Ok(())
    }

    fn command_prefix(&self) -> String {
        if !self.has_override {
            return String::new();
        }
        let root = self.root.to_string_lossy();
        if cfg!(windows) {
            format!("$env:FOREMAN_RUN_DIR = '{}'; ", root.replace('\'', "''"))
        } else {
            format!("FOREMAN_RUN_DIR='{}' ", root.replace('\'', "'\"'\"'"))
        }
    }
}

fn read_json(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    serde_json::from_slice(&bytes).with_context(|| path.display().to_string())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WatcherState {
    Attached,
    Detached,
    NeverWatched,
}

fn watcher_path(directory: &Path) -> PathBuf {
    directory.join(".watcher.json")
}

fn set_watcher_attached(directory: &Path) {
    let _ = mail::write_json(
        &watcher_path(directory),
        &json!({
            "pid": std::process::id(),
            "attached": true,
            "detached": false,
            "at": mail::timestamp(),
        }),
    );
}

fn set_watcher_detached(directory: &Path, reason: &str) {
    write_detached(directory, reason, Value::Null);
}

// Watch hands the question to the owner, which may answer without watching again.
// Stay detached so completion still wakes the owner, but do not re-announce this
// question: the owner is reading it right now.
fn set_watcher_answering(directory: &Path, question: &Value) {
    write_detached(directory, "question", question["n"].clone());
}

fn write_detached(directory: &Path, reason: &str, announced: Value) {
    let _ = mail::write_json(
        &watcher_path(directory),
        &json!({
            "pid": Value::Null,
            "attached": false,
            "detached": true,
            "reason": reason,
            "announcedQuestion": announced,
            "at": mail::timestamp(),
        }),
    );
}

/// The question watch already showed the owner before it detached, if any.
pub(super) fn watcher_announced_question(directory: &Path) -> Option<u64> {
    read_json(&watcher_path(directory)).ok()?["announcedQuestion"].as_u64()
}

fn final_seen_path(directory: &Path) -> PathBuf {
    directory.join(".final-seen.json")
}

// The owner read this round's result through watch, so a delayed wake-up is redundant.
fn mark_final_seen(directory: &Path, state: &Value) {
    let _ = mail::write_json(
        &final_seen_path(directory),
        &json!({"round": turns(state).len()}),
    );
}

pub(super) fn final_seen(directory: &Path, round: u64) -> bool {
    read_json(&final_seen_path(directory)).is_ok_and(|seen| seen["round"] == round)
}

pub(super) fn clear_watcher(directory: &Path) {
    let _ = fs::remove_file(watcher_path(directory));
}

pub(super) fn watcher_status(directory: &Path) -> WatcherState {
    let Ok(value) = read_json(&watcher_path(directory)) else {
        return WatcherState::NeverWatched;
    };
    if value["attached"] == true {
        if pid_alive(&value["pid"]) {
            WatcherState::Attached
        } else {
            WatcherState::Detached
        }
    } else if value["detached"] == true {
        WatcherState::Detached
    } else {
        WatcherState::NeverWatched
    }
}

fn copy_fields(source: &Value, target: &mut Map<String, Value>, keys: &[&str]) {
    for &key in keys {
        if let Some(value) = source.get(key) {
            target.insert(key.into(), value.clone());
        }
    }
}

fn agent_id(state: &Value) -> &str {
    state["agent"]
        .as_str()
        .filter(|agent| !agent.is_empty())
        .unwrap_or("codex")
}

fn agent_name(state: &Value) -> &str {
    match agent_id(state) {
        "dsh" => "DSH",
        "agy" => "Antigravity",
        _ => "Codex",
    }
}

fn turns(state: &Value) -> &[Value] {
    state["turns"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}

fn last_reply(state: &Value) -> (Option<&str>, String) {
    let path = turns(state)
        .last()
        .and_then(|turn| turn["files"]["last"].as_str());
    let reply = path
        .and_then(|path| fs::read(path).ok())
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    (path, reply)
}

fn shown(value: &Value) -> String {
    if let Some(text) = value.as_str() {
        return text.to_owned();
    }
    if value.is_null() {
        return "undefined".into();
    }
    value.to_string()
}

fn short(text: &str, count: usize) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(count)
        .collect()
}

fn terminal_code(state: &Value) -> Option<i32> {
    let fallback = match state["status"].as_str()? {
        "completed" => 0,
        "failed" => 2,
        "timeout" => 4,
        "stopped" => 5,
        _ => return None,
    };
    Some(
        state["exitCode"]
            .as_i64()
            .and_then(|code| i32::try_from(code).ok())
            .unwrap_or(fallback),
    )
}

fn orphaned(state: &Value) -> bool {
    state["task"].as_str().is_some_and(|task| !task.is_empty())
        && matches!(state["status"].as_str(), Some("running" | "waiting-retry"))
        && !pid_alive(&state["supervisorPid"])
        && !pid_alive(&state["pid"])
}

// Advisory only. Compare headings against the caller's template, never a fixed list.
// The lead still checks the evidence, subitems and whether “无” is truthful.
fn field_notice(kind: &str, template: &str, text: &str) -> Option<String> {
    use std::collections::HashSet;
    use std::sync::LazyLock;
    static HEADING: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"^(?:#{2,6}\s+)?(?:[一二三四五六七八九十百]+、|[0-9]+[、.)])\s*|^#{2,6}\s+",
        )
        .unwrap()
    });
    fn clean(s: &str) -> &str {
        s.trim_matches(['*', ' ', '\t', '-', '#', '：', ':'])
    }
    let fields: Vec<_> = template
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches('*');
            let prefix = HEADING.find(line)?;
            let name = clean(line[prefix.end()..].split(['：', ':']).next()?);
            (!name.is_empty()).then_some(name)
        })
        .collect();
    if fields.is_empty() {
        return Some(format!("{kind}未识别到分栏标题，请按原文逐项核对。"));
    }
    let names: HashSet<_> = fields.iter().copied().collect();
    let mut filled = HashSet::new();
    let mut current = None;
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let line = line.trim_start_matches(['-', '*', ' ']);
        let body = HEADING.replace(line, "");
        let (label, value) = body.split_once(['：', ':']).unwrap_or((&body, ""));
        if let Some(&name) = names.get(clean(label)) {
            current = Some(name);
            if clean(value).is_empty() {
                continue;
            }
        }
        if !clean(line).is_empty()
            && let Some(name) = current.take()
        {
            filled.insert(name);
        }
    }
    let missing: Vec<_> = fields
        .into_iter()
        .filter(|name| !filled.contains(name))
        .collect();
    (!missing.is_empty()).then(|| {
        format!(
            "{kind}可能漏填或留空：{}。请逐栏核对，没有就写「无」。",
            short(&missing.join("、"), 300)
        )
    })
}

fn final_text(directory: &Path, task: &str, state: &Value) -> String {
    let status = &state["status"];
    let review = mail::last_review(directory, state);
    let final_line = match (status.as_str(), review.as_ref()) {
        (Some("completed"), Some(review)) => {
            format!(
                "{task} 第 {} 轮 · {}",
                review["round"],
                mail::review_text(&review)
            )
        }
        (Some("completed"), None) => {
            let last = turns(state).last().unwrap_or(&Value::Null);
            let elapsed = timestamp_ms(&last["endedAt"])
                .zip(timestamp_ms(&last["startedAt"]))
                .map(|(end, start)| end - start);
            format!(
                "📦 {task} 已交付，待验收（第 {} 轮，用时 {}）",
                shown(&last["n"]),
                duration(elapsed)
            )
        }
        (Some("stopped"), _) => format!("■ {task} 已手动停止"),
        (Some("timeout"), _) => {
            format!("⏱ {task} 超时停下，等待处理（不算失败；用 send 让它从断点接着做）")
        }
        _ => format!(
            "❌ {task} 失败：{}",
            short(state["error"].as_str().unwrap_or_default(), 1000)
        ),
    };
    let when = saved_clock(&state["endedAt"]);
    let mut result = format!("{when} {final_line}");
    if status != "stopped" {
        let (path, reply) = last_reply(state);
        if status == "completed" && review.is_none() {
            if let Some(round) = turns(state).last().and_then(|turn| turn["n"].as_u64())
                && let Ok(template) =
                    fs::read_to_string(directory.join(format!("turn-{round}.report.md")))
                && let Some(notice) = field_notice("交活报告", &template, &reply)
            {
                result.push_str(&format!("\n{when} ⚠ {notice}"));
            }
            if let Some((decisions_path, decisions)) = worker_decisions(directory, state) {
                result.push_str(&format!(
                    "\n{when} --- 协作者记录的内部取舍（{}） ---\n{decisions}",
                    decisions_path.display()
                ));
            }
            result.push_str(&format!(
                "\n{when} 💡 验收提醒：先对照用户原意与基准核查真实产物，最后再看下方自检报告查漏。"
            ));
        }
        if status == "completed" || !reply.trim().is_empty() {
            let name = agent_name(state);
            let reply = if let Some((at, _)) = reply.char_indices().nth(6000) {
                format!(
                    "{}…（完整内容见 {}）",
                    &reply[..at],
                    path.unwrap_or_default()
                )
            } else {
                reply
            };
            result.push_str(&format!("\n{when} --- {name} 回复 ---\n{reply}"));
        }
    }
    result.push('\n');
    result
}

// Tasks created before project storage keep their original, single directory.
fn materials<'a>(dir: &'a Path, state: &'a Value) -> &'a Path {
    state["artifactsDir"].as_str().map(Path::new).unwrap_or(dir)
}

fn worker_decisions(directory: &Path, state: &Value) -> Option<(PathBuf, String)> {
    let primary = materials(directory, state).join("decisions.md");
    let candidates = if primary.parent() == Some(directory) {
        vec![primary]
    } else {
        vec![primary, directory.join("decisions.md")]
    };
    for path in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let body = if let Some((at, _)) = trimmed.char_indices().nth(1500) {
            format!("{}…（完整内容见 {}）", &trimmed[..at], path.display())
        } else {
            trimmed.to_owned()
        };
        return Some((path, body));
    }
    None
}

fn mailbox_path(directory: &Path, kind: &str, file: &str) -> PathBuf {
    directory.join(kind).join(format!("{file}.json"))
}

fn numbered_mail(directory: &Path, kind: &str, prefix: &str) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(directory.join(kind)) else {
        return Vec::new();
    };
    let mut files = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let number = name
                .to_str()?
                .strip_prefix(prefix)?
                .strip_suffix(".json")?
                .parse::<u64>()
                .ok()?;
            Some((number, entry.path()))
        })
        .collect::<Vec<_>>();
    files.sort_unstable();
    files
        .into_iter()
        .filter_map(|(_, file)| read_json(&file).ok())
        .collect()
}

fn owner_notifications(directory: &Path) -> Vec<Value> {
    numbered_mail(directory, "outcomes", "owner-notification-")
        .into_iter()
        .filter(Value::is_object)
        .collect()
}

fn blocking_question(directory: &Path, state: &Value) -> Option<Value> {
    let turn = turns(state).len() as u64;
    numbered_mail(materials(directory, state), "questions", "q-")
        .into_iter()
        .find(|question| {
            let Some(number) = question["n"].as_u64() else {
                return false;
            };
            !question["noWait"].as_bool().unwrap_or(false)
                && question["turn"].as_u64() == Some(turn)
                && !mailbox_path(
                    materials(directory, state),
                    "answers",
                    &format!("a-{number}"),
                )
                .exists()
                && !mailbox_path(directory, "outcomes", &format!("q-{number}")).exists()
                && timestamp_ms(&question["createdAt"])
                    .zip(question["waitMin"].as_f64())
                    .is_some_and(|(created, minutes)| now_ms() - created < minutes * 60_000.0)
        })
}

fn task_argument(task: &str) -> String {
    if task
        .chars()
        .all(|ch| ch.is_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        task.into()
    } else {
        format!("'{task}'")
    }
}

fn activity(out: &mut impl Write, task: &str, directory: &Path, state: &Value) -> Result<()> {
    let when = clock(now_ms());
    let waiting = state["waitingQuestions"].get(0).and_then(Value::as_u64);
    let mut detail = None;
    if let Some(number) = waiting {
        if !mailbox_path(
            materials(directory, state),
            "answers",
            &format!("a-{number}"),
        )
        .exists()
        {
            writeln!(
                out,
                "{when} … {task} 等待回答 #{number}：{}",
                shown(&state["waitingQuestionText"])
            )?;
            return Ok(());
        }
        detail = Some(format!("已回答 #{number}，等待 {} 继续", agent_name(state)));
    }
    let detail = detail
        .as_deref()
        .or(state["activity"].as_str())
        .filter(|text| !text.is_empty())
        .unwrap_or("启动中");
    let elapsed = timestamp_ms(&state["runStartedAt"])
        .or_else(|| timestamp_ms(&state["createdAt"]))
        .map(|started| now_ms() - started);
    writeln!(
        out,
        "{when} … {task} 进行中：{detail}（已运行 {}）",
        duration(elapsed)
    )?;
    Ok(())
}

fn drain_feed(path: &Path, offset: &mut u64, out: &mut impl Write) -> Result<()> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| path.display().to_string()),
    };
    let available = file.metadata()?.len().saturating_sub(*offset);
    if available > 0 {
        file.seek(SeekFrom::Start(*offset))?;
        *offset += io::copy(&mut file.take(available), out)?;
        out.flush()?;
    }
    Ok(())
}

fn duration(elapsed: Option<f64>) -> String {
    let Some(elapsed) = elapsed else {
        return "NaN时NaN分".into();
    };
    let seconds = (elapsed / 1000.0).floor().max(0.0) as u64;
    match seconds {
        0..60 => format!("{seconds}秒"),
        60..3600 => format!("{}分{}秒", seconds / 60, seconds % 60),
        _ => format!("{}时{:02}分", seconds / 3600, seconds / 60 % 60),
    }
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
}

fn saved_clock(value: &Value) -> String {
    timestamp_ms(value).map_or_else(|| "Invalid Date".into(), clock)
}

fn clock(milliseconds: f64) -> String {
    let seconds = (milliseconds / 1000.0).floor() as i64;
    let (hour, minute, second) = platform::local_clock(seconds).unwrap_or_else(|| {
        let seconds = seconds.rem_euclid(86_400) as u16;
        (seconds / 3600, seconds / 60 % 60, seconds % 60)
    });
    format!("{hour:02}:{minute:02}:{second:02}")
}

fn pid_alive(pid: &Value) -> bool {
    pid.as_u64()
        .and_then(|pid| u32::try_from(pid).ok())
        .filter(|&pid| pid != 0)
        .is_some_and(platform::pid_alive)
}

#[cfg(unix)]
mod platform {
    pub(super) fn pid_alive(pid: u32) -> bool {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // Signal zero only queries liveness and does not send a signal.
        (unsafe { libc::kill(pid, 0) == 0 })
            || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }

    pub(super) fn local_clock(seconds: i64) -> Option<(u16, u16, u16)> {
        let seconds = seconds as libc::time_t;
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        // The C library initializes the separate output buffer on success.
        unsafe {
            if libc::localtime_r(&seconds, local.as_mut_ptr()).is_null() {
                return None;
            }
            let local = local.assume_init();
            Some((
                local.tm_hour as u16,
                local.tm_min as u16,
                local.tm_sec as u16,
            ))
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::ffi::c_void;

    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(process: *mut c_void, exit_code: *mut u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn FileTimeToSystemTime(filetime: *const FileTime, time: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(
            zone: *const c_void,
            universal: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
    }

    pub(super) fn pid_alive(pid: u32) -> bool {
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        const ERROR_ACCESS_DENIED: i32 = 5;
        // This handle has query-only rights and is closed before returning.
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return std::io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED);
            }
            let mut exit_code = 0;
            let active =
                GetExitCodeProcess(process, &mut exit_code) != 0 && exit_code == STILL_ACTIVE;
            CloseHandle(process);
            active
        }
    }

    pub(super) fn local_clock(seconds: i64) -> Option<(u16, u16, u16)> {
        let ticks = u64::try_from(seconds.checked_add(11_644_473_600)?)
            .ok()?
            .checked_mul(10_000_000)?;
        let filetime = FileTime {
            low: ticks as u32,
            high: (ticks >> 32) as u32,
        };
        let mut universal = SystemTime::default();
        let mut local = SystemTime::default();
        // The input and output structs match the Win32 ABI. A null zone uses the system time zone.
        unsafe {
            if FileTimeToSystemTime(&filetime, &mut universal) == 0
                || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) == 0
            {
                return None;
            }
        }
        Some((local.hour, local.minute, local.second))
    }
}
