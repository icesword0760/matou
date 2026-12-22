#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

const RUNTIME: &str = env!("CARGO_BIN_EXE_matou-native-runtime");

struct Fixture {
    _temporary: tempfile::TempDir,
    base: PathBuf,
    cwd: PathBuf,
    runs: PathBuf,
    bin: PathBuf,
    brief: PathBuf,
}

impl Fixture {
    fn new(script: &str) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let base = temporary.path().join("派活 Contract 中文");
        let cwd = base.join("旧工作区 with space");
        let runs = base.join("运行记录");
        fs::create_dir_all(&cwd).unwrap();
        fs::create_dir(base.join("empty-path")).unwrap();
        fs::create_dir(base.join("agent-status")).unwrap();
        let bin = base.join("我的 CLI");
        fs::write(&bin, format!("#!/bin/sh\n{script}")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let brief = base.join("真实 交代书.md");
        fs::write(&brief, "验证旧工作区，在现有权限内完成。\n").unwrap();
        Self {
            _temporary: temporary,
            base,
            cwd,
            runs,
            bin,
            brief,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(RUNTIME);
        command
            .env_clear()
            .args(["--mt-foreman"])
            .current_dir(&self.base)
            .env("HOME", &self.base)
            .env("PATH", self.base.join("empty-path"))
            .env("FOREMAN_RUN_DIR", &self.runs)
            .env("MATOU_AGENT_STATUS_DIR", self.base.join("agent-status"))
            .env("CODEX_BIN", &self.bin)
            .env("DSH_BIN", &self.bin)
            .env("AGY_BIN", &self.bin);
        command
    }

    fn start(&self, task: &str, flags: &[&str]) -> Command {
        let mut command = self.command();
        command
            .args(["start", task, "--cd"])
            .arg(&self.cwd)
            .arg("--brief")
            .arg(&self.brief)
            .args(flags);
        command
    }

    fn run(&self, argv: &[&str], code: i32) -> String {
        check(self.command().args(argv).output().unwrap(), code)
    }

    fn state(&self, task: &str) -> Value {
        serde_json::from_slice(&fs::read(self.runs.join(task).join("state.json")).unwrap()).unwrap()
    }

    fn wait_state(&self, task: &str, name: &str) -> Value {
        let started = Instant::now();
        loop {
            let state = self.state(task);
            if state["status"] == name {
                return state;
            }
            assert!(
                started.elapsed() < Duration::from_secs(8),
                "等待 {task} 的 {name} 状态超时：{state}"
            );
            thread::sleep(Duration::from_millis(20));
        }
    }
}

fn check(out: Output, code: i32) -> String {
    assert_eq!(
        out.status.code(),
        Some(code),
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).unwrap()
}

#[test]
fn watch_attaching_after_final_feed_before_terminal_state_gets_reply_once() {
    use std::io::{BufRead, BufReader, Read};
    let fixture = Fixture::new(
        r#"
set -eu
if [ "$1" = debug ]; then printf '%s\n' '{"models":[]}'; exit 0; fi
/bin/cat "$FOREMAN_RUN_DIR/race/state.json" > running.json
while [ "$1" != -o ]; do shift; done
printf 'continued\n' > "$2"
printf '%s\n' '{"type":"thread.started","thread_id":"test"}' '{"type":"turn.completed"}'
"#,
    );
    let attached = check(
        fixture
            .start("race", &["--model", "gpt-fixture"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(attached.matches("continued").count(), 1, "{attached}");
    let dir = fixture.runs.join("race");
    assert!(read(dir.join("feed.log")).contains("continued"));
    // Replay finish's two publications, pausing after the feed append until watch
    // has sampled its initial cursor and printed the running notice.
    let mut running: Value = serde_json::from_str(&read(fixture.cwd.join("running.json"))).unwrap();
    running["supervisorPid"] = json!(std::process::id());
    fs::rename(dir.join("state.json"), dir.join("terminal.json")).unwrap();
    fs::write(dir.join("state.json"), running.to_string()).unwrap();
    let mut watch = fixture
        .command()
        .args(["watch", "race", "--watch-min", "0.05"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(watch.stdout.take().unwrap());
    let mut text = String::new();
    output.read_line(&mut text).unwrap();
    assert!(text.contains("进行中"), "{text}");
    fs::rename(dir.join("terminal.json"), dir.join("state.json")).unwrap();
    output.read_to_string(&mut text).unwrap();
    assert!(watch.wait().unwrap().success());
    assert_eq!(text.matches("continued").count(), 1, "{text}");
    assert!(!text.contains("第 1 轮开始"), "{text}");
}

#[test]
fn start_runs_codex_with_existing_scope_and_model_argv_and_persists_the_reply() {
    let fixture = Fixture::new(
        r#"
if [ "$1" = debug ]; then
  printf '%s\n' '{"models":[{"slug":"gpt-6.2-sol","visibility":"list","supported_in_api":true,"supported_reasoning_levels":[{"effort":"high"}]},{"slug":"gpt-6.1-terra","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["high"]}]}'
  exit 0
fi
printf '%s\n' "$@" > actual-argv.txt
printf '%s\n' "$MATOU_FOREMAN_DEPTH/$MATOU_FOREMAN_PARENT_AGENT" > child-env.txt
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-o" ]; then
    shift
    reply_file=$1
  fi
  shift
done
while IFS= read -r line; do
  printf '%s\n' "$line"
done > actual-prompt.txt
printf '%s\n' '完成。' '我自己做的决定：无' > "$reply_file"
printf '%s\n' '{"type":"thread.started","thread_id":"fixture-codex-thread"}'
printf '%s\n' '{"type":"turn.completed"}'
printf '%s\n' 'fixture diagnostic' >&2
"#,
    );
    let task = "示例-codex";
    let extra = fixture.base.join("额外目录 with spaces");
    fs::create_dir(&extra).unwrap();
    let watch = check(
        fixture
            .start(
                task,
                &[
                    "--sandbox",
                    "--network",
                    "--no-project-doc",
                    "--speed",
                    "fast",
                ],
            )
            .arg("--add-dir")
            .arg(&extra)
            .output()
            .unwrap(),
        0,
    );
    assert!(watch.contains("sol → gpt-6.2-sol"));
    assert!(watch.contains("界面操作子代理 → gpt-6.1-terra"));
    assert!(watch.contains("已交付，待验收"));
    assert!(watch.contains("我自己做的决定：无"));
    assert!(
        watch
            .contains("交代书可能漏填或留空：用户目标、实现基准、原因与方案、工作边界、验收契约。")
    );
    assert!(
        watch.contains(
            "交活报告可能漏填或留空：未完成、未验证和偏离项、验收证据、交付物与额外发现。"
        )
    );
    let state = fixture.state(task);
    assert_eq!(state["status"], "completed");
    assert_eq!(state["agent"], "codex");
    assert_eq!(state["threadId"], "fixture-codex-thread");
    assert_eq!(state["options"]["gitRoot"], Value::Null);
    assert_eq!(state["options"]["fullAccess"], false);
    assert_eq!(state["turns"][0]["result"], "completed");
    let args = read(fixture.cwd.join("actual-argv.txt"));
    for expected in [
        "-s\nworkspace-write",
        "-m\ngpt-6.2-sol",
        "model_reasoning_effort=\"high\"",
        "service_tier=\"fast\"",
        "sandbox_workspace_write.network_access=true",
        "project_doc_max_bytes=0",
        extra.to_str().unwrap(),
        fixture.cwd.to_str().unwrap(),
    ] {
        assert!(args.contains(expected), "{expected}: {args}");
    }
    let prompt = read(fixture.cwd.join("actual-prompt.txt"));
    assert!(prompt.contains("mt-foreman inbox 示例-codex"));
    assert!(prompt.contains("mt-foreman ask 示例-codex"));
    assert!(prompt.contains("验证旧工作区"));
    // Escalation and waiting rules reach the worker even if it skips the kickoff guide;
    // without a Matou owner there is no transcript to cite.
    assert!(prompt.contains("guide kickoff 示例-codex 1"));
    assert!(prompt.contains("请升级给用户"));
    assert!(prompt.contains("等不到答复就停下结束本轮"));
    assert!(!prompt.contains("原始记录："));
    assert_eq!(read(fixture.cwd.join("child-env.txt")), "1/codex\n");
    assert!(
        read(state["turns"][0]["files"]["events"].as_str().unwrap())
            .contains("fixture-codex-thread")
    );
    assert!(
        read(state["turns"][0]["files"]["stderr"].as_str().unwrap()).contains("fixture diagnostic")
    );
    assert!(fixture.run(&["watch", task], 0).contains("Codex 回复"));
    let indicator = fs::read_dir(fixture.base.join("agent-status"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let indicator: Value = serde_json::from_str(&read(indicator)).unwrap();
    assert_eq!(indicator["state"], "completed");
    assert!(indicator["label"].as_str().unwrap().contains("快速"));
    let review = fixture.base.join("验收反馈.md");
    fs::write(&review, "补一张窄窗口截图").unwrap();
    let record = |round, verdict, code| {
        check(
            fixture
                .command()
                .args(["review", task, round, verdict, "--message"])
                .arg(&review)
                .output()
                .unwrap(),
            code,
        )
    };
    assert!(record("1", "rework", 0).contains("待返工"));
    // Edit the handbook between rounds, even without a saved roles configuration.
    let roles = fixture.base.join("dispatch-roles.json");
    let store = matou_native_core::dispatch_roles::DispatchRolesStore::for_data_root(&fixture.base);
    let custom = "交付时先列风险。\n本轮请附上验证步骤。";
    use matou_native_core::dispatch_roles::DispatchDocument::{
        Brief, Handbook, Kickoff, Report, Review,
    };
    store.save_document(Handbook, custom).unwrap();
    store.save_document(Brief, "## 本次交代").unwrap();
    store.save_document(Report, "## 本次交活").unwrap();
    let guide = |args: &[&str]| {
        check(
            fixture
                .command()
                .env("MATOU_FOREMAN_ROLES_FILE", &roles)
                .arg("guide")
                .args(args)
                .output()
                .unwrap(),
            0,
        )
    };
    assert!(guide(&[]).contains(custom));
    assert!(!guide(&[]).contains("共同目标"));
    assert!(guide(&["brief"]).contains("本次交代"));
    assert!(guide(&["report"]).contains("本次交活"));
    assert!(guide(&["kickoff", task, "1"]).contains("请升级给用户"));
    assert!(guide(&["review", task, "1"]).contains("发起方独立验收"));
    store.save_document(Kickoff, "开工先核对样本").unwrap();
    store.save_document(Review, "按样本验收").unwrap();
    assert!(guide(&["kickoff"]).contains("先核对样本"));
    assert!(guide(&["review"]).contains("按样本验收"));
    assert!(prompt.contains("guide report 示例-codex 1"));
    assert!(!prompt.contains("一、未完成、未验证和偏离项"));
    assert!(guide(&["report", task, "1"]).contains("一、未完成、未验证和偏离项"));
    assert!(!guide(&[]).contains("本次交活"));
    let watch = check(
        fixture
            .command()
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .args(["send", task, "--message"])
            .arg(&fixture.brief)
            .output()
            .unwrap(),
        0,
    );
    let prompt = read(fixture.cwd.join("actual-prompt.txt"));
    assert!(watch.contains(custom));
    assert!(watch.contains("交活报告可能漏填或留空：本次交活"));
    assert!(!watch.contains("交代书可能漏填"));
    assert!(prompt.contains(custom));
    assert!(prompt.contains("补一张窄窗口截图"));
    record("1", "accept", 1);
    fs::write(&review, "已核对截图").unwrap();
    record("2", "accept", 0);
    assert!(fixture.run(&["watch", task], 0).contains("验收通过"));
    assert!(prompt.contains("续做"));
    assert!(!prompt.contains("开工前对齐"));
    assert!(prompt.contains("guide kickoff 示例-codex 2"));
    assert!(guide(&["kickoff", task, "2"]).contains("先核对样本"));
    store.save_document(Review, Review.default_text()).unwrap();
    assert!(guide(&["review", task, "2"]).contains("按样本验收"));
    assert!(guide(&["review"]).contains("发起方独立验收"));
    assert!(prompt.contains("guide report 示例-codex 2"));
    store.save_document(Report, Report.default_text()).unwrap();
    assert!(guide(&["report", task, "2"]).contains("本次交活"));
    assert!(guide(&["report"]).contains("保留三栏，先说缺口"));
    assert!(guide(&["brief"]).contains("本次交代"));
    store.save_document(Brief, Brief.default_text()).unwrap();
    assert!(guide(&["brief"]).contains("保留五个栏名"));
    assert!(guide(&[]).contains(custom));
    store
        .save_document(Handbook, Handbook.default_text())
        .unwrap();
    assert!(guide(&[]).contains("共同目标"));
    assert!(!roles.exists());
}

#[test]
fn codex_dispatch_uses_current_roles_over_start_flags_and_environment() {
    let fixture = codex_dispatch_roles_fixture();
    let roles = fixture.base.join("dispatch-roles.json");
    let mut config = matou_native_core::dispatch_roles::DispatchRolesConfig::default();
    config.roles[0].model = "sol".into();
    config.roles[0].effort = "high".into();
    fs::write(
        fixture.base.join("config.json"),
        json!({"version": 1, "defaults": {"model": "best", "effort": "low"}}).to_string(),
    )
    .unwrap();

    for (task, speed, env, flags, tier, label) in [
        (
            "explicit",
            Some("default"),
            "ultrafast",
            &["--speed", "ultrafast", "--model", "best", "--effort", "low"][..],
            "default",
            "标准",
        ),
        (
            "environment",
            Some("default"),
            "ultrafast",
            &[],
            "default",
            "标准",
        ),
        (
            "configured",
            Some("ultrafast"),
            "default",
            &[],
            "ultrafast",
            "超快",
        ),
        (
            "legacy-priority",
            Some("priority"),
            "ultrafast",
            &[],
            "fast",
            "快速",
        ),
        ("missing-speed", None, "ultrafast", &[], "default", "标准"),
    ] {
        config.roles[0].speed = speed.map(str::to_owned);
        fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();
        let watch = check(
            fixture
                .start(task, flags)
                .env("MATOU_FOREMAN_ROLES_FILE", &roles)
                .env("CODEX_SERVICE_TIER", env)
                .output()
                .unwrap(),
            0,
        );
        let state = fixture.state(task);
        assert_eq!(state["options"]["modelRequest"], "sol");
        assert_eq!(state["options"]["effort"], "high");
        assert_eq!(state["options"]["serviceTier"], tier);
        assert_eq!(state["options"]["rolesAuthoritative"], true);
        assert_eq!(state["options"]["speedFromRoles"], true);
        assert!(state["options"].get("speedOverride").is_none());
        let args = read(fixture.cwd.join("actual-speed-argv.txt"));
        assert!(args.contains("-m\ngpt-6.2-sol"));
        assert!(args.contains("model_reasoning_effort=\"high\""));
        assert_codex_speed(&fixture, task, tier, label);
        let notices = watch
            .lines()
            .filter(|line| line.contains("已忽略"))
            .collect::<Vec<_>>();
        if task == "explicit" {
            let launch: Value =
                serde_json::from_str(&read(fixture.cwd.join("launch-state.json"))).unwrap();
            assert_eq!(launch["options"]["model"], "sol");
            assert_eq!(notices.len(), 1, "{watch}");
            assert!(notices[0].contains(
                "已忽略 --model/--effort/--speed：以码头派活设置为准（模型 sol · 推理 high · 速度 标准）"
            ));
        } else {
            assert!(notices.is_empty(), "{watch}");
        }
    }
}

#[test]
fn codex_send_and_resume_reload_role_speed_but_keep_intentional_model_and_effort() {
    let fixture = codex_dispatch_roles_fixture();
    let roles = fixture.base.join("dispatch-roles.json");
    let task = "resume-role-speed";
    // Seed an older task that stored a CLI speed and a resolved model alias.
    check(
        fixture
            .start(task, &["--speed", "priority"])
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(fixture.state(task)["options"]["speedOverride"], "fast");

    let mut config = matou_native_core::dispatch_roles::DispatchRolesConfig::default();
    config.roles[0].model = "terra".into();
    config.roles[0].effort = "medium".into();
    fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();
    let watch = check(
        fixture
            .command()
            .args([
                "send",
                task,
                "--speed",
                "ultrafast",
                "--model",
                "best",
                "--effort",
                "low",
                "--message",
            ])
            .arg(&fixture.brief)
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .env("CODEX_SERVICE_TIER", "ultrafast")
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(
        watch
            .matches("已忽略 --speed：以码头派活设置为准（速度 标准）")
            .count(),
        1
    );
    let state = fixture.state(task);
    assert!(state["options"].get("speedOverride").is_none());
    assert_eq!(state["options"]["modelRequest"], "best");
    assert_eq!(state["options"]["model"], "gpt-6.3-astra");
    assert_eq!(state["options"]["effort"], "low");
    assert_codex_speed(&fixture, task, "default", "标准");

    config.roles[0].speed = Some("ultrafast".into());
    fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();
    check(
        fixture
            .command()
            .args(["resume", task, "--speed", "default", "--message"])
            .arg(&fixture.brief)
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap(),
        0,
    );
    let state = fixture.state(task);
    assert_eq!(state["options"]["modelRequest"], "best");
    assert_eq!(state["options"]["effort"], "low");
    assert!(state["options"].get("speedOverride").is_none());
    assert_codex_speed(&fixture, task, "ultrafast", "超快");

    fs::remove_file(&roles).unwrap();
    check(
        fixture
            .command()
            .args(["send", task, "--speed", "fast", "--message"])
            .arg(&fixture.brief)
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap(),
        0,
    );
    let state = fixture.state(task);
    assert!(state["options"].get("speedFromRoles").is_none());
    assert!(state["options"].get("rolesAuthoritative").is_none());
    assert_eq!(state["options"]["speedOverride"], "fast");
    assert_codex_speed(&fixture, task, "fast", "快速");
}

#[test]
fn codex_without_roles_keeps_cli_and_environment_precedence() {
    let fixture = codex_dispatch_roles_fixture();
    let missing_roles = fixture.base.join("dispatch-roles.json");
    for (task, flags, tier, label) in [
        (
            "explicit",
            &["--model", "best", "--effort", "low", "--speed", "priority"][..],
            "fast",
            "快速",
        ),
        (
            "explicit-default",
            &["--speed", "default"],
            "default",
            "标准",
        ),
        ("environment", &[], "ultrafast", "超快"),
    ] {
        let watch = check(
            fixture
                .start(task, flags)
                .env("MATOU_FOREMAN_ROLES_FILE", &missing_roles)
                .env("CODEX_SERVICE_TIER", "ultrafast")
                .output()
                .unwrap(),
            0,
        );
        assert!(!watch.contains("已忽略"));
        assert_codex_speed(&fixture, task, tier, label);
    }
    let state = fixture.state("explicit");
    assert_eq!(state["options"]["modelRequest"], "best");
    assert_eq!(state["options"]["model"], "gpt-6.3-astra");
    assert_eq!(state["options"]["effort"], "low");
    assert_eq!(state["options"]["speedOverride"], "fast");

    let rejected = fixture
        .start("rejected", &["--speed", "flex"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("无效的 --speed"));
    assert!(!fixture.runs.join("rejected/state.json").exists());
}

fn codex_dispatch_roles_fixture() -> Fixture {
    Fixture::new(
        r#"
if [ "$1" = debug ]; then
  if [ -f "$FOREMAN_RUN_DIR/explicit/state.json" ]; then
    /bin/cat "$FOREMAN_RUN_DIR/explicit/state.json" > launch-state.json
  fi
  printf '%s\n' '{"models":[{"slug":"gpt-6.2-sol","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["high"]},{"slug":"gpt-6.3-astra","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["high","low"]},{"slug":"gpt-6.1-terra","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["high","low"]}]}'
  exit 0
fi
printf '%s\n' "$@" > actual-speed-argv.txt
printf '%s\n' '{"type":"thread.started","thread_id":"fixture-speed-thread"}'
printf '%s\n' '{"type":"turn.completed"}'
"#,
    )
}

fn assert_codex_speed(fixture: &Fixture, task: &str, tier: &str, label: &str) {
    assert!(
        read(fixture.cwd.join("actual-speed-argv.txt"))
            .lines()
            .any(|arg| arg == format!("service_tier={}", json!(tier)))
    );
    let indicator: Value = serde_json::from_str(&read(
        fixture
            .base
            .join("agent-status")
            .join(format!("codex-{task}.json")),
    ))
    .unwrap();
    assert!(indicator["label"].as_str().unwrap().contains(label));
}

#[test]
fn dsh_uses_selected_provider_from_desktop_without_copying_credentials() {
    let fixture = Fixture::new(
        r#"
printf '%s\n' '{"type":"final","reason":{"kind":"completed"},"text":"ok"}'
"#,
    );
    let profile = fixture.base.join(".dsh/profiles/desktop");
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("cordis.patch.yml"),
        "- id: llm-pi-ai\n  config:\n    providers:\n      opencode-go: {apiKeyEnv: OPENCODE_GO_API_KEY}\n").unwrap();
    let mut config = matou_native_core::dispatch_roles::DispatchRolesConfig::default();
    config.roles[1].enabled = true;
    config.roles[1].model = "opencode-go/example-model".into();
    config.roles[1].effort = "medium".into();
    let roles = fixture.base.join("dispatch-roles.json");
    fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();
    check(
        fixture
            .start("go-task", &["--agent", "dsh"])
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .env("OPENCODE_GO_API_KEY", "private-fixture-value")
            .output()
            .unwrap(),
        0,
    );
    let patch = read(fixture.runs.join("go-task/dsh.patch.yml"));
    assert!(patch.contains(r#"provider: "opencode-go""#));
    assert!(patch.contains(r#"model: "example-model""#));
    assert!(patch.contains(r#"reasoningEffort: "medium""#));
    assert!(patch.contains("OPENCODE_GO_API_KEY"));
    assert!(!patch.contains("private-fixture-value"));
    assert_eq!(
        fixture.state("go-task")["options"]["model"],
        config.roles[1].model
    );

    fs::write(profile.join("cordis.patch.yml"), "[]").unwrap();
    let output = fixture
        .start("removed", &["--agent", "dsh"])
        .env("MATOU_FOREMAN_ROLES_FILE", roles)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        fixture
            .state("removed")
            .to_string()
            .contains("提供商已不可用")
    );
    assert!(!fixture.runs.join("removed/dsh.patch.yml").exists());
}

#[test]
fn dsh_retries_a_transient_error_and_passes_the_thread_to_the_next_worker() {
    let fixture = Fixture::new(
        r#"
printf '%s\n' "$@" > "actual-argv$([ -f attempt-first ] && printf '%s' '-second').txt"
while IFS= read -r line; do :; done
if [ ! -f attempt-first ]; then
  printf '%s' yes > attempt-first
  printf '%s\n' '{"type":"session","sessionId":"fixture-dsh-thread"}' '{"type":"error","message":"network disconnected"}'
  exit 1
fi
printf '%s\n' '{"type":"final","reason":{"kind":"completed"},"text":"DSH 已完成。 我自己做的决定：无。"}'
"#,
    );
    let task = "示例-dsh";
    let watch = check(
        fixture
            .start(
                task,
                &[
                    "--agent",
                    "dsh",
                    "--model",
                    "pro",
                    "--effort",
                    "max",
                    "--retries",
                    "1",
                    "--backoff",
                    "0",
                    "--sandbox",
                ],
            )
            .output()
            .unwrap(),
        0,
    );
    assert!(watch.contains("繁忙或断线：network disconnected"));
    assert!(watch.contains("DSH 已完成"));
    let state = fixture.state(task);
    assert_eq!(state["options"]["model"], "deepseek-v4-pro");
    assert_eq!(state["turns"][0]["result"], "retryable");
    assert_eq!(state["turns"][1]["result"], "completed");
    assert_eq!(state["turns"][1]["resume"], true);
    let args = read(fixture.cwd.join("actual-argv-second.txt"));
    assert!(args.contains("--profile\nheadless"));
    assert!(args.contains("--permission-mode\nworkspace-write"));
    assert!(args.contains("--session-id\nfixture-dsh-thread"));
    let patch = read(fixture.runs.join(task).join("dsh.patch.yml"));
    assert!(patch.contains("model: \"deepseek-v4-pro\""));
    assert!(patch.contains("reasoningEffort: \"max\""));
}

#[test]
fn antigravity_uses_dynamic_model_and_finishes_if_success_arrives_before_process_exit() {
    let fixture = Fixture::new(
        r#"
if [ "$1" = models ]; then
  printf '%s\n' 'gemini-3.1-hydrogen-high' 'gemini-3.5-hydrogen-high'
  exit 0
fi
printf '%s\n' "$@" > actual-argv.txt
printf '%s\n' '{"event":"init","conversation_id":"fixture-agy-conversation"}'
printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","response":"我自己做的决定：无。"}}'
exec /bin/sleep 45
"#,
    );
    let task = "示例-agy";
    let output = fixture
        .start(
            task,
            &[
                "--agent",
                "agy",
                "--model",
                "hydrogen",
                "--effort",
                "high",
                "--sandbox",
            ],
        )
        .env("FOREMAN_AGY_RESULT_EXIT_MS", "30")
        .output()
        .unwrap();
    let watch = check(output, 0);
    assert!(watch.contains("hydrogen → gemini-3.5-hydrogen-high"));
    let state = fixture.state(task);
    assert_eq!(state["threadId"], "fixture-agy-conversation");
    assert_eq!(state["status"], "completed");
    let args = read(fixture.cwd.join("actual-argv.txt"));
    assert!(args.contains("--model\ngemini-3.5-hydrogen-high"));
    assert!(args.contains("--sandbox"));
    assert!(args.contains("--output-format\nstream-json"));
}

#[test]
fn start_is_serialized_and_stop_cancels_a_detached_worker() {
    let fixture = Fixture::new(
        r#"
printf '%s\n' '{"type":"session","sessionId":"fixture-stop-thread"}'
printf '%s\n' "$$" > actual-pid.txt
exec /bin/sleep 45
"#,
    );
    let task = "示例-stop";
    let launch = || {
        fixture
            .start(task, &["--agent", "dsh", "--no-watch"])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let a = launch();
    let b = launch();
    let mut results = [a.wait_with_output().unwrap(), b.wait_with_output().unwrap()];
    results.sort_by_key(|out| out.status.code());
    assert_eq!(results[0].status.code(), Some(0));
    assert_eq!(results[1].status.code(), Some(1));
    assert!(String::from_utf8_lossy(&results[1].stderr).contains("already exists"));
    let state = fixture.wait_state(task, "running");
    assert_eq!(state["turns"].as_array().unwrap().len(), 1);
    assert!(state["supervisorPid"].as_u64().is_some());
    fixture.run(&["stop", task], 0);
    let stopped = fixture.state(task);
    assert_eq!(stopped["status"], "stopped");
    assert_eq!(stopped["turns"][0]["result"], "stopped");
    assert_eq!(stopped["pid"], Value::Null);
    assert!(fixture.run(&["watch", task], 5).contains("已手动停止"));
}

#[test]
fn start_reports_missing_agent_config_conflicts_and_watchdog_codes() {
    let fixture = Fixture::new(
        r#"
printf '%s\n' '{"type":"session","sessionId":"fixture-timeout-thread"}'
exec /bin/sleep 45
"#,
    );
    let missing = fixture
        .start("测试-缺少", &["--agent", "dsh"])
        .env("DSH_BIN", "missing-fixture-cli")
        .output()
        .unwrap();
    assert!(check(missing, 2).contains("未找到 dsh CLI"));
    assert_eq!(fixture.state("测试-缺少")["turns"][0]["result"], "fatal");
    fs::create_dir_all(fixture.base.join(".codex")).unwrap();
    fs::write(
        fixture.base.join(".codex/config.toml"),
        "model_instructions_file = \"test-override.md\"\n",
    )
    .unwrap();
    let rejected = fixture.start("测试-拒绝", &[]).output().unwrap();
    assert_eq!(rejected.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("自定义指令文件"));
    assert!(!fixture.runs.join("测试-拒绝/state.json").exists());

    let timeout = check(
        fixture
            .start("测试-超时", &["--agent", "dsh", "--max-min", "0.005"])
            .output()
            .unwrap(),
        4,
    );
    assert!(timeout.contains("超时停下"));
    let stalled = check(
        fixture
            .start(
                "测试-卡住",
                &["--agent", "dsh", "--idle-min", "0.005", "--retries", "0"],
            )
            .output()
            .unwrap(),
        3,
    );
    assert!(stalled.contains("连续"));
    assert_eq!(fixture.state("测试-卡住")["turns"][0]["result"], "stalled");
}

#[test]
fn config_and_models_show_effective_values_and_reuse_the_model_cache() {
    let fixture = Fixture::new(
        r#"
printf '%s\n' '{"models":[{"slug":"gpt-6.2-sol","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["high"]}]}'
"#,
    );
    let defaults = fixture.base.join("config.json");
    let empty: Value = serde_json::from_str(&fixture.run(&["config"], 0)).unwrap();
    assert_eq!(empty["exists"], false);
    assert_eq!(empty["defaults"]["agent"], "codex");

    fs::write(
        &defaults,
        r#"{"version":1,"defaults":{"agent":"dsh","effort":"xhigh","retries":2,"unknown":true}}"#,
    )
    .unwrap();
    let configured: Value = serde_json::from_str(&fixture.run(&["config"], 0)).unwrap();
    assert_eq!(configured["exists"], true);
    assert_eq!(configured["defaults"]["agent"], "dsh");
    assert_eq!(configured["defaults"]["effort"], "high");
    assert_eq!(configured["defaults"]["retries"], 2);
    let ignored = configured["ignored"].as_array().unwrap();
    assert!(
        ignored
            .iter()
            .any(|notice| notice.as_str().unwrap().contains("DSH 不支持"))
    );
    assert!(
        ignored
            .iter()
            .any(|notice| notice.as_str().unwrap().contains("unknown"))
    );

    let first = fixture.run(&["models", "--model", "SOL", "--effort", "high"], 0);
    assert!(first.contains("gpt-6.2-sol\t主力\t6.2\t是\tlist"));
    assert!(first.contains("刚刚解析"));
    let cached = check(
        fixture
            .command()
            .args(["models", "--model", "sol"])
            .env("CODEX_BIN", "no-codex-installed-here")
            .output()
            .unwrap(),
        0,
    );
    assert!(cached.contains("sol → gpt-6.2-sol"));
    assert!(cached.contains("来自缓存"));
}

#[cfg(target_os = "macos")]
#[test]
fn macos_network_activity_prevents_a_false_stall_during_silent_generation() {
    let fixture = Fixture::new(
        r#"
printf '%s\n' '{"type":"session","sessionId":"fixture-network-thread"}'
/bin/sleep 7
printf '%s\n' '{"type":"final","reason":{"kind":"completed"},"text":"完成。 我自己做的决定：无。"}'
"#,
    );
    let nettop = fixture.base.join("系统 nettop 夹具");
    fs::write(
        &nettop,
        r#"#!/bin/sh
marker="$HOME/sample-published"
if [ -f "$marker" ]; then
  bytes=8192
else
  : > "$marker"
  bytes=0
fi
printf '%s\n' 'time,bytes_in,'
while [ "$#" -gt 0 ]; do
  if [ "$1" = -p ]; then
    shift
    printf 'fixture.%s,%s,\n' "$1" "$bytes"
  fi
  shift
done
"#,
    )
    .unwrap();
    fs::set_permissions(&nettop, fs::Permissions::from_mode(0o755)).unwrap();
    let output = fixture
        .start(
            "示例-静默输出",
            &[
                "--agent",
                "dsh",
                "--warn-min",
                "0.025",
                "--idle-min",
                "0.1",
                "--retries",
                "0",
            ],
        )
        .env("FOREMAN_NETTOP", nettop)
        .output()
        .unwrap();
    let watch = check(output, 0);
    assert!(watch.contains("没有动静（网络也没有数据）"));
    assert!(watch.contains("恢复活动：生成中"));
    assert!(watch.contains("已交付，待验收"));
}

#[test]
fn active_cli_switch_invalidates_fresh_aliases_even_on_rollback() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new("exit 99");
    let package = fixture.base.join(".codex/packages/app-server-daemon");
    let current = package.join("current");
    for version in ["6.2", "6.3"] {
        let bin = package.join(version).join("bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("codex");
        let models = json!({"models":[{"slug":format!("gpt-{version}-astra"),"visibility":"list","supported_in_api":true,"supported_reasoning_levels":["high"]}]});
        fs::write(&exe, format!("#!/bin/sh\necho '{models}'\n")).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
    }
    for version in ["6.2", "6.3", "6.2"] {
        symlink(version, &current).unwrap();
        let models = || {
            check(
                fixture
                    .command()
                    .env_remove("CODEX_BIN")
                    .args(["models", "--model", "best"])
                    .output()
                    .unwrap(),
                0,
            )
        };
        let first = models();
        assert!(
            first.contains(&format!("best → gpt-{version}-astra")),
            "{first}"
        );
        assert!(first.contains("刚刚解析"));
        assert!(models().contains("来自缓存"));
        fs::remove_file(&current).unwrap();
    }
}

#[test]
fn codex_model_notice_tracks_the_latest_resolution_without_interfering_with_dispatch() {
    let mut fixture = Fixture::new(
        r#"
if [ "$1" = debug ]; then
  printf '%s\n' '{"models":[{"slug":"gpt-6.2-astra","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["medium"]},{"slug":"gpt-6.1-terra","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["medium"]}]}'
  exit 0
fi
printf '%s\n' '{"type":"thread.started","thread_id":"notice-thread"}'
printf '%s\n' '{"type":"turn.completed"}'
"#,
    );
    let bin = fixture.base.join("bin/codex.js");
    fs::create_dir(bin.parent().unwrap()).unwrap();
    fs::rename(&fixture.bin, &bin).unwrap();
    fixture.bin = bin;
    fs::write(
        fixture.base.join("package.json"),
        r#"{"name":"@openai/codex","version":"0.169.1"}"#,
    )
    .unwrap();
    let root = fixture.base.join(".matou");
    fs::create_dir(&root).unwrap();
    let roles = root.join("dispatch-roles.json");
    let catalog = root.join("dispatch-model-catalog.json");
    let snapshot = root.join("foreman-model-resolution.json");
    let write_catalog = |model: &str| {
        let row = |value, slug| {
            json!({
                "value":value, "group":"", "label":value, "efforts":["medium"],
                "resolved_models":{"medium":slug}
            })
        };
        fs::write(
            &catalog,
            json!({"refreshedAt":1,"agy":[],"codex":[
                row("best",model),row("terra","gpt-6.2-terra")
            ]})
            .to_string(),
        )
        .unwrap();
    };
    let start = |task: &str, managed: bool, warn: bool| {
        let mut command = fixture.start(task, &["--model", "best", "--effort", "medium"]);
        if managed {
            command.env("MATOU_FOREMAN_ROLES_FILE", &roles);
        }
        check(command.output().unwrap(), 0);
        let state = fixture.state(task);
        let feed = read(fixture.runs.join(task).join("feed.log"));
        assert_eq!(state["status"], "completed");
        assert_eq!(state["options"]["model"], "gpt-6.2-astra");
        let notice = state["modelNotice"].as_str();
        println!("{task} status={} modelNotice={notice:?}", state["status"]);
        assert_eq!(notice.is_some(), warn);
        assert_eq!(feed.matches("⚠ 设置页显示").count(), usize::from(warn));
        if let Some(message) = notice {
            assert!(feed.contains(message));
            assert!(fixture.run(&["status", task], 0).contains(message));
            for part in [
                "本次派活",
                "gpt-6.2-astra",
                "不认识 gpt-6.3-astra",
                "0.169.1",
                "CODEX_BIN",
            ] {
                assert!(message.contains(part));
            }
        }
    };
    start("missing", true, false);
    fs::write(&catalog, "{").unwrap();
    start("broken", true, false);
    write_catalog("gpt-6.3-astra");
    start("different", true, true);
    let last = || {
        let value: Value = serde_json::from_str(&read(&snapshot)).unwrap();
        println!("snapshot={value}");
        value
    };
    let mismatch = last();
    assert_eq!(mismatch["mismatch"], true);
    assert_eq!(mismatch["terraModel"], "gpt-6.1-terra");
    assert_eq!(mismatch["terraMismatch"], true);
    write_catalog("gpt-6.2-astra");
    check(
        fixture
            .command()
            .args(["resume", "different", "--message"])
            .arg(&fixture.brief)
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap(),
        0,
    );
    assert!(fixture.state("different").get("modelNotice").is_none());
    assert_eq!(last()["mismatch"], false);
    start("same", true, false);
    write_catalog("gpt-6.3-astra");
    start("standalone", false, true);
    assert_eq!(last()["mismatch"], false);
    fs::remove_file(&snapshot).unwrap();
    fs::create_dir(&snapshot).unwrap();
    start("unwritable", true, true);
}

#[test]
fn project_materials_follow_the_task_across_directories_and_rounds() {
    let fixture = Fixture::new(
        r#"
while [ "$#" -gt 0 ]; do
  if [ "$1" = "-o" ]; then shift; reply=$1; fi
  shift
done
/bin/cat >/dev/null
printf '报告' > "$reply"
printf '%s\n' '{"type":"thread.started","thread_id":"history"}' '{"type":"turn.completed"}'
"#,
    );
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(&fixture.cwd)
            .args(args)
            .output()
            .unwrap()
    };
    check(git(&["init", "-q"]), 0);
    let sub = fixture.cwd.join("子目录");
    fs::create_dir(&sub).unwrap();
    let run = |args: &[&str], code| {
        check(
            fixture
                .command()
                .env_remove("FOREMAN_RUN_DIR")
                .env("PATH", std::env::var_os("PATH").unwrap())
                .args(args)
                .output()
                .unwrap(),
            code,
        )
    };
    let brief = fixture.brief.to_str().unwrap();
    let start = [
        "start",
        "检查",
        "--cd",
        sub.to_str().unwrap(),
        "--brief",
        brief,
        "--model",
        "explicit-model",
    ];
    run(&start, 0);
    let task = fixture.cwd.join(".agent-foreman/检查");
    let private = fixture.base.join(".agent-foreman/runs/检查");
    assert!(private.join("state.json").is_file());
    assert!(task.join("briefs/run-1.prompt.md").is_file());
    assert!(task.join("logs/turn-1.events.jsonl").is_file());
    assert_eq!(read(task.join("reports/turn-1.last.txt")), "报告");
    assert!(!task.join("state.json").exists());
    assert!(!fixture.cwd.join(".gitignore").exists());
    assert!(check(git(&["status", "--porcelain"]), 0).is_empty());
    run(&start, 1);
    run(&["review", "检查", "1", "rework", "--message", brief], 0);
    assert!(task.join("reviews/turn-1.json").is_file());
    run(&["send", "检查", "--message", brief], 0);
    assert!(read(task.join("briefs/turn-2.prompt.md")).contains("上轮验收反馈"));
    assert!(run(&["status", "检查"], 0).contains("artifactsDir"));
    assert_eq!(
        read(fixture.cwd.join(".git/info/exclude"))
            .matches("/.agent-foreman/")
            .count(),
        1
    );
}

#[test]
fn disabled_and_nested_dispatch_stop_before_any_cli_probe_or_turn_write() {
    let fixture = codex_dispatch_roles_fixture();
    check(fixture.start("prior", &[]).output().unwrap(), 0);
    let before = fixture.state("prior");
    fs::write(
        &fixture.bin,
        "#!/bin/sh\necho probe >> \"$HOME/probes\"\nexit 1\n",
    )
    .unwrap();
    let roles = fixture.base.join("dispatch-roles.json");
    for (depth, disabled, reason) in [
        ("1", false, "执行者"),
        ("2", false, "执行者"),
        ("invalid", false, "执行者"),
        ("", true, "停用"),
    ] {
        let mut config = matou_native_core::dispatch_roles::DispatchRolesConfig::default();
        config.allow_sub_dispatch = true;
        for role in &mut config.roles {
            role.enabled = !disabled;
        }
        fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();
        for verb in ["start", "send", "resume", "models"] {
            let mut cmd = match verb {
                "start" => fixture.start("blocked", &["--agent", "codex"]),
                _ => fixture.command(),
            };
            match verb {
                "models" => {
                    cmd.args(["models", "--refresh-models"]);
                }
                "start" => {}
                _ => {
                    cmd.args([verb, "prior", "--message"]).arg(&fixture.brief);
                }
            }
            let out = cmd
                .env("MATOU_FOREMAN_ROLES_FILE", &roles)
                .env("MATOU_FOREMAN_DEPTH", depth)
                .output()
                .unwrap();
            let error = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success() && error.contains(reason),
                "{verb}: {error}"
            );
        }
    }
    let legacy = fixture
        .start("legacy", &["--agent", "dsh"])
        .env("MATOU_FOREMAN_DEPTH", "1")
        .env("MATOU_FOREMAN_PARENT_AGENT", "codex")
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&legacy.stderr).contains("执行者"));
    assert!(!fixture.base.join("probes").exists());
    assert!(!fixture.runs.join("blocked").exists());
    assert_eq!(fixture.state("prior"), before);
}

#[test]
fn start_and_send_forward_images_to_codex_and_clear_on_next_turn() {
    let fixture = Fixture::new(
        r#"
if [ "$1" = debug ]; then
  printf '%s\n' '{"models":[{"slug":"gpt-6.2-sol","visibility":"list","supported_in_api":true,"supported_reasoning_levels":[{"effort":"high"}]}]}'
  exit 0
fi
round=1
if [ -f round.count ]; then round=$(($(/bin/cat round.count) + 1)); fi
printf '%s' "$round" > round.count
printf '%s\n' "$@" > "argv-$round.txt"
/bin/cat > "prompt-$round.txt"
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then shift; out=$1; fi
  shift
done
printf '%s\n' '{"type":"thread.started","thread_id":"img-thread-1"}'
printf '第 %s 轮完成\n' "$round" > "$out"
printf '%s\n' '{"type":"turn.completed"}'
"#,
    );
    let img_dir = fixture.base.join("参考 截图");
    fs::create_dir_all(&img_dir).unwrap();
    let img1 = img_dir.join("shot-1.png");
    let img2 = img_dir.join("shot-2.png");
    let img3 = img_dir.join("shot-3.png");
    for img in [&img1, &img2, &img3] {
        fs::write(img, b"fake-png-bytes").unwrap();
    }

    // Reject missing image before creating state.json.
    let bad = fixture
        .start("图-失败", &["--image", "/nonexistent/missing.png"])
        .output()
        .unwrap();
    assert_eq!(bad.status.code(), Some(1));
    assert!(!fixture.runs.join("图-失败/state.json").exists());

    // Turn 1: two images passed on start.
    check(
        fixture
            .start(
                "图-透传",
                &[
                    "--model",
                    "gpt-6.2-sol",
                    "--image",
                    img1.to_str().unwrap(),
                    "--image",
                    img2.to_str().unwrap(),
                ],
            )
            .output()
            .unwrap(),
        0,
    );
    let argv1 = read(fixture.cwd.join("argv-1.txt"));
    let prompt1 = read(fixture.cwd.join("prompt-1.txt"));
    assert!(argv1.contains(&format!("-i\n{}", img1.canonicalize().unwrap().display())), "{argv1}");
    assert!(argv1.contains(&format!("-i\n{}", img2.canonicalize().unwrap().display())), "{argv1}");
    assert!(argv1.contains(&format!("--add-dir\n{}", img_dir.canonicalize().unwrap().display())), "{argv1}");
    assert!(prompt1.contains("## 本轮附图"), "{prompt1}");
    assert!(prompt1.contains("shot-1.png") && prompt1.contains("shot-2.png"), "{prompt1}");
    let state1 = fixture.state("图-透传");
    assert_eq!(state1["turns"][0]["images"].as_array().unwrap().len(), 2);

    // Turn 2: send with a single new image (must place -i after resume, before thread_id).
    check(
        fixture
            .command()
            .args(["send", "图-透传", "--message"])
            .arg(&fixture.brief)
            .args(["--image", img3.to_str().unwrap()])
            .output()
            .unwrap(),
        0,
    );
    let argv2 = read(fixture.cwd.join("argv-2.txt"));
    let img3_real = img3.canonicalize().unwrap();
    let expected_resume_seq = format!("resume\n-i\n{}\nimg-thread-1\n-", img3_real.display());
    assert!(argv2.contains(&expected_resume_seq), "{argv2}");
    assert!(!argv2.contains("shot-1.png"), "{argv2}");

    // Turn 3: send without --image must NOT resend previous images.
    check(
        fixture
            .command()
            .args(["send", "图-透传", "--message"])
            .arg(&fixture.brief)
            .output()
            .unwrap(),
        0,
    );
    let argv3 = read(fixture.cwd.join("argv-3.txt"));
    let prompt3 = read(fixture.cwd.join("prompt-3.txt"));
    assert!(!argv3.contains("\n-i\n"), "{argv3}");
    assert!(!prompt3.contains("## 本轮附图"), "{prompt3}");
}

#[test]
fn role_flag_dispatches_shared_agent_roles_independently_and_injects_role_prompt() {
    let fixture = Fixture::new(
        r#"
if [ "$1" = debug ]; then
  printf '%s\n' '{"models":[{"slug":"gpt-6.2-sol","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["medium","high"]},{"slug":"gpt-6.3-astra","visibility":"list","supported_in_api":true,"supported_reasoning_levels":["high","xhigh"]}]}'
  exit 0
fi
printf '%s\n' "$@" > actual-argv.txt
/bin/cat > actual-prompt.txt
out=""
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then shift; out=$1; fi
  shift
done
printf '%s\n' '{"type":"thread.started","thread_id":"role-thread-1"}'
if [ -n "$out" ]; then printf '角色验收完成\n' > "$out"; fi
printf '%s\n' '{"type":"turn.completed"}'
"#,
    );
    let mut config = matou_native_core::dispatch_roles::DispatchRolesConfig::default();
    // Two roles sharing codex with completely distinct models, efforts, speeds and role texts.
    config.roles[0].model = "sol".into();
    config.roles[0].effort = "medium".into();
    config.roles[0].speed = Some("default".into());
    config.roles[0].role = "后端架构与核心功能开发。".into();
    config.roles[2].model = "astra".into();
    config.roles[2].effort = "xhigh".into();
    config.roles[2].speed = Some("fast".into());
    config.roles[2].role = "只读独立审查，专挑边界反例，不改业务代码。".into();
    config.roles[3].enabled = false;
    let roles = fixture.base.join("dispatch-roles.json");
    fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();

    // 1. Dispatch by Chinese role name -> resolves to astra + xhigh + fast and injects role prompt.
    check(
        fixture
            .start("审-按名称", &["--role", "独立审核"])
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap(),
        0,
    );
    let argv_review = read(fixture.cwd.join("actual-argv.txt"));
    assert!(argv_review.contains("-m\ngpt-6.3-astra"), "{argv_review}");
    assert!(argv_review.contains("model_reasoning_effort=\"xhigh\""), "{argv_review}");
    assert!(argv_review.contains("service_tier=\"fast\""), "{argv_review}");
    let prompt_review = read(fixture.cwd.join("actual-prompt.txt"));
    assert!(
        prompt_review.contains("## 本轮担任岗位：独立审核（由 Codex · gpt-6.3-astra · xhigh 执行）"),
        "{prompt_review}"
    );
    assert!(
        prompt_review.contains("- 岗位职责与准则：只读独立审查，专挑边界反例，不改业务代码。"),
        "{prompt_review}"
    );
    let state_review = fixture.state("审-按名称");
    assert_eq!(state_review["roleId"], "review");
    assert_eq!(state_review["roleName"], "独立审核");
    assert_eq!(state_review["roleText"], "只读独立审查，专挑边界反例，不改业务代码。");

    // 2. Dispatch dev role on same codex agent -> resolves to sol + medium + default independently.
    check(
        fixture
            .start("开-按ID", &["--role", "dev"])
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap(),
        0,
    );
    let argv_dev = read(fixture.cwd.join("actual-argv.txt"));
    assert!(argv_dev.contains("-m\ngpt-6.2-sol"), "{argv_dev}");
    assert!(argv_dev.contains("model_reasoning_effort=\"medium\""), "{argv_dev}");
    assert!(argv_dev.contains("service_tier=\"default\""), "{argv_dev}");
    let prompt_dev = read(fixture.cwd.join("actual-prompt.txt"));
    assert!(prompt_dev.contains("## 本轮担任岗位：主力开发"), "{prompt_dev}");
    assert!(prompt_dev.contains("后端架构与核心功能开发。"), "{prompt_dev}");

    // 3. Updating the role's text refreshes on send; deleting the role preserves existing roleText.
    config.roles[2].role = "更新后的审查准则：必须附复现步骤。".into();
    fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();
    check(
        fixture
            .command()
            .args(["send", "审-按名称", "--role", "独立审核", "--message"])
            .arg(&fixture.brief)
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap(),
        0,
    );
    let prompt_updated = read(fixture.cwd.join("actual-prompt.txt"));
    assert!(prompt_updated.contains("更新后的审查准则：必须附复现步骤。"), "{prompt_updated}");

    // Switching --role on send must be rejected.
    let switch_err = fixture
        .command()
        .args(["send", "审-按名称", "--role", "主力开发", "--message"])
        .arg(&fixture.brief)
        .env("MATOU_FOREMAN_ROLES_FILE", &roles)
        .output()
        .unwrap();
    assert_eq!(switch_err.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&switch_err.stderr).contains("不能更换 --role"));

    // Deleting the role from config does not overwrite the ongoing task's role with another role.
    config.roles.retain(|r| r.id != "review");
    fs::write(&roles, serde_json::to_vec(&config).unwrap()).unwrap();
    check(
        fixture
            .command()
            .args(["send", "审-按名称", "--message"])
            .arg(&fixture.brief)
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap(),
        0,
    );
    assert_eq!(fixture.state("审-按名称")["roleName"], "独立审核");
    assert_eq!(
        fixture.state("审-按名称")["roleText"],
        "更新后的审查准则：必须附复现步骤。"
    );

    // 4. Reject disabled role, unknown role, and conflicting --role + --agent.
    for (task, flags, expected) in [
        ("拒-停用", &["--role", "点名攻坚"][..], "停用"),
        ("拒-未知", &["--role", "不存在岗位"][..], "未找到岗位"),
        ("拒-冲突", &["--role", "主力开发", "--agent", "dsh"][..], "冲突"),
    ] {
        let out = fixture
            .start(task, flags)
            .env("MATOU_FOREMAN_ROLES_FILE", &roles)
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(expected),
            "{task}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(!fixture.runs.join(task).join("state.json").exists());
    }
}
