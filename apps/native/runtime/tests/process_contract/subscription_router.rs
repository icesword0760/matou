use super::*;
use matou_native_core::{
    hierarchy::session_environment::Target,
    sessions::{claude_binding, save_claude_time_zone},
};
use matou_native_runtime::{
    egress_probe::Family,
    host::{EnvironmentChangeResult, ForkPlacement, ForkWorktreeMode, RecoveryState},
    protocol::{ProviderSettingsReply, ProviderSettingsResult},
};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const CODEX_ID: &str = "codex-subscription-fixture";
const ANTIGRAVITY_ID: &str = "antigravity-subscription-fixture";
const CODEX_REF: &str = "codex + fixture.json";
const ANTIGRAVITY_REF: &str = "antigravity-fixture.json";
const PARENT: &str = "subscription-parent";

struct Fixture {
    root: tempfile::TempDir,
    cli: PathBuf,
    router: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self> {
        // The host uses a Unix socket beneath this root. Deep worktree paths
        // can exceed SUN_LEN even before the fixture appends its data folder.
        // Prefer the canonical short directory so card cwd comparisons agree.
        let base = ["/private/tmp", "/tmp"]
            .into_iter()
            .find(|path| Path::new(path).is_dir())
            .context("No short temporary directory")?;
        let root = tempfile::tempdir_in(base)?;
        let router = root.path().join("router-fixture");
        fs::write(&router, include_str!("../fixtures/subscription-router.py"))?;
        fs::set_permissions(&router, fs::Permissions::from_mode(0o700))?;
        let cli = root.path().join("claude-subscription-fixture");
        fs::write(
            &cli,
            r#"#!/bin/sh
set -eu
case "$*" in
  *--fork-session*) phase=fork ;;
  *'--permission-mode plan'*) phase=permission ;;
  *--resume*) phase=resume ;;
  *) phase=initial ;;
esac
[ "$ANTHROPIC_API_KEY" = matou-local-role-gateway ]
[ -z "${ANTHROPIC_AUTH_TOKEN-}" ]
[ -z "${CLAUDE_CODE_OAUTH_TOKEN-}" ]
printf '%s\n' "$ANTHROPIC_BASE_URL" "${TZ-}" "$ANTHROPIC_DEFAULT_OPUS_MODEL" "$ANTHROPIC_DEFAULT_FABLE_MODEL" "$ANTHROPIC_DEFAULT_SONNET_MODEL" "$ANTHROPIC_DEFAULT_HAIKU_MODEL" "$@" > "$0.$phase"
if [ ! -e "$0.skip-messages" ]; then
    for model in "$ANTHROPIC_DEFAULT_OPUS_MODEL" "$ANTHROPIC_DEFAULT_FABLE_MODEL" "$ANTHROPIC_DEFAULT_SONNET_MODEL" "$ANTHROPIC_DEFAULT_HAIKU_MODEL"; do
        /usr/bin/curl --silent --fail --max-time 8 --noproxy '*' \
            -H 'Content-Type: application/json' --data "{\"model\":\"$model\",\"fixture\":\"pty-$phase\"}" \
            "$ANTHROPIC_BASE_URL/v1/messages" >/dev/null
    done
fi
printf 'subscription %s ready\n' "$phase"
if [ "${PWD##*/}" = "subscription-worktree" ]; then
    printf 'subscription worktree ready\n'
fi
if [ -e "$0.reply-to-input" ]; then
    IFS= read -r prompt
    [ "$prompt" = "fixture prompt" ]
    model="$ANTHROPIC_DEFAULT_OPUS_MODEL"
    if [ "${1-}" = "--settings" ]; then shift 2; fi
    if [ "${1-}" = "--model" ]; then model="$2"; fi
    reply=$(/usr/bin/curl --silent --fail --max-time 8 --noproxy '*' \
        -H 'Content-Type: application/json' --data "{\"model\":\"$model\",\"fixture\":\"pty-first-turn\"}" \
        "$ANTHROPIC_BASE_URL/v1/messages")
    printf 'subscription reply %s\n' "$reply"
fi
exec /bin/sleep 60
"#,
        )?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
        Ok(Self { root, cli, router })
    }

    fn spawn(&self, trace: Option<&str>) -> Result<RuntimeChild> {
        self.spawn_with_shell(trace, Path::new("/bin/zsh"))
    }

    fn spawn_with_shell(&self, trace: Option<&str>, shell: &Path) -> Result<RuntimeChild> {
        RuntimeChild::spawn_configured_with(
            self.root.path(),
            &format!("PROMPT='{PROMPT} '\n"),
            shell,
            Some(&self.cli),
            |command| {
                command
                    .env("MATOU_MODEL_ROUTER_BIN", &self.router)
                    .env("NO_PROXY", "*")
                    .env("no_proxy", "*")
                    .env("TZ", "Asia/Shanghai")
                    .env_remove("ANTHROPIC_BASE_URL")
                    .env_remove("ANTHROPIC_API_KEY")
                    .env_remove("ANTHROPIC_AUTH_TOKEN")
                    .env_remove("CLAUDE_CODE_OAUTH_TOKEN");
                if let Some(trace) = trace {
                    command
                        .env_remove("MATOU_DISABLE_LIVE_EGRESS")
                        .env("MATOU_EGRESS_TRACE_BASE_URL", trace);
                }
            },
        )
    }

    fn launch(&self, host: &mut RuntimeChild, phase: &str) -> Result<Launch> {
        let marker = format!("subscription {phase} ready");
        let deadline = Instant::now() + TIMEOUT;
        let session = loop {
            match host
                .event(deadline, true)
                .with_context(|| format!("waiting for {phase} Claude CLI"))?
            {
                Event::Frame {
                    session_id, screen, ..
                } if screen_has_line(&screen, &marker)
                    && (phase != "initial" || session_id == host.session) =>
                {
                    break session_id;
                }
                Event::Recovery {
                    state: RecoveryState::Failed(error) | RecoveryState::StartFailed(error),
                    ..
                }
                | Event::NavigationFailed { message: error, .. }
                | Event::Diagnostic(error) => bail!("{phase} Claude CLI: {error}"),
                Event::Graph(value) if value["forkSessionResult"].get("error").is_some() => {
                    bail!("fork failed: {}", value["forkSessionResult"])
                }
                _ => {}
            }
        };
        let captured = fs::read_to_string(self.cli.with_extension(phase))?;
        let lines: Vec<_> = captured.lines().collect();
        let [
            url,
            tz,
            opus,
            fable,
            sonnet,
            haiku,
            "--settings",
            settings,
            args @ ..,
        ] = lines.as_slice()
        else {
            bail!("unexpected Claude CLI capture: {captured}");
        };
        let settings = PathBuf::from(settings);
        let config: Value = serde_json::from_slice(&fs::read(&settings)?)?;
        let env = &config["env"];
        assert_eq!(env["ANTHROPIC_BASE_URL"], *url);
        assert_eq!(env["ANTHROPIC_API_KEY"], "matou-local-role-gateway");
        assert_eq!(env["ANTHROPIC_AUTH_TOKEN"], "");
        assert_eq!(env["CLAUDE_CODE_OAUTH_TOKEN"], "");
        for (role, model) in [
            ("OPUS", opus),
            ("FABLE", fable),
            ("SONNET", sonnet),
            ("HAIKU", haiku),
        ] {
            assert_eq!(env[format!("ANTHROPIC_DEFAULT_{role}_MODEL")], *model);
        }
        assert_eq!(
            config["modelPicker"]["options"].as_array().unwrap().len(),
            4
        );
        for id in ["claude-fable-5", "claude-fable-5-2", "claude-fable-5-5"] {
            assert_eq!(config["modelOverrides"][id], *fable);
        }
        let keys = host.data.join("model-router/keys.json");
        if keys.exists() {
            let keys: Value = serde_json::from_slice(&fs::read(keys)?)?;
            for key in ["client", "management"] {
                let key = keys[key].as_str().unwrap();
                assert!(!captured.contains(key) && !config.to_string().contains(key));
            }
        }
        assert!(!config.to_string().contains(CODEX_REF));
        assert!(!config.to_string().contains(ANTIGRAVITY_REF));
        Ok(Launch {
            session,
            url: url::Url::parse(url)?,
            settings,
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            tz: (*tz).to_owned(),
            config,
        })
    }
}

struct Launch {
    session: String,
    url: url::Url,
    settings: PathBuf,
    args: Vec<String>,
    tz: String,
    config: Value,
}

fn model_catalog(ids: &[&str]) -> Vec<Value> {
    ids.iter()
        .map(|id| {
            json!({"id": id, "contextWindow": 600000, "maxOutputTokens": 32000,
        "supportedEfforts": ["high", "medium"]})
        })
        .collect()
}

fn row(id: &str, provider: &str, name: &str, index: &str, prefix: &str, fable: bool) -> Value {
    let opus = format!("{prefix}-opus");
    let sonnet = format!("{prefix}-sonnet");
    let haiku = format!("{prefix}-haiku");
    let fable_model = if provider == "antigravity" {
        "anthropic/claude-fable-5-2"
    } else {
        "codex-fable"
    };
    let mut mapping = json!({"opus": opus, "sonnet": sonnet, "haiku": haiku});
    if fable {
        mapping["fable"] = json!(fable_model);
    }
    let extra = format!("{prefix}-extra");
    let search = format!("{prefix}-search");
    let compact = format!("{prefix}-compact");
    json!({
        "id": id, "kind": "subscription", "cli": "claude-code", "name": prefix, "endpoint": "",
        "model": sonnet, "modelMapping": mapping,
        "effortMapping": {"opus": "high", "fable": "medium"}, "subscription": {
            "provider": provider, "credentialRef": {"name": name, "authIndex": index},
            "account": {"email": format!("{prefix}@test.invalid"), "status": "ready"},
            "modelMetadata": model_catalog(&[&opus, fable_model, &sonnet, &haiku, &extra, &search, &compact])
        }
    })
}

fn codex(fable: bool) -> Value {
    row(CODEX_ID, "codex", CODEX_REF, "c-index", "codex", fable)
}

fn antigravity() -> Value {
    row(
        ANTIGRAVITY_ID,
        "antigravity",
        ANTIGRAVITY_REF,
        "a-index",
        "agy",
        true,
    )
}

fn api() -> Value {
    json!({"id": "api", "name": "API placeholder", "cli": "claude-code",
        "endpoint": "http://127.0.0.1:1", "apiKey": "fixture-api-key", "model": "api-primary",
        "modelMapping": {"opus":"api-primary", "sonnet":"api-primary", "haiku":"api-primary"},
        "modelMetadata": model_catalog(&["api-primary"]) })
}

fn write_config(host: &RuntimeChild, active: &str, rows: &[Value]) -> Result<()> {
    fs::write(
        host.data.join("provider-config.json"),
        json!({
            "version": 1, "activeProviderIds": {"claude-code": active},
            "providers": {"claude-code": rows},
        })
        .to_string(),
    )?;
    Ok(())
}

fn credential(host: &RuntimeChild, row: &Value, models: &[&str]) -> Result<()> {
    let subscription = &row["subscription"];
    let files = host.data.join("model-router/credentials");
    fs::create_dir_all(&files)?;
    fs::write(
        files.join(subscription["credentialRef"]["name"].as_str().unwrap()),
        json!({
            "provider": subscription["provider"], "status": "active",
            "auth_index": subscription["credentialRef"]["authIndex"],
            "email": subscription["account"]["email"], "models": models
        })
        .to_string(),
    )?;
    Ok(())
}

fn settings(
    host: &mut RuntimeChild,
    command: Command,
    request_id: u64,
) -> Result<ProviderSettingsResult> {
    host.send(command)?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match host.event(deadline, true)? {
            Event::Graph(graph) if graph["providerSettingsResult"]["requestId"] == request_id => {
                return Ok(serde_json::from_value::<ProviderSettingsReply>(
                    graph["providerSettingsResult"].clone(),
                )?
                .result);
            }
            Event::Diagnostic(error) => bail!("settings worker: {error}"),
            _ => {}
        }
    }
}

fn activate(host: &mut RuntimeChild, id: &str, request_id: u64) -> Result<ProviderSettingsResult> {
    settings(
        host,
        Command::SetActiveProvider {
            request_id,
            cli: "claude-code".into(),
            id: id.into(),
        },
        request_id,
    )
}

fn router_events(host: &RuntimeChild, event: &str) -> Result<Vec<Value>> {
    let path = host.data.join("model-router/fixture-events.jsonl");
    let contents = fs::read_to_string(path).unwrap_or_default();
    Ok(contents
        .lines()
        .map(serde_json::from_str::<Value>)
        .collect::<serde_json::Result<Vec<_>>>()?
        .into_iter()
        .filter(|row| row["event"] == event)
        .collect())
}

fn gateway(launch: &Launch, body: Value, header: &str) -> Result<BufReader<TcpStream>> {
    gateway_http(launch, body, header, "1.1")
}

fn gateway_http(
    launch: &Launch,
    body: Value,
    header: &str,
    version: &str,
) -> Result<BufReader<TcpStream>> {
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, launch.url.port().unwrap()))?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    let body = body.to_string();
    write!(
        socket,
        "POST {}/v1/messages?fixture=1 HTTP/{version}\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nAuthorization: Bearer discard-me\r\n{header}\r\n{body}",
        launch.url.path(),
        body.len()
    )?;
    Ok(BufReader::new(socket))
}

fn response(mut socket: BufReader<TcpStream>) -> Result<(u16, String)> {
    let mut status = String::new();
    socket.read_line(&mut status)?;
    let status = status
        .split_ascii_whitespace()
        .nth(1)
        .context("HTTP status")?
        .parse()?;
    let mut rest = String::new();
    socket.read_to_string(&mut rest)?;
    Ok((status, rest))
}

fn request(launch: &Launch, model: &str, fixture: &str) -> Result<(u16, String)> {
    response(gateway(
        launch,
        json!({"model": model, "fixture": fixture}),
        "",
    )?)
}

fn assert_auth_error(
    (status, response): (u16, String),
    expected_status: u16,
    message: &str,
) -> Result<()> {
    assert_eq!(status, expected_status);
    let (headers, body) = response.split_once("\r\n\r\n").context("HTTP headers")?;
    assert!(headers.contains("content-type: application/json"));
    assert!(!headers.contains("content-encoding:"));
    assert!(!headers.contains("x-upstream:"));
    assert_eq!(
        serde_json::from_str::<Value>(body)?,
        json!({"type": "error", "error": {"type": "authentication_error", "message": message}})
    );
    Ok(())
}

fn english_subscription_launch() -> Result<(Fixture, RuntimeChild, Launch)> {
    let fixture = Fixture::new()?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    fs::write(host.data.join("locale.json"), r#"{"preference":"en"}"#)?;
    let row = antigravity();
    write_config(&host, ANTIGRAVITY_ID, std::slice::from_ref(&row))?;
    credential(&host, &row, &["agy-opus", "agy-haiku"])?;
    preferences(
        &mut host,
        json!({
            "opus": target(ANTIGRAVITY_ID, "agy-opus"),
            "sonnet": target(ANTIGRAVITY_ID, "agy-sonnet"),
            "haiku": target(ANTIGRAVITY_ID, "agy-haiku"),
        }),
        Some(target(ANTIGRAVITY_ID, "agy-search")),
        Some(compact(ANTIGRAVITY_ID, "agy-compact")),
    )?;
    host.input_bytes(b"claude\r")?;
    let launch = fixture.launch(&mut host, "initial")?;
    Ok((fixture, host, launch))
}

#[test]
fn managed_subscription_classifies_only_bounded_auth_errors() -> Result<()> {
    let account_status = |host: &mut RuntimeChild| -> Result<Value> {
        let ProviderSettingsResult::Snapshot(snapshot) =
            settings(host, Command::GetProviderSettings { request_id: 56 }, 56)?
        else {
            bail!("provider status snapshot missing");
        };
        Ok(snapshot["providers"]["claude-code"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["id"] == ANTIGRAVITY_ID))
            .context("subscription provider snapshot")?["subscription"]["account"]["status"]
            .clone())
    };
    let body = |fixture| json!({"model": "matou-role/opus", "fixture": fixture});

    let (_fixture, mut host, launch) = english_subscription_launch()?;
    for (operation, expected_status, header) in [
        ("rate", 429, "retry-after: 7"),
        ("ordinary-bad-gateway", 502, "x-upstream: fixture"),
        ("large", 502, "x-upstream: fixture"),
        ("large-gzip", 429, "content-encoding: gzip"),
    ] {
        let mut socket = gateway_http(&launch, body(operation), "", "1.0")?;
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            ensure!(socket.read_line(&mut line)? > 0, "missing HTTP headers");
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        assert_eq!(
            headers.split_ascii_whitespace().nth(1),
            Some(expected_status.to_string().as_str())
        );
        assert!(headers.lines().any(|line| line == header), "{headers}");
        let mut actual = Vec::new();
        socket.read_to_end(&mut actual)?;
        let expected = match operation {
            "rate" => br#"{"model": "matou-antigravity/agy-opus"}"#.to_vec(),
            "ordinary-bad-gateway" => br#"{"error":{"message":"upstream overloaded"}}"#.to_vec(),
            "large" => [
                br#"{"error":{"code":"token_expired","message":""#.as_slice(),
                &vec![b'x'; 256 * 1024],
                br#""}}"#,
            ]
            .concat(),
            _ => fs::read(host.data.join("model-router/fixture-large-gzip"))?,
        };
        assert!(
            actual == expected,
            "{operation}: {} bytes instead of {}",
            actual.len(),
            expected.len()
        );
        assert_eq!(account_status(&mut host)?, "ready");
    }
    stop(&mut host)?;

    for (operation, status, label) in [
        ("expired", 429, "Web search"),
        ("expired-gzip", 500, "compaction"),
        ("expired-deflate", 502, "opus"),
    ] {
        let (_fixture, mut host, launch) = english_subscription_launch()?;
        let mut payload = body(operation);
        let marker = match label {
            "Web search" => {
                payload["tools"] = json!([{"type": "web_search_20250305", "name": "web_search"}]);
                ""
            }
            "compaction" => {
                payload["model"] = json!("unassigned-model");
                "x-claude-code-compaction: manual\r\n"
            }
            _ => "",
        };
        assert_auth_error(
            response(gateway(&launch, payload, marker)?)?,
            status,
            &format!(
                "{label} · agy sign-in has expired. Go to Settings → Claude Code, sign in again, then retry."
            ),
        )?;
        assert_eq!(account_status(&mut host)?, "needs-sign-in");
        stop(&mut host)?;
    }
    Ok(())
}

fn confirm(
    host: &mut RuntimeChild,
    launch: &Launch,
    conversation: &str,
    mode: &str,
    model: &str,
) -> Result<()> {
    post_claude_identity(&launch.settings, conversation, mode, model)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = host
            .event(deadline, true)
            .with_context(|| format!("confirm Claude identity {conversation}"))?
            && graph["providerIdentityEvents"]
                .as_array()
                .is_some_and(|events| {
                    events.iter().any(|event| {
                        event["result"] == "confirmed" && event["sessionId"] == launch.session
                    })
                })
        {
            let db = Connection::open(host.data.join("matou.sqlite"))?;
            let binding =
                claude_binding(&db, &launch.session)?.context("Claude session binding")?;
            assert_eq!(binding.provider_session_id, conversation);
            assert!(!binding.metadata.to_string().contains(CODEX_REF));
            return Ok(());
        }
    }
}

fn stop(host: &mut RuntimeChild) -> Result<()> {
    host.send(Command::Shutdown)?;
    assert!(host.closed()?.is_empty());
    let (status, stderr) = host.wait()?;
    ensure!(status.success(), "{stderr}");
    for row in router_events(host, "engine-start")? {
        assert_shell_gone(row["pid"].as_u64().unwrap() as u32)?;
    }
    assert!(router_events(host, "wrong-management-bearer")?.is_empty());
    assert!(router_events(host, "wrong-inference-bearer")?.is_empty());
    Ok(())
}

#[test]
fn subscription_start_failures_are_actionable_and_restore_the_shell() -> Result<()> {
    for (case, locale, expected) in [
        (
            "service",
            "zh-CN",
            "订阅服务未启动，请重新打开设置或重启码头",
        ),
        (
            "account",
            "zh-CN",
            "还没有可用的订阅账号，请先在设置里添加并启用",
        ),
        ("sign-in", "zh-CN", "账号「codex」需要重新登录"),
        ("sign-in-en", "en", "Account \"codex\" needs sign-in"),
        (
            "model",
            "zh-CN",
            "订阅账号的模型信息缺失，请刷新账号或重新登录",
        ),
        (
            "connect",
            "en",
            "Couldn't connect to the subscription service: The local service version doesn't match. Update Matou.",
        ),
    ] {
        let mut fixture = Fixture::new()?;
        if case == "service" {
            fixture.router = fixture.router.with_extension("missing");
        }
        let mut host = fixture.spawn(None)?;
        host.hello()?;
        fs::write(
            host.data.join("locale.json"),
            json!({"preference": locale}).to_string(),
        )?;
        let mut row = codex(false);
        match case {
            "account" => row["subscription"]["provider"] = Value::Null,
            case if case.starts_with("sign-in") => {
                row["subscription"]["account"]["status"] = json!("needs-sign-in")
            }
            "model" => row["subscription"]["modelMetadata"] = json!([]),
            _ => {}
        }
        write_config(&host, CODEX_ID, &[api(), row.clone()])?;
        credential(&host, &row, &["codex-opus", "codex-sonnet", "codex-haiku"])?;
        if case == "connect" {
            fs::write(host.data.join("model-router/fixture-mode"), "wrong-version")?;
        }
        host.input("claude")?;
        host.expect_diagnostic(expected)?;
        host.input("printf 'shell-back\\n'")?;
        host.frame(|rows, _, _| rows.iter().any(|row| row == "shell-back"))?;
        assert!(!fixture.cli.with_extension("initial").exists());
        let db = Connection::open(host.data.join("matou.sqlite"))?;
        assert!(claude_binding(&db, &host.session)?.is_none());
        stop(&mut host)?;
    }
    Ok(())
}

#[test]
fn subscription_start_resume_and_handoff_reply_on_the_bound_account_after_switch() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut seed = fixture.spawn_with_shell(None, &fixture.root.path().join("missing-shell"))?;
    seed.ready()?;
    // The seed deliberately has no executable. Consume its expected launch
    // diagnostic before checking that shutdown itself reports no errors.
    let deadline = Instant::now() + TIMEOUT;
    let launch_error = loop {
        if let Event::Recovery {
            state: RecoveryState::StartFailed(error) | RecoveryState::Failed(error),
            ..
        } = seed.event(deadline, true)?
        {
            break error;
        }
    };
    loop {
        if let Event::Diagnostic(message) = seed.event(deadline, true)?
            && message == launch_error
        {
            break;
        }
    }
    stop(&mut seed)?;
    let codex = codex(false);
    let agy = antigravity();
    write_config(&seed, CODEX_ID, &[api(), codex.clone(), agy.clone()])?;
    credential(
        &seed,
        &codex,
        &["codex-opus", "codex-sonnet", "codex-haiku"],
    )?;
    credential(
        &seed,
        &agy,
        &["agy-opus", "agy-sonnet", "agy-haiku", "agy-search"],
    )?;
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    db.execute(
        "UPDATE sessions SET kind='claude-code' WHERE id=?",
        [&seed.session],
    )?;
    let worktree = fixture.root.path().join("subscription-worktree");
    let git = |args: &[&str]| -> Result<()> {
        let result = ProcessCommand::new("git")
            .args(args)
            .current_dir(&seed.workspace)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()?;
        ensure!(result.status.success(), "fixture git failed: {:?}", args);
        Ok(())
    };
    git(&["init", "-b", "main"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-m",
        "fixture",
    ])?;
    git(&[
        "worktree",
        "add",
        "-b",
        "subscription",
        worktree.to_str().unwrap(),
    ])?;
    db.execute(
        "INSERT INTO execution_contexts (id, workspace_id, kind, cwd, created_at)
         SELECT 'subscription-worktree', tasks.workspace_id, 'git-worktree', ?1, 1
         FROM sessions JOIN tasks ON sessions.task_id=tasks.id WHERE sessions.id=?2",
        rusqlite::params![worktree.to_str(), seed.session],
    )?;
    db.execute(
        "INSERT INTO worktrees
         (id, execution_context_id, repository_root, worktree_path, branch_name, state, created_at, updated_at)
         VALUES ('subscription-worktree', 'subscription-worktree', ?1, ?2, 'subscription', 'ready', 1, 1)",
        rusqlite::params![seed.workspace.to_str(), worktree.to_str()],
    )?;
    db.execute(
        "UPDATE session_environment_bindings SET managed_worktree_id='subscription-worktree' WHERE session_id=?",
        [&seed.session],
    )?;
    fs::write(fixture.cli.with_extension("reply-to-input"), "")?;
    let model = "matou-chatgpt/matou-opus";
    let first_turn = |host: &mut RuntimeChild| -> Result<()> {
        host.input("fixture prompt")?;
        host.frame(|rows, _, _| {
            rows.iter()
                .any(|row| row.contains(&format!("subscription reply {{\"model\": \"{model}\"")))
        })?;
        Ok(())
    };
    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let initial = fixture.launch(&mut host, "initial")?;
    confirm(&mut host, &initial, PARENT, "default", model)?;
    first_turn(&mut host)?;
    preferences(
        &mut host,
        json!({}),
        Some(target(ANTIGRAVITY_ID, "agy-search")),
        None,
    )?;
    write_config(&host, ANTIGRAVITY_ID, &[api(), codex, agy])?;
    stop(&mut host)?;

    let mut resumed = fixture.spawn(None)?;
    resumed.connect()?;
    let launch = fixture.launch(&mut resumed, "resume")?;
    assert_eq!(launch.session, initial.session);
    assert_eq!(launch.args.get(1).map(String::as_str), Some(model));
    confirm(&mut resumed, &launch, PARENT, "default", model)?;
    first_turn(&mut resumed)?;
    let binding = claude_binding(&db, &launch.session)?.context("restored binding")?;
    assert_eq!(binding.metadata["providerConfigId"], CODEX_ID);
    assert_eq!(binding.metadata["model"], model);
    resumed.send(Command::HandoffSessionEnvironment {
        request_id: 92,
        session_id: launch.session.clone(),
        target: Target::Worktree,
    })?;
    resumed.frame(|rows, _, _| rows.iter().any(|row| row == "subscription worktree ready"))?;
    let capture = fs::read_to_string(fixture.cli.with_extension("resume"))?;
    assert!(capture.lines().any(|arg| arg == model));
    let settings = capture.lines().nth(7).context("handoff settings path")?;
    post_claude_identity(Path::new(settings), PARENT, "default", model)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::HandoffSessionEnvironmentResult(reply) = resumed.event(deadline, true)? {
            assert!(
                matches!(reply.result, EnvironmentChangeResult::Ok { active_target: Target::Worktree, cwd }
                if Path::new(&cwd) == worktree)
            );
            break;
        }
    }
    first_turn(&mut resumed)?;
    assert_eq!(
        claude_binding(&db, &launch.session)?
            .context("handoff binding")?
            .id,
        binding.id
    );
    assert_eq!(
        router_events(&resumed, "message")?
            .iter()
            .filter(|event| event["operation"] == "pty-first-turn")
            .map(|event| event["model"].clone())
            .collect::<Vec<_>>(),
        [json!(model), json!(model), json!(model)]
    );
    stop(&mut resumed)
}

fn read_restored_hud_model(
    host: &mut RuntimeChild,
    launch: &Launch,
    request_id: u64,
) -> Result<Value> {
    host.send(Command::GetAgentHud {
        request_id,
        session_id: launch.session.clone(),
        foreground: false,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = host.event(deadline, true)?
            && graph["type"] == "agentHudResult"
            && graph["requestId"] == request_id
        {
            return Ok(graph["result"]["hud"]["model"].clone());
        }
    }
}

fn report_restored_model(launch: &Launch, id: &str) -> Result<()> {
    assert_eq!(
        post_claude_hook(
            &launch.settings,
            json!({
                "hook_event_name": "UserPromptSubmit", "session_id": PARENT,
                "model": {"id": id, "display_name": "Opus"},
            })
        )?,
        200
    );
    Ok(())
}

fn assert_upstream_model(
    host: &RuntimeChild,
    launch: &Launch,
    requested: &str,
    operation: &str,
    expected: &str,
) -> Result<()> {
    let (status, body) = request(launch, requested, operation)?;
    assert_eq!(status, 200, "{body}");
    let events = router_events(host, "message")?;
    let event = events
        .iter()
        .rev()
        .find(|event| event["operation"] == operation)
        .with_context(|| format!("upstream did not receive {operation}"))?;
    assert_eq!(event["model"], expected);
    Ok(())
}

fn assert_unavailable_subscription_route(
    launch: &Launch,
    requested: &str,
    operation: &str,
    account: &str,
) -> Result<()> {
    let (status, body) = request(launch, requested, operation)?;
    assert_eq!(status, 502, "{body}");
    assert!(body.contains(account), "{body}");
    assert!(
        body.contains("不可用")
            || body.contains("额度")
            || body.contains("登录")
            || body.contains("unavailable")
            || body.contains("quota")
            || body.contains("sign-in"),
        "{body}"
    );
    Ok(())
}

fn load_claude_history(
    fixture: &Fixture,
    host: &mut RuntimeChild,
    conversation: &str,
    model: &str,
    requested: Option<&str>,
) -> Result<()> {
    let transcript = seed_catalog(fixture.root.path(), &host.workspace, conversation)?;
    let assistant = json!({
        "type": "assistant", "requestedModel": requested,
        "message": {"role": "assistant", "model": model, "content": "Historical reply"}
    });
    let contents = fs::read_to_string(&transcript)?;
    fs::write(transcript, format!("{contents}\n{assistant}\n"))?;
    host.send(Command::LoadProviderSession {
        session_id: host.session.clone(),
        provider_session_id: conversation.into(),
        takeover_from: None,
    })
}

fn wait_for_history_model_error(host: &mut RuntimeChild, expected: &str) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match host.event(deadline, true)? {
            Event::Recovery {
                session_id,
                state: RecoveryState::Failed(message) | RecoveryState::StartFailed(message),
                ..
            } if session_id == host.session => {
                assert!(message.contains(expected), "{message}");
                return host.expect_diagnostic(expected);
            }
            Event::Closed => bail!("host closed before reporting {expected}"),
            _ => {}
        }
    }
}

#[test]
fn claude_catalog_matching_subscription_model_is_exact_even_after_cold_start() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    fs::write(host.data.join("locale.json"), r#"{"preference":"en"}"#)?;
    let model = "gemini-4-neon-high";
    let routed = "matou-antigravity/gemini-4-neon-high";
    let mut agy = antigravity();
    agy["subscription"]["modelMetadata"]
        .as_array_mut()
        .unwrap()
        .extend(model_catalog(&[model]));
    write_config(&host, ANTIGRAVITY_ID, &[agy.clone()])?;
    credential(&host, &agy, &["agy-opus", model])?;

    load_claude_history(&fixture, &mut host, PARENT, "gemini-4-neon", Some(routed))?;
    let launch = fixture.launch(&mut host, "resume")?;
    assert_eq!(launch.args, ["--model", routed, "--resume", PARENT]);
    assert_upstream_model(&host, &launch, routed, "catalog-exact", routed)?;
    confirm(&mut host, &launch, PARENT, "default", "gemini-4-neon")?;
    let db = Connection::open(host.data.join("matou.sqlite"))?;
    let binding = claude_binding(&db, &launch.session)?.context("confirmed catalog binding")?;
    assert_eq!(binding.metadata["providerConfigId"], ANTIGRAVITY_ID);
    assert_eq!(binding.metadata["model"], model);
    assert_eq!(binding.metadata["modelSelection"], "exact");
    assert_eq!(binding.metadata["loadedFromCatalog"], true);
    stop(&mut host)?;

    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let restarted = fixture.launch(&mut host, "resume")?;
    assert_eq!(restarted.args, launch.args);
    assert_upstream_model(&host, &restarted, routed, "catalog-exact-cold", routed)?;
    confirm(&mut host, &restarted, PARENT, "default", routed)?;
    stop(&mut host)?;

    agy["subscription"]["modelMetadata"]
        .as_array_mut()
        .unwrap()
        .retain(|row| row["id"] != model);
    write_config(&host, ANTIGRAVITY_ID, &[agy])?;
    fs::remove_file(fixture.cli.with_extension("resume"))?;
    let mut host = fixture.spawn(None)?;
    host.connect()?;
    wait_for_history_model_error(&mut host, "Model information is missing")?;
    assert!(!fixture.cli.with_extension("resume").exists());
    stop(&mut host)
}

#[test]
fn claude_catalog_incompatible_model_uses_current_startup_allocation_and_survives_cold_start()
-> Result<()> {
    for historical in [
        "gemini-4-neon",
        "claude-opus-4-6",
        "deepseek-chat",
        "<synthetic>",
    ] {
        let fixture = Fixture::new()?;
        fs::write(fixture.cli.with_extension("skip-messages"), "")?;
        let mut host = fixture.spawn(None)?;
        host.hello()?;
        let mut agy = antigravity();
        agy["subscription"]["modelMetadata"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|entry| entry["id"] == "agy-opus")
            .context("fixture Opus model")?["displayName"] = json!("agy-opus");
        let chatgpt = codex(false);
        write_config(&host, ANTIGRAVITY_ID, &[agy.clone(), chatgpt.clone()])?;
        credential(&host, &agy, &["agy-opus"])?;
        credential(&host, &chatgpt, &["codex-opus", "codex-extra"])?;
        let db = Connection::open(host.data.join("matou.sqlite"))?;
        db.execute(
            "INSERT INTO provider_bindings (id, session_id, provider, provider_session_id,
                resume_state, metadata_json, created_at, updated_at)
             VALUES ('stale-model-hint', ?1, 'claude-code', ?2, 'expired', ?3, 1, 1)",
            rusqlite::params![
                host.session,
                PARENT,
                json!({
                    "providerConfigId": ANTIGRAVITY_ID, "assignedRole": "sonnet", "effort": "low",
                })
                .to_string(),
            ],
        )?;

        // Cover both the account's default role and a separate role assignment.
        let (provider, model, routed, effort, role) = if historical == "<synthetic>" {
            (
                ANTIGRAVITY_ID,
                "agy-opus",
                "matou-antigravity/agy-opus",
                "high",
                None,
            )
        } else {
            preferences(
                &mut host,
                json!({"opus": {"providerId": CODEX_ID, "model": "codex-extra", "effort": "medium"}}),
                None,
                None,
            )?;
            (
                CODEX_ID,
                "codex-extra",
                "matou-chatgpt/codex-extra",
                "medium",
                Some("opus"),
            )
        };
        load_claude_history(&fixture, &mut host, PARENT, historical, None)?;
        let launch = fixture
            .launch(&mut host, "resume")
            .with_context(|| format!("loading historical model {historical}"))?;
        let requested = launch.args[1].as_str();
        assert_eq!(
            launch.args[2..],
            ["--effort", effort, "--resume", PARENT],
            "{historical}"
        );
        let startup_route = if role.is_none() {
            let alias = "matou-antigravity/matou-opus";
            assert_eq!(requested, alias);
            assert!(router_events(&host, "aliases")?.iter().any(|event| {
                event["provider"] == "antigravity"
                    && event["aliases"].as_array().is_some_and(|aliases| {
                        aliases
                            .iter()
                            .any(|alias| alias["alias"] == "matou-opus" && alias["name"] == model)
                    })
            }));
            alias
        } else {
            assert_eq!(requested, "matou-role/opus");
            routed
        };
        assert_upstream_model(&host, &launch, requested, "catalog-default", startup_route)?;
        confirm(&mut host, &launch, PARENT, "default", historical)?;
        let binding = claude_binding(&db, &launch.session)?.context("confirmed fallback")?;
        assert_eq!(binding.metadata["providerConfigId"], provider);
        assert_eq!(binding.metadata["effort"], effort);
        assert_eq!(binding.metadata["assignedRole"], json!(role));
        assert_eq!(binding.metadata["model"], model);
        if role.is_none() {
            assert_eq!(binding.metadata["modelSelection"], "exact");
        } else {
            assert!(binding.metadata["modelSelection"].is_null());
        }
        assert_ne!(binding.metadata["model"], historical);
        let role_hud_model = format!("Mt-Opus/{model}");
        report_restored_model(&launch, requested)?;
        assert_eq!(
            read_restored_hud_model(&mut host, &launch, 77)?,
            role_hud_model
        );
        stop(&mut host)?;

        let mut host = fixture.spawn(None)?;
        host.connect()?;
        let restarted = fixture.launch(&mut host, "resume")?;
        assert_eq!(restarted.session, launch.session);
        assert_eq!(restarted.args[2..], launch.args[2..]);
        let requested = &restarted.args[1];
        if role.is_some() {
            assert_eq!(requested, "matou-role/opus");
        } else {
            assert!(requested == model || requested == routed, "{requested}");
        }
        assert_upstream_model(&host, &restarted, requested, "catalog-default-cold", routed)?;
        confirm(&mut host, &restarted, PARENT, "default", requested)?;
        report_restored_model(&restarted, requested)?;
        let restarted_hud = if role.is_none() {
            model
        } else {
            &role_hud_model
        };
        assert_eq!(
            read_restored_hud_model(&mut host, &restarted, 78)?,
            restarted_hud
        );
        stop(&mut host)?;
    }
    Ok(())
}

#[test]
fn claude_catalog_routed_history_uses_the_active_api_provider_model() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(
        &fixture.cli,
        r#"#!/bin/sh
printf '%s\n' "$@" > "$0.args"
printf 'API history ready\n'
exec /bin/sleep 60
"#,
    )?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let mut deepseek = api();
    deepseek["id"] = json!("deepseek");
    deepseek["model"] = json!("deepseek-chat");
    write_config(&host, "deepseek", &[deepseek])?;
    load_claude_history(
        &fixture,
        &mut host,
        PARENT,
        "gemini-4-neon",
        Some("matou-antigravity/gemini-4-neon-high"),
    )?;
    host.frame(|_, screen, _| screen_has_line(screen, "API history ready"))?;
    let args = fs::read_to_string(fixture.cli.with_extension("args"))?;
    let args = args.lines().collect::<Vec<_>>();
    assert!(
        !args.iter().any(|arg| arg.contains("gemini-4-neon")),
        "{args:?}"
    );
    assert!(
        args.windows(2)
            .any(|pair| pair == ["--model", "deepseek-chat"])
    );
    assert!(args.windows(2).any(|pair| pair == ["--resume", PARENT]));
    let settings = args
        .iter()
        .position(|arg| *arg == "--settings")
        .context("hooks settings")?;
    post_claude_identity(
        Path::new(args[settings + 1]),
        PARENT,
        "default",
        "gemini-4-neon",
    )?;
    wait_permission_identity(&mut host)?;
    let db = Connection::open(host.data.join("matou.sqlite"))?;
    let binding = claude_binding(&db, &host.session)?.context("confirmed API binding")?;
    assert_eq!(binding.metadata["providerConfigId"], "deepseek");
    assert_eq!(binding.metadata["model"], "deepseek-chat");
    assert!(router_events(&host, "engine-start")?.is_empty());
    stop(&mut host)
}

#[test]
fn claude_catalog_incompatible_model_still_surfaces_real_subscription_errors() -> Result<()> {
    for (case, expected) in [
        ("missing-models", "Model information is missing"),
        ("signed-out", "Account \"agy\" needs sign-in"),
        (
            "missing-credential",
            "Account \"agy\" is temporarily unavailable",
        ),
    ] {
        let fixture = Fixture::new()?;
        let mut host = fixture.spawn(None)?;
        host.hello()?;
        fs::write(host.data.join("locale.json"), r#"{"preference":"en"}"#)?;
        let mut agy = antigravity();
        if case == "missing-models" {
            agy["subscription"]["modelMetadata"] = json!([]);
        } else if case == "signed-out" {
            agy["subscription"]["account"]["status"] = json!("needs-sign-in");
        }
        write_config(&host, ANTIGRAVITY_ID, &[agy.clone()])?;
        if case != "missing-credential" {
            credential(&host, &agy, &["agy-opus"])?;
        }
        load_claude_history(&fixture, &mut host, PARENT, "gemini-4-neon", None)?;
        wait_for_history_model_error(&mut host, expected).with_context(|| case)?;
        assert!(!fixture.cli.with_extension("resume").exists());
        let db = Connection::open(host.data.join("matou.sqlite"))?;
        assert!(claude_binding(&db, &host.session)?.is_none(), "{case}");
        let card = matou_native_core::sessions::get_session(&db, &host.session)?
            .context("rolled-back catalog target")?;
        assert_eq!(card.kind, "shell");
        assert_eq!(Path::new(&card.cwd), host.workspace.canonicalize()?);
        stop(&mut host)?;
    }
    Ok(())
}

#[test]
fn subscription_resume_keeps_exact_model_and_hud_through_allocation_refresh() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let gemini = "gemini-4-neon-high";
    let exact = "matou-antigravity/gemini-4-neon-high";
    let name = "Gemini 4 Neon";
    let matching_name = "Mt-Opus/Gemini 4 Neon";
    let mut agy = antigravity();
    agy["model"] = json!(gemini);
    agy["modelMapping"]["sonnet"] = json!(gemini);
    let gemini_metadata = json!({
        "id": gemini, "displayName": name, "contextWindow": 600000,
        "supportedEfforts": ["high", "medium"]
    });
    agy["subscription"]["modelMetadata"]
        .as_array_mut()
        .unwrap()
        .push(gemini_metadata.clone());
    let mut chatgpt = codex(false);
    chatgpt["subscription"]["modelMetadata"]
        .as_array_mut()
        .unwrap()
        .push(gemini_metadata);
    let missing = row(
        "unavailable-subscription",
        "codex",
        "missing.json",
        "missing-index",
        "missing",
        false,
    );
    write_config(
        &host,
        ANTIGRAVITY_ID,
        &[agy.clone(), chatgpt.clone(), missing],
    )?;
    credential(&host, &agy, &["agy-opus", gemini, "agy-haiku"])?;
    credential(
        &host,
        &chatgpt,
        &["codex-opus", "codex-sonnet", "codex-haiku", gemini],
    )?;
    let mut assignments = json!({
        "opus": target(ANTIGRAVITY_ID, gemini),
        "sonnet": target(CODEX_ID, "codex-sonnet"),
        "haiku": target(ANTIGRAVITY_ID, "agy-haiku"),
    });
    preferences(&mut host, assignments.clone(), None, None)?;
    host.input("claude")?;
    let initial = fixture.launch(&mut host, "initial")?;
    confirm(&mut host, &initial, PARENT, "default", gemini)?;
    let db = Connection::open(host.data.join("matou.sqlite"))?;
    let binding = claude_binding(&db, &initial.session)?.context("assigned binding")?;
    assert_eq!(binding.metadata["model"], gemini);
    assert_eq!(binding.metadata["assignedRole"], "opus");
    // Simulate a binding pinned by an older release.
    db.execute(
        "UPDATE provider_bindings SET metadata_json = json_set(metadata_json, '$.modelSelection', 'exact') WHERE id = ?",
        [&binding.id],
    )?;
    stop(&mut host)?;

    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let resumed = fixture.launch(&mut host, "resume")?;
    assert_eq!(resumed.session, initial.session);
    assert_eq!(
        resumed.args,
        ["--model", exact, "--effort", "high", "--resume", PARENT]
    );
    confirm(&mut host, &resumed, PARENT, "default", exact)?;
    report_restored_model(&resumed, &format!("{exact}[1M]"))?;
    assert_eq!(
        read_restored_hud_model(&mut host, &resumed, 60)?,
        matching_name
    );
    assert_upstream_model(&host, &resumed, exact, "restore-match", exact)?;

    // A model switch within this session must not inherit the stored role label.
    let switched = "matou-antigravity/agy-opus";
    report_restored_model(&resumed, switched)?;
    assert_eq!(
        read_restored_hud_model(&mut host, &resumed, 61)?,
        "agy-opus"
    );
    assert_upstream_model(&host, &resumed, switched, "switch-in-session", switched)?;
    report_restored_model(&resumed, exact)?;

    let source_alias = "matou-antigravity/matou-sonnet";
    assert_upstream_model(
        &host,
        &resumed,
        source_alias,
        "legacy-source-alias",
        source_alias,
    )?;
    assignments["haiku"] = target(CODEX_ID, "codex-haiku");
    preferences(&mut host, assignments.clone(), None, None)?;
    assert_upstream_model(
        &host,
        &resumed,
        source_alias,
        "refreshed-source-alias",
        "matou-chatgpt/codex-sonnet",
    )?;
    assert_upstream_model(&host, &resumed, exact, "restore-unrelated-refresh", exact)?;
    assert_eq!(
        read_restored_hud_model(&mut host, &resumed, 62)?,
        matching_name
    );

    // The directory accepts this tier, but the subscription cannot bind.
    assignments["opus"] = target("unavailable-subscription", "missing-opus");
    preferences(&mut host, assignments.clone(), None, None)?;
    assert_eq!(
        read_restored_hud_model(&mut host, &resumed, 63)?,
        matching_name
    );
    assert_unavailable_subscription_route(
        &resumed,
        "matou-role/opus",
        "failed-refresh-role",
        "missing",
    )?;
    assert_upstream_model(&host, &resumed, exact, "failed-refresh-exact", exact)?;
    assert_eq!(
        read_restored_hud_model(&mut host, &resumed, 64)?,
        matching_name
    );

    let mut request_id = 64;
    for (provider, model, effective_role) in [
        (ANTIGRAVITY_ID, "agy-opus", switched),
        (CODEX_ID, gemini, "matou-chatgpt/gemini-4-neon-high"),
    ] {
        // Restore the prefix between cases so each removal is independently asserted.
        assignments["opus"] = target(ANTIGRAVITY_ID, gemini);
        preferences(&mut host, assignments.clone(), None, None)?;
        assert_upstream_model(&host, &resumed, "matou-role/opus", "reset-role", exact)?;
        request_id += 1;
        assert_eq!(
            read_restored_hud_model(&mut host, &resumed, request_id)?,
            matching_name
        );
        assignments["opus"] = target(provider, model);
        preferences(&mut host, assignments.clone(), None, None)?;
        // Observe an idle allocation change before making another model request.
        let deadline = Instant::now() + TIMEOUT;
        loop {
            request_id += 1;
            let observed = read_restored_hud_model(&mut host, &resumed, request_id)?;
            if observed == name {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "HUD after {provider}/{model}: {observed}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_upstream_model(&host, &resumed, exact, "changed-allocation-exact", exact)?;
        assert_upstream_model(
            &host,
            &resumed,
            "matou-role/opus",
            "changed-allocation-role",
            effective_role,
        )?;
    }
    stop(&mut host)
}

#[test]
fn claude_model_switch_persists_exact_target_through_resume_permission_and_fork() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let agy = antigravity();
    let model = "agy-extra";
    let exact = "matou-antigravity/agy-extra";
    write_config(&host, "api", &[api(), agy.clone()])?;
    credential(
        &host,
        &agy,
        &[
            "agy-opus",
            "agy-sonnet",
            "agy-haiku",
            "agy-extra",
            "anthropic/claude-fable-5-2",
        ],
    )?;
    let mut assignments = json!({
        "opus": target("api", "api-primary"),
        "fable": target(ANTIGRAVITY_ID, model),
        "sonnet": target("api", "api-primary"),
        "haiku": target("api", "api-primary"),
    });
    preferences(&mut host, assignments.clone(), None, None)?;
    host.input("claude")?;
    let initial = fixture.launch(&mut host, "initial")?;
    confirm(&mut host, &initial, PARENT, "default", "matou-role/haiku")?;
    let db = Connection::open(host.data.join("matou.sqlite"))?;
    db.execute(
        "UPDATE provider_bindings SET metadata_json = json_remove(json_set(metadata_json,
          '$.providerConfigId', 'api', '$.model', 'matou-role/haiku'), '$.assignedRole')
         WHERE session_id = ?",
        [&initial.session],
    )?;
    let transcript = host.workspace.join(format!("{PARENT}.jsonl"));
    let url = claude_hook_url(&initial.settings)?;
    let status = |id: &str, path: &Path, model: &str| -> Result<()> {
        assert_eq!(
            post_claude_hook_url(
                &format!("{url}?kind=statusline"),
                json!({
                    "session_id": id, "transcript_path": path,
                    "model": {"id":model, "display_name":"fixture model"},
                })
            )?,
            200
        );
        Ok(())
    };
    let writes = || -> Result<i64> {
        Ok(db.query_row(
            "SELECT count(*) FROM command_deduplication WHERE command_type='provider-hook.model-selection'",
            [], |row| row.get(0),
        )?)
    };
    for _ in 0..4 {
        status(PARENT, &transcript, "matou-role/haiku")?;
        status(PARENT, &transcript, "matou-role/haiku[1m]")?;
    }
    status(
        PARENT,
        &host
            .workspace
            .join("subagents")
            .join(format!("{PARENT}.jsonl")),
        "matou-role/fable",
    )?;
    assert_eq!(writes()?, 0);
    status(PARENT, &transcript, "matou-role/sonnet")?;
    let deadline = Instant::now() + TIMEOUT;
    while writes()? == 0 {
        host.event(deadline, true)?;
    }
    let fallback = claude_binding(&db, &initial.session)?.context("statusline selection")?;
    assert_eq!(fallback.metadata["assignedRole"], "sonnet");
    assert_eq!(fallback.metadata["model"], "api-primary");

    for (source, to_model) in [
        ("picker", "matou-role/fable"),
        ("auto", "matou-role/haiku"),
        ("resume", "matou-role/haiku"),
        ("picker", "matou-role/fable"),
    ] {
        assert_eq!(
            post_claude_hook(
                &initial.settings,
                json!({
                    "hook_event_name":"PostModelSwitch", "source":source,
                    "to_model":to_model, "from_model":"matou-role/haiku",
                    "session_id":PARENT, "transcript_path":transcript
                })
            )?,
            200
        );
    }
    for _ in 0..4 {
        status(PARENT, &transcript, "matou-role/haiku")?;
    }
    for event in ["UserPromptSubmit", "Stop", "PreToolUse", "SessionStart"] {
        let mut payload = json!({"hook_event_name":event, "session_id":PARENT});
        if event == "SessionStart" {
            payload["source"] = json!("compact");
            payload["model"] = json!("api-primary");
        }
        assert_eq!(post_claude_hook(&initial.settings, payload)?, 200);
    }
    let deadline = Instant::now() + TIMEOUT;
    let binding = loop {
        let binding = claude_binding(&db, &initial.session)?.context("model-binding")?;
        if binding.metadata["canFork"] == true
            && binding.metadata["lastHookEvent"] == "SessionStart"
        {
            break binding;
        }
        host.event(deadline, true)?;
    };
    assert_eq!(writes()?, 2);
    assert_eq!(binding.metadata["providerConfigId"], ANTIGRAVITY_ID);
    assert_eq!(binding.metadata["model"], model);
    assert_eq!(binding.metadata["assignedRole"], "fable");
    assert_eq!(binding.metadata["modelSelection"], "exact");
    assert_eq!(binding.metadata["effort"], "medium");
    assert_upstream_model(&host, &initial, "matou-role/fable", "live-fable", exact)?;
    stop(&mut host)?;

    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let resumed = fixture.launch(&mut host, "resume")?;
    assert_eq!(
        resumed.args,
        ["--model", exact, "--effort", "medium", "--resume", PARENT]
    );
    confirm(&mut host, &resumed, PARENT, "default", exact)?;
    assert_upstream_model(&host, &resumed, exact, "resumed-fable", exact)?;
    assignments["fable"] = target(ANTIGRAVITY_ID, "agy-sonnet");
    preferences(&mut host, assignments, None, None)?;
    assert_upstream_model(
        &host,
        &resumed,
        "matou-role/fable",
        "updated-fable",
        "matou-antigravity/agy-sonnet",
    )?;
    assert_upstream_model(&host, &resumed, exact, "pinned-fable", exact)?;

    host.send(Command::SetProviderPermissionMode {
        session_id: resumed.session.clone(),
        mode: "plan".into(),
    })?;
    let permission = fixture.launch(&mut host, "permission")?;
    assert_eq!(
        permission.args,
        [
            "--model",
            exact,
            "--effort",
            "medium",
            "--resume",
            PARENT,
            "--permission-mode",
            "plan"
        ]
    );
    confirm(&mut host, &permission, PARENT, "plan", exact)?;
    assert_upstream_model(&host, &permission, exact, "permission-fable", exact)?;

    host.send(Command::ForkSession {
        scene_id: host.scene.clone(),
        source_session_id: permission.session.clone(),
        expected_binding_id: None,
        placement: ForkPlacement::Child,
        name: "Selected model fork".into(),
        worktree_mode: ForkWorktreeMode::Current,
        submission_key: "selected-model-fork".into(),
    })?;
    let forked = fixture.launch(&mut host, "fork")?;
    assert_eq!(
        &forked.args[..7],
        [
            "--model",
            exact,
            "--effort",
            "medium",
            "--resume",
            PARENT,
            "--fork-session"
        ]
    );
    confirm(&mut host, &forked, "selected-model-child", "plan", exact)?;
    assert_upstream_model(&host, &forked, exact, "fork-fable", exact)?;
    let child = claude_binding(&db, &forked.session)?.context("fork binding")?;
    assert_eq!(child.metadata["model"], model);
    assert_eq!(child.metadata["assignedRole"], "fable");
    assert_eq!(child.metadata["modelSelection"], "exact");
    assert_eq!(writes()?, 2);
    stop(&mut host)
}

#[test]
fn claude_model_switch_back_to_a_tier_follows_allocation_on_live_and_restored_runs() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let mut agy = antigravity();
    let chatgpt = codex(false);
    write_config(&host, "api", &[api(), agy.clone(), chatgpt.clone()])?;
    credential(
        &host,
        &agy,
        &["agy-opus", "agy-sonnet", "agy-haiku", "agy-extra"],
    )?;
    credential(
        &host,
        &chatgpt,
        &["codex-opus", "codex-sonnet", "codex-haiku"],
    )?;
    let mut assignments = json!({
        "opus": target("api", "api-primary"),
        "fable": target(ANTIGRAVITY_ID, "agy-extra"),
        "sonnet": target("api", "api-primary"),
        "haiku": target("api", "api-primary"),
    });
    preferences(&mut host, assignments.clone(), None, None)?;
    host.input("claude")?;
    let initial = fixture.launch(&mut host, "initial")?;
    confirm(&mut host, &initial, PARENT, "default", "matou-role/opus")?;
    let db = Connection::open(host.data.join("matou.sqlite"))?;
    let alias = "matou-role/fable";
    let transcript = host.workspace.join(format!("{PARENT}.jsonl"));
    let pick = |requested: Option<&str>, model: &str| -> Result<()> {
        assert_eq!(
            post_claude_hook(
                &initial.settings,
                json!({
                    "hook_event_name":"PostModelSwitch", "source":"picker",
                    "requested_model":requested, "to_model":model,
                    "session_id":PARENT, "transcript_path":transcript
                })
            )?,
            200
        );
        Ok(())
    };
    let binding = || claude_binding(&db, &initial.session)?.context("fable binding");
    // Older observations cannot establish user intent, so this selection is exact.
    pick(None, alias)?;
    let deadline = Instant::now() + TIMEOUT;
    while binding()?.metadata["modelSelection"] != "exact" {
        host.event(deadline, true)?;
    }
    let pinned = binding()?.metadata;
    // The explicit switch event is the only observation of the new model until
    // the next status line. The HUD must not stay on the previous tier.
    assert_eq!(
        read_restored_hud_model(&mut host, &initial, 79)?,
        json!("Mt-Fable/agy-extra")
    );
    pick(Some("fable"), "matou-role/haiku")?;
    pick(Some("fable"), alias)?;
    for event in ["UserPromptSubmit", "Stop"] {
        assert_eq!(
            post_claude_hook(
                &initial.settings,
                json!({"hook_event_name":event, "session_id":PARENT, "model":"api-primary"})
            )?,
            200
        );
    }
    let deadline = Instant::now() + TIMEOUT;
    while binding()?.metadata["canFork"] != true {
        host.event(deadline, true)?;
    }
    let following = binding()?.metadata;
    assert!(following.get("modelSelection").is_none());
    for field in ["providerConfigId", "assignedRole", "model", "effort"] {
        assert_eq!(following[field], pinned[field], "{field}");
    }
    assert_eq!(following["providerConfigId"], ANTIGRAVITY_ID);
    assert_eq!(following["assignedRole"], "fable");
    assert_eq!(following["model"], "agy-extra");
    let writes: i64 = db.query_row(
        "SELECT count(*) FROM command_deduplication WHERE command_type='provider-hook.model-selection'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(writes, 2, "a tier report with a mismatched model must be ignored");

    assignments["fable"] = target(CODEX_ID, "codex-opus");
    preferences(&mut host, assignments.clone(), None, None)?;
    assert_upstream_model(
        &host,
        &initial,
        alias,
        "live-tier",
        "matou-chatgpt/codex-opus",
    )?;
    stop(&mut host)?;
    agy["subscription"]["account"]["status"] = json!("needs-sign-in");
    write_config(&host, "api", &[api(), agy, chatgpt])?;

    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let resumed = fixture.launch(&mut host, "resume")?;
    assert_eq!(&resumed.args[..2], ["--model", alias]);
    confirm(&mut host, &resumed, PARENT, "default", alias)?;
    assert_upstream_model(
        &host,
        &resumed,
        alias,
        "cold-tier",
        "matou-chatgpt/codex-opus",
    )?;
    assert_eq!(binding()?.metadata["providerConfigId"], CODEX_ID);
    assert_eq!(binding()?.metadata["model"], "codex-opus");

    assignments["fable"] = target(CODEX_ID, "codex-sonnet");
    preferences(&mut host, assignments.clone(), None, None)?;
    host.send(Command::SetProviderPermissionMode {
        session_id: resumed.session.clone(),
        mode: "plan".into(),
    })?;
    let permission = fixture.launch(&mut host, "permission")?;
    assert_eq!(&permission.args[..2], ["--model", alias]);
    confirm(&mut host, &permission, PARENT, "plan", alias)?;
    assert_upstream_model(
        &host,
        &permission,
        alias,
        "permission-tier",
        "matou-chatgpt/codex-sonnet",
    )?;

    assignments["fable"] = target(CODEX_ID, "codex-haiku");
    preferences(&mut host, assignments, None, None)?;
    host.send(Command::ForkSession {
        scene_id: host.scene.clone(),
        source_session_id: permission.session.clone(),
        expected_binding_id: None,
        placement: ForkPlacement::Child,
        name: "Tier model fork".into(),
        worktree_mode: ForkWorktreeMode::Current,
        submission_key: "tier-model-fork".into(),
    })?;
    let forked = fixture.launch(&mut host, "fork")?;
    assert_eq!(&forked.args[..2], ["--model", alias]);
    confirm(&mut host, &forked, "tier-model-child", "plan", alias)?;
    assert_upstream_model(
        &host,
        &forked,
        alias,
        "fork-tier",
        "matou-chatgpt/codex-haiku",
    )?;
    let child = claude_binding(&db, &forked.session)?.context("fork tier binding")?;
    assert_eq!(child.metadata["providerConfigId"], CODEX_ID);
    assert_eq!(child.metadata["assignedRole"], "fable");
    assert_eq!(child.metadata["model"], "codex-haiku");
    assert!(child.metadata.get("modelSelection").is_none());
    stop(&mut host)
}

#[test]
fn claude_single_subscription_switch_stores_the_directory_model() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let agy = antigravity();
    write_config(&host, ANTIGRAVITY_ID, &[agy.clone()])?;
    credential(
        &host,
        &agy,
        &[
            "agy-opus",
            "agy-sonnet",
            "agy-haiku",
            "anthropic/claude-fable-5-2",
        ],
    )?;
    host.input("claude")?;
    let initial = fixture.launch(&mut host, "initial")?;
    let alias = |role: &str| -> &str {
        initial.config["env"][format!("ANTHROPIC_DEFAULT_{role}_MODEL")]
            .as_str()
            .unwrap()
    };
    confirm(&mut host, &initial, PARENT, "default", alias("SONNET"))?;
    let transcript = host.workspace.join(format!("{PARENT}.jsonl"));
    assert_eq!(
        post_claude_hook(
            &initial.settings,
            json!({
                "hook_event_name":"PostModelSwitch", "source":"command",
                "requested_model":"matou-antigravity/agy-haiku", "to_model":"matou-antigravity/agy-haiku",
                "session_id":PARENT, "transcript_path":transcript,
            })
        )?,
        200
    );
    let db = Connection::open(host.data.join("matou.sqlite"))?;
    let deadline = Instant::now() + TIMEOUT;
    let binding = loop {
        let binding =
            claude_binding(&db, &initial.session)?.context("single subscription binding")?;
        if binding.metadata["modelSelection"] == "exact" {
            break binding;
        }
        host.event(deadline, true)?;
    };
    assert_eq!(binding.metadata["providerConfigId"], ANTIGRAVITY_ID);
    assert_eq!(binding.metadata["model"], "agy-haiku");
    assert!(binding.metadata["assignedRole"].is_null());
    stop(&mut host)?;
    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let resumed = fixture.launch(&mut host, "resume")?;
    let exact = "matou-antigravity/agy-haiku";
    assert_eq!(resumed.args, ["--model", exact, "--resume", PARENT]);
    confirm(&mut host, &resumed, PARENT, "default", exact)?;
    assert_upstream_model(&host, &resumed, exact, "single-subscription-haiku", exact)?;
    stop(&mut host)
}

#[test]
fn codex_subscription_preflight_promotion_resume_permission_restart_and_fork() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut parent = fixture.spawn(None)?;
    parent.hello()?;
    let codex = codex(false);
    write_config(&parent, "api", &[api(), codex.clone()])?;
    credential(
        &parent,
        &codex,
        &["codex-opus", "codex-sonnet", "codex-haiku"],
    )?;
    let mode = parent.data.join("model-router/fixture-mode");
    fs::write(&mode, "wrong-version")?;
    let config_path = parent.data.join("provider-config.json");
    let before = fs::read(&config_path)?;
    assert!(
        matches!(activate(&mut parent, CODEX_ID, 1)?, ProviderSettingsResult::Error(message) if message.contains("8.0.69"))
    );
    assert_eq!(before, fs::read(&config_path)?);

    fs::remove_file(mode)?;
    let active = activate(&mut parent, CODEX_ID, 2)?;
    assert!(
        matches!(active, ProviderSettingsResult::Snapshot(snapshot) if
        snapshot["activeProviderIds"]["claude-code"] == CODEX_ID && !snapshot.to_string().contains(CODEX_REF))
    );
    let db = Connection::open(parent.data.join("matou.sqlite"))?;
    save_claude_time_zone(&db, "UTC", 1)?;
    parent.input_bytes(b"claude\r")?;
    let initial = fixture.launch(&mut parent, "initial")?;
    let model = "matou-chatgpt/matou-opus";
    assert_eq!(initial.args, ["--model", model, "--effort", "high"]);
    assert_eq!(initial.tz, "UTC");
    assert_eq!(initial.config["autoCompactWindow"], 512000);
    assert_eq!(
        initial.config["env"]["CLAUDE_CODE_MAX_OUTPUT_TOKENS"],
        "32000"
    );
    let pty_requests = router_events(&parent, "message")?;
    assert_eq!(
        pty_requests
            .iter()
            .map(|row| row["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            model,
            "matou-chatgpt/matou-fable",
            "matou-chatgpt/matou-sonnet",
            "matou-chatgpt/matou-haiku"
        ]
    );
    assert!(
        request(&initial, "claude-fable-5-2", "literal-fable")?
            .1
            .contains("matou-chatgpt/matou-fable")
    );
    assert!(
        request(&initial, "matou-chatgpt/matou-opus-fallback", "old-fable")?
            .1
            .contains("matou-chatgpt/matou-opus-fallback")
    );
    let (status, payload) = request(&initial, model, "retry")?;
    assert_eq!(status, 200, "{payload}");
    let replayed = router_events(&parent, "message")?
        .into_iter()
        .filter(|event| event["operation"] == "retry")
        .collect::<Vec<_>>();
    assert_eq!(replayed.len(), 2);
    assert_ne!(replayed[0]["port"], replayed[1]["port"]);
    assert_eq!(replayed[1]["query"], "fixture=1");
    let rate = request(&initial, model, "rate")?;
    assert_eq!(rate.0, 429);
    assert!(rate.1.contains("retry-after: 7"));
    assert_eq!(
        router_events(&parent, "message")?
            .iter()
            .filter(|event| event["operation"] == "rate")
            .count(),
        1
    );

    let mut stream = gateway(
        &initial,
        json!({"model": model, "fixture": "sse-crash", "stream": true}),
        "",
    )?;
    let mut first_frames = String::new();
    while !first_frames.contains("event: message_start") {
        ensure!(
            stream.read_line(&mut first_frames)? > 0,
            "SSE ended before its first event"
        );
    }
    assert!(stream.read_line(&mut String::new())? > 0);
    let _ = stream.read_to_string(&mut String::new());
    assert_eq!(
        router_events(&parent, "message")?
            .iter()
            .filter(|event| event["operation"] == "sse-crash")
            .count(),
        1
    );
    confirm(&mut parent, &initial, PARENT, "default", model)?;
    stop(&mut parent).context("shut down promoter and router")?;

    let mut resumed_host = fixture.spawn(None)?;
    resumed_host.connect()?;
    let resumed = fixture.launch(&mut resumed_host, "resume")?;
    assert_eq!(resumed.session, initial.session);
    assert!(
        resumed
            .args
            .windows(2)
            .any(|args| args == ["--resume", PARENT])
    );
    confirm(&mut resumed_host, &resumed, PARENT, "default", model)?;
    resumed_host.send(Command::SetProviderPermissionMode {
        session_id: resumed.session.clone(),
        mode: "plan".into(),
    })?;
    let restarted = fixture.launch(&mut resumed_host, "permission")?;
    assert!(
        restarted
            .args
            .windows(2)
            .any(|args| args == ["--permission-mode", "plan"])
    );
    post_claude_identity(&restarted.settings, PARENT, "plan", model)?;
    assert!(
        permission_mode_result(&mut resumed_host, "plan")?
            .get("error")
            .is_none()
    );

    for hook in ["UserPromptSubmit", "Stop"] {
        assert_eq!(
            post_claude_hook(
                &restarted.settings,
                json!({
                    "hook_event_name": hook, "session_id": PARENT, "model": model,
                })
            )?,
            200
        );
    }
    let deadline = Instant::now() + TIMEOUT;
    while claude_binding(&db, &resumed.session)?
        .context("resumed binding")?
        .metadata["canFork"]
        != true
    {
        resumed_host
            .event(deadline, true)
            .context("wait until Claude permits deriving the conversation")?;
    }
    resumed_host.send(Command::ForkSession {
        scene_id: resumed_host.scene.clone(),
        source_session_id: resumed.session.clone(),
        expected_binding_id: None,
        placement: ForkPlacement::Child,
        name: "Subscription fork".into(),
        worktree_mode: ForkWorktreeMode::Current,
        submission_key: "subscription-fork".into(),
    })?;
    let forked = fixture.launch(&mut resumed_host, "fork")?;
    assert_ne!(forked.session, resumed.session);
    assert!(forked.args.contains(&"--fork-session".into()));
    confirm(
        &mut resumed_host,
        &forked,
        "subscription-child",
        "plan",
        model,
    )?;
    assert_eq!(request(&restarted, model, "parent-still-live")?.0, 200);
    stop(&mut resumed_host)
}

fn preferences(
    host: &mut RuntimeChild,
    assignments: Value,
    search: Option<Value>,
    compact: Option<Value>,
) -> Result<()> {
    host.send(Command::SetClaudeModelPreferences {
        request_id: 20,
        assignments,
        web_search: search,
        compaction: compact,
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = host.event(deadline, true)?
            && graph["claudeRoleAssignmentsResult"]["requestId"] == 20
        {
            ensure!(
                graph["claudeRoleAssignmentsResult"].get("error").is_none(),
                "{}",
                graph["claudeRoleAssignmentsResult"]
            );
            return Ok(());
        }
    }
}

#[test]
fn subscription_settings_worker_reads_once_and_persists_explicit_refresh() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.spawn(None)?;
    host.hello()
        .context("handshake before creating subscription fixture")?;
    let row = codex(true);
    write_config(&host, CODEX_ID, std::slice::from_ref(&row))
        .context("seed stored subscription")?;
    credential(
        &host,
        &row,
        &["codex-opus", "codex-fable", "codex-sonnet", "codex-haiku"],
    )?;
    assert!(matches!(
        activate(&mut host, CODEX_ID, 79)?,
        ProviderSettingsResult::Snapshot(_)
    ));
    assert!(router_events(&host, "account-probe")?.is_empty());

    let open = |host: &mut RuntimeChild, id| {
        settings(
            host,
            Command::OpenSubscriptionSettings {
                request_id: id,
                settings_id: id,
            },
            id,
        )
    };
    let close = |host: &mut RuntimeChild, id| {
        settings(
            host,
            Command::CloseSubscriptionSettings {
                request_id: id + 10,
                settings_id: id,
            },
            id + 10,
        )
    };
    let ProviderSettingsResult::SubscriptionSettings(view) = open(&mut host, 80)? else {
        bail!("expected account details on settings open")
    };
    assert_eq!(view.accounts[CODEX_ID].account["plan"], "Pro 200");
    assert_eq!(view.accounts[CODEX_ID].quota[0].used_percent, 35.0);
    assert_eq!(router_events(&host, "account-probe")?.len(), 1);
    let wire = serde_json::to_string(&view)?;
    assert!(
        !wire.contains("credentialRef") && !wire.contains(CODEX_REF) && !wire.contains("c-index")
    );
    assert!(matches!(
        close(&mut host, 80)?,
        ProviderSettingsResult::Accepted(true)
    ));

    assert!(matches!(
        open(&mut host, 81)?,
        ProviderSettingsResult::SubscriptionSettings(_)
    ));
    assert_eq!(router_events(&host, "account-probe")?.len(), 1);
    fs::write(
        host.data.join("model-router/fixture-catalog-mode"),
        "updated",
    )?;
    let refresh = settings(
        &mut host,
        Command::RefreshSubscriptionModels {
            request_id: 82,
            settings_id: 81,
            provider_id: CODEX_ID.into(),
        },
        82,
    )?;
    let ProviderSettingsResult::SubscriptionModels(view) = refresh else {
        bail!("expected refreshed subscription catalog")
    };
    assert!(
        view.details
            .models
            .iter()
            .any(|model| model["id"] == "fixture-updated-model")
    );
    assert_eq!(router_events(&host, "account-probe")?.len(), 2);
    preferences(
        &mut host,
        json!({"fable": {"providerId": CODEX_ID, "model": "codex-fable"}}),
        Some(json!({"providerId": CODEX_ID, "model": "codex-haiku"})),
        None,
    )?;
    preferences(
        &mut host,
        Value::Null,
        None,
        Some(
            json!({"mode": "custom", "providerId": CODEX_ID, "model": "codex-fable", "effort": "low"}),
        ),
    )?;
    host.send(Command::GetClaudeModelPreferences { request_id: 83 })?;
    loop {
        if let Event::Graph(graph) = host.event(Instant::now() + TIMEOUT, true)?
            && graph["claudeRoleAssignmentsResult"]["requestId"] == 83
        {
            let settings = &graph["claudeRoleAssignmentsResult"];
            assert_eq!(settings["assignments"]["fable"]["model"], "codex-fable");
            assert_eq!(settings["webSearch"]["model"], "codex-haiku");
            assert_eq!(settings["compaction"]["model"], "codex-fable");
            break;
        }
    }
    assert!(matches!(
        close(&mut host, 81)?,
        ProviderSettingsResult::Accepted(true)
    ));
    let port = router_events(&host, "engine-start")?.last().unwrap()["port"]
        .as_u64()
        .unwrap() as u16;
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_err() {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "settings lease remained after close"
        );
        thread::sleep(Duration::from_millis(20));
    }
    stop(&mut host)
}

struct Trace {
    url: String,
    mainland: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Trace {
    fn start() -> Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let url = format!("http://{}", listener.local_addr()?);
        let mainland = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let country = Arc::clone(&mainland);
        let quit = Arc::clone(&stop);
        let thread = thread::spawn(move || {
            while !quit.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((socket, _)) => {
                        socket.set_nonblocking(false).unwrap();
                        socket
                            .set_read_timeout(Some(Duration::from_secs(1)))
                            .unwrap();
                        let mut io = BufReader::new(socket);
                        loop {
                            let mut line = String::new();
                            if io.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                                break;
                            }
                        }
                        let loc = if country.load(Ordering::Acquire) {
                            "CN"
                        } else {
                            "TW"
                        };
                        let data = format!("ip=203.0.113.95\nloc={loc}\ncolo=SIN\n");
                        let _ = write!(
                            io.get_mut(),
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                            data.len()
                        );
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(error) => panic!("fixture trace: {error}"),
                }
            }
        });
        Ok(Self {
            url,
            mainland,
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.thread.take().unwrap().join().unwrap();
    }
}

fn egress(host: &mut RuntimeChild, command: Command, request_id: u64) -> Result<Value> {
    host.send(command)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(graph) = host.event(deadline, true)?
            && graph["requestId"] == request_id
            && graph["type"]
                .as_str()
                .is_some_and(|name| name.starts_with("egress"))
        {
            ensure!(graph.get("error").is_none(), "{graph}");
            return Ok(graph["result"].clone());
        }
    }
}

fn compact(id: &str, model: &str) -> Value {
    json!({"mode": "custom", "providerId": id, "model": model, "effort": "follow"})
}

fn target(id: &str, model: &str) -> Value {
    json!({"providerId": id, "model": model})
}

fn family(status: &Value, kind: &str) -> Option<Value> {
    status["families"]
        .as_array()?
        .iter()
        .find(|family| family["family"] == kind)
        .cloned()
}

fn next_workspace(host: &mut RuntimeChild, path: &Path) -> Result<()> {
    fs::create_dir(path)?;
    host.send(Command::CreateWorkspace {
        root_directory: path.to_string_lossy().into_owned(),
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Navigation { hierarchy, .. } = host.event(deadline, true)?
            && hierarchy
                .workspace
                .is_some_and(|workspace| Path::new(&workspace.root_directory) == path)
        {
            host.session = hierarchy.session.context("new workspace shell")?.id;
            break;
        }
    }
    loop {
        if let Event::Frame {
            session_id, screen, ..
        } = host.event(deadline, true)?
            && session_id == host.session
            && screen_has_line(&screen, PROMPT)
        {
            return Ok(());
        }
    }
}

#[test]
fn mixed_targets_route_exact_models_and_revoke_only_the_replaced_subscription() -> Result<()> {
    let fixture = Fixture::new()?;
    let trace = Trace::start()?;
    let mut host = fixture.spawn(Some(&trace.url))?;
    host.hello()?;
    fs::write(host.data.join("locale.json"), r#"{"preference":"zh-CN"}"#)?;
    let codex = codex(false);
    let agy = antigravity();
    write_config(&host, CODEX_ID, &[api(), codex.clone(), agy.clone()])?;
    credential(&host, &codex, &["codex-opus", "codex-sonnet"])?;
    credential(&host, &agy, &["agy-opus", "agy-haiku"])?;
    let status = egress(&mut host, Command::RecheckEgress { request_id: 90 }, 90)?;
    assert_eq!(
        family(&status, "chatgpt-subscription").context("Codex exit")?["exit"]["country"],
        "TW"
    );
    preferences(
        &mut host,
        json!({
            "opus": {"providerId": ANTIGRAVITY_ID, "model": "agy-opus", "effort": "high"},
            "sonnet": {"providerId": CODEX_ID, "model": "codex-extra"},
            "haiku": {"providerId": ANTIGRAVITY_ID, "model": "agy-haiku"}
        }),
        Some(target(CODEX_ID, "codex-search")),
        Some(compact(ANTIGRAVITY_ID, "agy-compact")),
    )?;
    host.input_bytes(b"claude\r")?;
    let launch = fixture.launch(&mut host, "initial")?;
    assert_eq!(launch.tz, "Asia/Taipei");
    assert_eq!(
        launch.config["env"]["ANTHROPIC_DEFAULT_FABLE_MODEL"],
        "matou-role/fable"
    );
    let first = router_events(&host, "message")?;
    assert_eq!(
        first
            .iter()
            .map(|event| event["model"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "matou-antigravity/agy-opus",
            "matou-antigravity/agy-opus",
            "matou-chatgpt/codex-extra",
            "matou-antigravity/agy-haiku"
        ]
    );
    assert_eq!(first[1]["effort"]["effort"], "high");
    assert!(router_events(&host, "aliases")?.is_empty());
    assert!(router_events(&host, "patch")?.iter().any(|event| {
        event["name"] == CODEX_REF
            && event["fields"]
                .as_array()
                .unwrap()
                .contains(&json!("extra_models"))
    }));

    let search = response(gateway(
        &launch,
        json!({
            "model": "matou-role/haiku",
            "tools": [{"type": "web_search_20250305", "name": "web_search"}],
            "messages": [{"role": "user", "content": "fixture query"}],
        }),
        "",
    )?)?;
    assert_eq!(search.0, 200);
    assert!(search.1.contains("matou-chatgpt/codex-search"));
    let compacted = response(gateway(
        &launch,
        json!({"model": "matou-role/sonnet"}),
        "x-claude-code-compaction: manual\r\n",
    )?)?;
    assert_eq!(compacted.0, 200);
    assert!(compacted.1.contains("matou-antigravity/agy-compact"));
    let status = egress(&mut host, Command::GetEgressStatus { request_id: 91 }, 91)?;
    assert_eq!(
        status["sessionFamilies"][&launch.session],
        json!(["chatgpt-subscription"])
    );
    trace.mainland.store(true, Ordering::Release);
    let status = egress(&mut host, Command::RecheckEgress { request_id: 92 }, 92)?;
    assert!(
        family(&status, "chatgpt-subscription").unwrap()["frozenSessionIds"]
            .as_array()
            .unwrap()
            .contains(&json!(launch.session))
    );
    let blocked = request(&launch, "matou-role/sonnet", "frozen")?;
    assert_eq!(blocked.0, 502);
    assert!(blocked.1.contains("egress protection"));
    assert_eq!(
        request(&launch, "matou-role/opus", "unrelated-family")?.0,
        200
    );
    let _ = egress(
        &mut host,
        Command::SetEgressExemption {
            request_id: 93,
            family: Family::ChatgptSubscription,
        },
        93,
    )?;
    assert_eq!(
        request(&launch, "matou-role/sonnet", "after-exemption")?.0,
        200
    );
    trace.mainland.store(false, Ordering::Release);

    for (model, fixture, status, label) in [
        ("matou-role/sonnet", "401", 401, "sonnet · codex"),
        ("matou-role/opus", "403", 403, "opus · agy"),
    ] {
        let result = request(&launch, model, fixture)?;
        assert_auth_error(
            result,
            status,
            &format!("{label} 登录已过期，请到 设置 → Claude Code 重新登录后重试。"),
        )?;
    }
    let ProviderSettingsResult::Snapshot(snapshot) =
        settings(&mut host, Command::GetProviderSettings { request_id: 4 }, 4)?
    else {
        bail!("provider status snapshot missing");
    };
    for id in [CODEX_ID, ANTIGRAVITY_ID] {
        let account = snapshot["providers"]["claude-code"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .context("subscription provider snapshot")?;
        assert_eq!(
            account["subscription"]["account"]["status"],
            "needs-sign-in"
        );
        assert!(account["subscription"].get("credentialRef").is_none());
    }

    let mut held = gateway(
        &launch,
        json!({"model": "matou-role/opus", "fixture": "sse-hold", "stream": true}),
        "",
    )?;
    let mut first_frame = String::new();
    while !first_frame.contains("event: message_start") {
        ensure!(held.read_line(&mut first_frame)? > 0, "SSE did not start");
    }
    assert!(matches!(
        settings(
            &mut host,
            Command::DeleteProvider {
                request_id: 5,
                cli: "claude-code".into(),
                id: ANTIGRAVITY_ID.into()
            },
            5
        )?,
        ProviderSettingsResult::Error(_)
    ));
    preferences(
        &mut host,
        json!({}),
        None,
        Some(json!({"mode":"follow","effort":"follow"})),
    )?;
    assert!(matches!(
        settings(
            &mut host,
            Command::DeleteProvider {
                request_id: 105,
                cli: "claude-code".into(),
                id: ANTIGRAVITY_ID.into()
            },
            105
        )?,
        ProviderSettingsResult::Snapshot(_)
    ));
    held.get_ref()
        .set_read_timeout(Some(Duration::from_secs(2)))?;
    let closed = held.read_to_string(&mut String::new());
    assert!(
        closed.as_ref().err().is_none_or(|error| !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        )),
        "{closed:?}"
    );
    assert_eq!(request(&launch, "matou-role/opus", "revoked")?.0, 502);
    assert_eq!(
        request(&launch, "matou-role/sonnet", "other-account-still-live")?.0,
        200
    );

    let mut next = antigravity();
    next["subscription"]["credentialRef"] =
        json!({"name": "new-agy.json", "authIndex": "new-a-index"});
    write_config(&host, ANTIGRAVITY_ID, &[api(), codex, next.clone()])?;
    credential(
        &host,
        &next,
        &[
            "agy-opus",
            "agy-haiku",
            "agy-sonnet",
            "anthropic/claude-fable-5-2",
        ],
    )?;
    preferences(
        &mut host,
        json!({
            "opus": target(ANTIGRAVITY_ID, "agy-opus"),
            "fable": target(ANTIGRAVITY_ID, "anthropic/claude-fable-5-2"),
            "sonnet": target(ANTIGRAVITY_ID, "agy-sonnet"),
            "haiku": target(ANTIGRAVITY_ID, "agy-haiku"),
        }),
        Some(Value::Null),
        Some(json!({"mode":"follow","effort":"follow"})),
    )?;
    next_workspace(&mut host, &fixture.root.path().join("second-workspace"))?;
    host.input_bytes(b"claude\r")?;
    let replacement = fixture.launch(&mut host, "initial")?;
    assert_ne!(replacement.session, launch.session);
    assert_eq!(replacement.tz, "Asia/Singapore");
    assert!(
        request(&replacement, "matou-role/fable", "independent-fable")?
            .1
            .contains("matou-antigravity/anthropic/claude-fable-5-2")
    );
    assert_eq!(
        request(&launch, "matou-role/opus", "old-still-revoked")?.0,
        502
    );
    let status = egress(&mut host, Command::GetEgressStatus { request_id: 94 }, 94)?;
    assert!(status["sessionFamilies"][&replacement.session].is_null());
    stop(&mut host)
}

fn source_models(launch: &Launch) -> Result<(u16, String)> {
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, launch.url.port().unwrap()))?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    write!(
        socket,
        "GET {}/v1/models?limit=1 HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nx-api-key: discard-me\r\n\r\n",
        launch.url.path(),
    )?;
    response(BufReader::new(socket))
}

#[test]
fn subscription_snapshot_reuses_its_prebound_default_connection_for_models() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let codex = codex(false);
    // The provider's generic model is sonnet. Its configured Opus mapping
    // supplies the exact default subscription route for this snapshot.
    write_config(&host, CODEX_ID, &[api(), codex.clone()])?;
    credential(&host, &codex, &["codex-opus"])?;
    preferences(
        &mut host,
        json!({
            "opus": target(CODEX_ID, "codex-opus"), "sonnet": target("api", "api-primary"),
            "haiku": target("api", "api-primary")
        }),
        None,
        None,
    )?;
    host.input_bytes(b"claude\r")?;
    let launch = fixture.launch(&mut host, "initial")?;
    let (status, body) = source_models(&launch)?;
    assert_eq!(status, 200);
    assert!(body.contains("fixture-subscription-default"));
    let calls = router_events(&host, "inference-models")?;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["query"], "limit=1");
    assert_eq!(router_events(&host, "engine-start")?.len(), 1);
    stop(&mut host)
}

#[test]
fn complete_api_assignments_start_the_subscription_only_after_a_live_role_switch() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let agy = antigravity();
    write_config(&host, CODEX_ID, &[api(), codex(false), agy.clone()])?;
    credential(&host, &agy, &["agy-opus"])?;
    preferences(
        &mut host,
        json!({
            "opus": target("api", "api-primary"), "sonnet": target("api", "api-primary"),
            "haiku": target("api", "api-primary")
        }),
        None,
        None,
    )?;
    host.input_bytes(b"claude\r")?;
    let launch = fixture.launch(&mut host, "initial")?;
    assert_eq!(launch.args, ["--model", "matou-role/opus"]);
    let (status, body) = source_models(&launch)?;
    assert_eq!(status, 502);
    assert!(body.contains("Original supplier source connection was not bound at startup"));
    assert!(!host.data.join("model-router/keys.json").exists());
    assert!(router_events(&host, "engine-start")?.is_empty());

    let captured = fs::read(fixture.cli.with_extension("initial"))?;
    preferences(
        &mut host,
        json!({
            "opus": {"providerId": ANTIGRAVITY_ID, "model": "agy-opus", "effort": "high"},
            "sonnet": target("api", "api-primary"),
            "haiku": target("api", "api-primary")
        }),
        None,
        None,
    )?;
    let (status, body) = request(&launch, "matou-role/opus", "live-role-switch")?;
    assert_eq!(status, 200, "{body}");
    let events = router_events(&host, "message")?;
    let forwarded = events.last().context("router did not receive request")?;
    assert_eq!(forwarded["model"], "matou-antigravity/agy-opus");
    assert_eq!(forwarded["effort"]["effort"], "high");
    assert_eq!(fs::read(fixture.cli.with_extension("initial"))?, captured);
    assert_eq!(source_models(&launch)?.0, 502);
    stop(&mut host)
}

#[test]
fn claude_launch_uses_explicit_control_asset_root() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let assets = fixture.root.path().join("control assets");
    let plugin = assets.join("providers/claude-plugin");
    fs::create_dir_all(plugin.join(".claude-plugin"))?;
    fs::write(plugin.join(".claude-plugin/plugin.json"), "{}")?;
    let mut host = RuntimeChild::spawn_configured_with(
        fixture.root.path(),
        &format!("PROMPT='{PROMPT} '\n"),
        Path::new("/bin/zsh"),
        Some(&fixture.cli),
        |command| {
            command.env("MATOU_CONTROL_ASSET_ROOT", &assets);
        },
    )?;
    host.hello()?;
    write_config(&host, "api", &[api()])?;
    preferences(
        &mut host,
        json!({
            "opus": target("api", "api-primary"), "sonnet": target("api", "api-primary"),
            "haiku": target("api", "api-primary")
        }),
        None,
        None,
    )?;
    host.input_bytes(b"claude\r")?;
    let launch = fixture.launch(&mut host, "initial")?;
    assert_eq!(
        launch.args,
        [
            "--plugin-dir",
            plugin.to_str().unwrap(),
            "--model",
            "matou-role/opus"
        ]
    );
    stop(&mut host)
}

#[test]
fn subscription_router_recovers_a_live_process_with_a_hung_management_port() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let agy = antigravity();
    write_config(&host, ANTIGRAVITY_ID, &[api(), agy.clone()])?;
    credential(
        &host,
        &agy,
        &[
            "agy-opus",
            "agy-sonnet",
            "agy-haiku",
            "anthropic/claude-fable-5-2",
        ],
    )?;
    host.input_bytes(b"claude\r")?;
    let launch = fixture.launch(&mut host, "initial")?;
    let model = "matou-antigravity/matou-opus";
    let (status, body) = request(&launch, model, "warm-up")?;
    assert_eq!(status, 200, "{body}");
    let old = router_events(&host, "engine-start")?.pop().unwrap();

    let socket = gateway(
        &launch,
        json!({"model": model, "fixture": "recover-hung-engine"}),
        "",
    )?;
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(18)))?;
    let (status, body) = response(socket)?;
    assert_eq!(status, 200, "{body}");
    let starts = router_events(&host, "engine-start")?;
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[1]["port"], old["port"]);
    assert_shell_gone(old["pid"].as_u64().unwrap() as u32)?;
    assert!(!router_events(&host, "management-hang")?.is_empty());
    let exchanges: Vec<_> = router_events(&host, "message")?
        .into_iter()
        .filter(|row| row["operation"] == "recover-hung-engine")
        .collect();
    assert_eq!(exchanges.len(), 2);
    assert_eq!(exchanges[0]["port"], old["port"]);
    assert_eq!(exchanges[1]["port"], starts[1]["port"]);
    stop(&mut host)
}

#[test]
fn subscription_router_supervisor_replaces_a_hung_management_port_without_a_request() -> Result<()>
{
    let fixture = Fixture::new()?;
    let mut host = fixture.spawn(None)?;
    host.hello()?;
    let agy = antigravity();
    write_config(&host, ANTIGRAVITY_ID, &[api(), agy.clone()])?;
    credential(
        &host,
        &agy,
        &[
            "agy-opus",
            "agy-sonnet",
            "agy-haiku",
            "anthropic/claude-fable-5-2",
        ],
    )?;
    host.input_bytes(b"claude\r")?;
    let launch = fixture.launch(&mut host, "initial")?;
    let model = "matou-antigravity/matou-opus";
    let (status, body) = request(&launch, model, "warm-up")?;
    assert_eq!(status, 200, "{body}");
    let old = router_events(&host, "engine-start")?.pop().unwrap();

    // The inference stream is intentionally quiet while management remains
    // responsive. A scheduled probe must leave its generation and stream intact.
    let mut stream = gateway(
        &launch,
        json!({"model": model, "fixture": "slow-inference", "stream": true}),
        "",
    )?;
    let mut start = String::new();
    while !start.contains("event: message_start") {
        ensure!(
            stream.read_line(&mut start)? > 0,
            "Slow stream ended before its first event"
        );
    }
    let ready_count = router_events(&host, "credentials-ready")?.len();
    let deadline = Instant::now() + Duration::from_secs(13);
    while router_events(&host, "credentials-ready")?.len() == ready_count {
        ensure!(
            Instant::now() < deadline,
            "No management probe during slow inference"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(router_events(&host, "engine-start")?.len(), 1);
    fs::write(host.data.join("model-router/fixture-release-inference"), "")?;
    let mut end = String::new();
    stream.read_to_string(&mut end)?;
    assert!(end.contains("event: message_stop"), "{start}{end}");

    fs::write(
        host.data.join("model-router/fixture-management-hang"),
        format!("{} always", old["port"]),
    )?;

    let deadline = Instant::now() + Duration::from_secs(30);
    let replacement = loop {
        let starts = router_events(&host, "engine-start")?;
        if let [_, replacement] = starts.as_slice()
            && router_events(&host, "credentials-ready")?
                .iter()
                .any(|event| event["port"] == replacement["port"])
        {
            break replacement.clone();
        }
        ensure!(
            Instant::now() < deadline,
            "Background probe did not replace hung engine"
        );
        thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(router_events(&host, "management-hang")?.len(), 2);
    assert_ne!(replacement["port"], old["port"]);
    assert_shell_gone(old["pid"].as_u64().unwrap() as u32)?;
    let (status, body) = request(&launch, model, "after-supervisor-restart")?;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        router_events(&host, "message")?.last().unwrap()["port"],
        replacement["port"]
    );
    stop(&mut host)
}

#[test]
fn lazy_compaction_binds_only_on_request_and_watchdog_reaps_after_host_kill() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut seed = fixture.spawn_with_shell(None, &fixture.root.path().join("missing-shell"))?;
    seed.ready()?;
    let codex = codex(true);
    let agy = antigravity();
    write_config(&seed, ANTIGRAVITY_ID, &[api(), codex.clone(), agy.clone()])?;
    credential(
        &seed,
        &agy,
        &[
            "agy-opus",
            "agy-sonnet",
            "agy-haiku",
            "anthropic/claude-fable-5-2",
        ],
    )?;
    credential(&seed, &codex, &["codex-opus"])?;
    preferences(
        &mut seed,
        json!({}),
        None,
        Some(compact(CODEX_ID, "codex-compact")),
    )?;
    seed.send(Command::Shutdown)?;
    seed.closed()?;
    assert!(seed.wait()?.0.success());
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    db.execute(
        "UPDATE sessions SET kind='claude-code', status='created' WHERE id=?1",
        [&seed.session],
    )?;
    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let launch = fixture.launch(&mut host, "initial")?;
    assert_eq!(
        launch.config["modelOverrides"]["claude-fable-5-2"],
        "matou-antigravity/claude-fable-5-2"
    );
    assert!(
        !router_events(&host, "model-list")?
            .iter()
            .any(|event| event["name"] == CODEX_REF)
    );
    let compacted = response(gateway(
        &launch,
        json!({"model": "matou-antigravity/matou-opus"}),
        "x-claude-code-compaction: auto\r\n",
    )?)?;
    assert_eq!(compacted.0, 200);
    assert!(compacted.1.contains("matou-chatgpt/codex-compact"));
    assert!(
        router_events(&host, "model-list")?
            .iter()
            .any(|event| event["name"] == CODEX_REF)
    );
    let model_lists = router_events(&host, "model-list")?.len();
    let compact = || {
        response(gateway(
            &launch,
            json!({"model": "matou-antigravity/matou-opus"}),
            "x-claude-code-compaction: auto\r\n",
        )?)
    };
    assert_eq!(compact()?.0, 200);
    assert_eq!(router_events(&host, "model-list")?.len(), model_lists);

    assert!(matches!(
        settings(
            &mut host,
            Command::DeleteProvider {
                request_id: 95,
                cli: "claude-code".into(),
                id: CODEX_ID.into(),
            },
            95
        )?,
        ProviderSettingsResult::Error(_)
    ));
    preferences(
        &mut host,
        json!({}),
        None,
        Some(json!({"mode":"follow","effort":"follow"})),
    )?;
    assert!(matches!(
        settings(
            &mut host,
            Command::DeleteProvider {
                request_id: 195,
                cli: "claude-code".into(),
                id: CODEX_ID.into(),
            },
            195
        )?,
        ProviderSettingsResult::Snapshot(_)
    ));
    assert_eq!(compact()?.0, 502);
    let mut replacement = codex;
    replacement["subscription"]["credentialRef"] =
        json!({"name": "replacement-codex.json", "authIndex": "replacement-c-index"});
    write_config(&host, ANTIGRAVITY_ID, &[api(), agy, replacement.clone()])?;
    credential(&host, &replacement, &["codex-opus"])?;
    assert!(compact()?.1.contains("matou-chatgpt/codex-compact"));
    assert!(
        router_events(&host, "model-list")?
            .iter()
            .any(|event| event["name"] == "replacement-codex.json")
    );
    let engines = router_events(&host, "engine-start")?;
    assert_eq!(engines.len(), 1);
    host.child.kill()?;
    let (status, _) = host.wait()?;
    assert!(!status.success());
    assert_shell_gone(engines[0]["pid"].as_u64().unwrap() as u32)?;
    Ok(())
}

#[test]
fn quota_recovery_changes_only_haiku_then_resumes_the_same_conversation() -> Result<()> {
    let fixture = Fixture::new()?;
    fs::write(fixture.cli.with_extension("skip-messages"), "")?;
    let mut seed = fixture.spawn(None)?;
    seed.hello()?;
    let mut chat = codex(false);
    chat["name"] = json!("ChatGPT");
    let mut deep = api();
    deep["name"] = json!("DeepSeek");
    deep["effortMapping"] = json!({"haiku":"high"});
    let mut mini = deep.clone();
    mini["id"] = json!("mini");
    mini["name"] = json!("MiniMax");
    let mut invalid = mini.clone();
    invalid["id"] = json!("invalid-model");
    invalid["modelMapping"]["haiku"] = json!("removed");
    let official = json!({"id":"anthropic-official","name":"Anthropic 官方","builtIn":true,"cli":"claude-code","endpoint":"https://api.anthropic.com","model":""});
    write_config(&seed, "api", &[chat.clone(), mini, deep, invalid, official])?;
    let assignments = json!({"haiku":{"providerId":CODEX_ID,"model":"codex-haiku","effort":"medium"},
        "opus":target("api","api-primary"),"sonnet":target(CODEX_ID,"codex-sonnet")});
    preferences(&mut seed, assignments.clone(), None, None)?;
    credential(&seed, &chat, &["codex-haiku"])?;
    let path = seed.data.join("model-router/credentials").join(CODEX_REF);
    let mut file: Value = serde_json::from_slice(&fs::read(&path)?)?;
    file["quota_blocked"] = json!(true);
    file["next_retry_after"] = json!("2026-12-10T20:23:41.002118+08:00");
    file["quota"] = json!({"signals":{"X-Codex-Primary-Used-Percent":100,"X-Codex-Secondary-Used-Percent":97,
        "X-Codex-Primary-Reset-At":1796905421,"X-Codex-Secondary-Reset-At":1796991821}});
    fs::write(&path, file.to_string())?;
    stop(&mut seed)?;
    let db = Connection::open(seed.data.join("matou.sqlite"))?;
    db.execute(
        "UPDATE sessions SET kind='claude-code' WHERE id=?",
        [&seed.session],
    )?;
    db.execute("INSERT INTO provider_bindings (id,session_id,provider,provider_session_id,resume_state,metadata_json,created_at,updated_at,validated_at)
        VALUES ('quota-binding',?,'claude-code',?,'available',?,1,1,1)",rusqlite::params![seed.session,PARENT,json!({"providerConfigId":CODEX_ID,"assignedRole":"haiku","model":"codex-haiku","permissionMode":"default"}).to_string()])?;
    let mut host = fixture.spawn(None)?;
    host.connect()?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(g) = host.event(deadline, true)?
            && let Some(node) = g["nodes"].as_array().and_then(|nodes| {
                nodes
                    .iter()
                    .find(|n| n["providerRestoreIssue"]["kind"] == "quota")
            })
        {
            println!("QUOTA_GRAPH={node}");
            break;
        }
    }
    let read = |host: &mut RuntimeChild, request_id: u64| -> Result<Value> {
        host.send(Command::GetClaudeQuotaRecovery {
            session_id: host.session.clone(),
            request_id,
        })?;
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Event::Graph(g) = host.event(deadline, true)?
                && g["requestId"] == request_id
                && g["type"] == "claudeQuotaRecoveryResult"
            {
                println!(
                    "QUOTA_OPTIONS={}",
                    json!({"requestId":request_id,"result":g["result"]})
                );
                return Ok(g["result"].clone());
            }
        }
    };
    let options = read(&mut host, 12)?;
    assert_eq!(options["role"], "haiku");
    assert_eq!(options["currentProviderId"], CODEX_ID);
    assert_eq!(options["roleLabel"], "Haiku");
    let rows = options["options"].as_array().unwrap();
    assert_eq!(
        rows.iter().filter(|row| row["recommended"] == true).count(),
        1
    );
    assert!(rows.iter().any(|row| row["providerId"] == "api"
        && row["recommended"] == true
        && row["usage"].is_null()));
    assert!(rows.iter().any(|row| row["providerId"] == "mini"));
    assert!(!rows.iter().any(|row| row["providerId"] == "invalid-model"));
    for row in rows {
        matou_native_core::provider_launch::validate_claude_role_assignments(
            &host.data,
            &json!({"haiku":{"providerId":row["providerId"],"model":row["model"],"effort":row["effort"]}}),
        )?;
    }
    let blocked = rows.iter().find(|r| r["providerId"] == CODEX_ID).unwrap();
    assert_eq!(blocked["status"], "quota");
    assert_eq!(blocked["retryAt"], options["issue"]["retryAt"]);
    assert_eq!(blocked["retryAt"], 1796905421002_i64);
    assert_eq!(blocked["usage"]["weekly"]["used"].as_f64(), Some(97.0));
    file["quota"] = Value::Null;
    fs::write(&path, file.to_string())?;
    let reduced = read(&mut host, 13)?;
    assert!(
        reduced["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["providerId"] == CODEX_ID)
            .unwrap()["usage"]
            .is_null()
    );
    let apply = |host: &mut RuntimeChild, request_id| {
        host.send(Command::ApplyClaudeQuotaRecovery {
            request_id,
            session_id: host.session.clone(),
            role: "haiku".into(),
            provider_id: "api".into(),
            model: "api-primary".into(),
            effort: "high".into(),
        })
    };
    // Force the actual preferences transaction to fail, without changing the table.
    db.execute_batch("CREATE TRIGGER refuse_quota_save BEFORE UPDATE ON preferences WHEN OLD.key='agent.modelPreferences' BEGIN SELECT RAISE(ABORT,'fixture-save'); END;")?;
    apply(&mut host, 14)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(g) = host.event(deadline, true)?
            && g["requestId"] == 14
        {
            assert!(g["error"].is_string());
            break;
        }
    }
    assert_eq!(
        claude_binding(&db, &host.session)?.unwrap().restore_state,
        "failed"
    );
    assert_eq!(
        matou_native_core::sessions::read_claude_role_assignments(&db)["haiku"].provider_id,
        CODEX_ID
    );
    assert!(!fixture.cli.with_extension("resume").exists());
    db.execute_batch("DROP TRIGGER refuse_quota_save")?;
    // The account can lose its quota after the menu check but before preparation.
    let mut ready = file.clone();
    ready["quota_blocked"] = json!(false);
    fs::write(&path, ready.to_string())?;
    file["next_retry_after"] = json!("2026-12-11T20:23:41+08:00");
    fs::write(
        host.data.join("model-router/fixture-next-credential"),
        json!({"name":CODEX_REF,"value":file}).to_string(),
    )?;
    host.send(Command::ApplyClaudeQuotaRecovery {
        request_id: 17,
        session_id: host.session.clone(),
        role: "haiku".into(),
        provider_id: CODEX_ID.into(),
        model: "codex-haiku".into(),
        effort: "medium".into(),
    })?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(g) = host.event(deadline, true)?
            && g["requestId"] == 17
        {
            assert_eq!(g["result"]["restored"], false, "{g}");
            assert_eq!(g["result"]["issue"]["kind"], "quota");
            assert_eq!(g["result"]["issue"]["retryAt"], 1796991821000_i64);
            break;
        }
    }
    apply(&mut host, 15)?;
    apply(&mut host, 16)?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(g) = host.event(deadline, true)?
            && g["requestId"] == 16
        {
            assert!(g["error"].is_string());
            break;
        }
    }
    let resumed = fixture.launch(&mut host, "resume")?;
    post_claude_identity(&resumed.settings, PARENT, "default", "matou-role/haiku")?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Event::Graph(g) = host.event(deadline, true)?
            && g["requestId"] == 15
        {
            assert_eq!(g["result"]["restored"], true, "{g}");
            break;
        }
    }
    let after = matou_native_core::sessions::read_claude_role_assignments(&db);
    assert_eq!(after["haiku"].provider_id, "api");
    assert_eq!(after["sonnet"].provider_id, CODEX_ID);
    assert_eq!(serde_json::to_value(&after["opus"])?, assignments["opus"]);
    let binding = claude_binding(&db, &host.session)?.unwrap();
    assert_eq!(binding.provider_session_id, PARENT);
    assert_eq!(binding.metadata["providerConfigId"], "api");
    assert!(binding.metadata.get("restoreIssue").is_none());
    stop(&mut host)
}
