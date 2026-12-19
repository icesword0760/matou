//! RuntimeHost, PTY and authenticated callbacks with a local agy fixture.
#![cfg(unix)]

use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use matou_native_runtime::host::{
    Command, Event, ForkPlacement, ForkWorktreeMode, LaunchOptions, OfflineFixtures, RuntimeHost,
    STORAGE_READ_ONLY,
};
use serde_json::{Value, json};
use tempfile::TempDir;

const SOURCE: &str = "agy-source-fixture";
const OTHER: &str = "agy-other-fixture";
const CHILD: &str = "agy-child-fixture";
const TIMEOUT: Duration = Duration::from_secs(12);
const SETTINGS: &str = r#"{"fixture":"existing settings"}"#;

struct Fixture {
    _root: TempDir,
    data: PathBuf,
    cwd: PathBuf,
    shell_home: PathBuf,
    executable: PathBuf,
    traces: PathBuf,
}

impl Fixture {
    // Freshly generated executable scripts can stall before /bin/sh starts
    // on macOS. Keep the entry point stable and read each fixture as data.
    fn agy_driver() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/agy-runner.sh")
    }

    fn new() -> Result<Self> {
        // Respect the isolated test TMPDIR so control/runtime.sock fits sun_path.
        let root = tempfile::Builder::new().prefix("ag-").tempdir()?;
        let path = root.path().canonicalize()?;
        let fixture = Self {
            _root: root,
            data: path.join("data"),
            cwd: path.join("workspace"),
            shell_home: path.join("shell-home"),
            executable: path.join("agy"),
            traces: path.join("traces"),
        };
        for directory in [&fixture.cwd, &fixture.shell_home, &fixture.traces] {
            fs::create_dir_all(directory)?;
        }
        fs::write(fixture.shell_home.join(".zshrc"), "PROMPT='FIXTURE> '\n")?;
        fs::create_dir(fixture.shell_home.join(".gemini"))?;
        fs::write(fixture.shell_home.join(".gemini/settings.json"), SETTINGS)?;
        fs::write(
            &fixture.executable,
            r#"#!/bin/sh
set -eu
if [ "${1:-}" = --gemini_dir ]; then
  case "${3:-}" in
    --version) echo 1.5.30; exit 0;;
    login) if [ -n "${AGY_LLM_GATEWAY_URL:-}" ];then echo "Signed in via Enterprise LLM Gateway ($AGY_LLM_GATEWAY_URL).";else echo "Not signed in.";fi;exit 0;;
  esac
fi
[ -z "${CLAUDECODE:-}" ] && [ "${MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE:-}" != "stale-file" ] && [ -f "${MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE:-}" ]
[ "${MATOU_PROVIDER_HOOK_PROFILE:-}" = 'antigravity' ]
[ -f "$HOME/.gemini/settings.json" ]
trace="$AGY_TEST_TRACES/$MATOU_PROVIDER_HOOK_TOKEN"
mkdir "$trace"
printf '%s\n' "$@" > "$trace/args"
pwd -P > "$trace/cwd"
printf '%s\n' "$HOME" "$MATOU_PROVIDER_HOOK_URL" "$MATOU_PROVIDER_HOOK_TOKEN" \
  "$MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE" > "$trace/launch"
if [ -n "${MATOU_AGY_WINDOW_MODEL:-}" ]; then
 test -z "${AGY_LLM_GATEWAY_MODELS:-}"
 echo "$MATOU_AGY_WINDOW_MODEL" > "$trace/window-model"
 echo "$AGY_LLM_GATEWAY_URL" > "$trace/destination"
fi
echo AGY_FIXTURE_READY
touch "$trace/ready"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$trace/input"
  [ "$line" != /exit ] || exit 17
done
"#,
        )?;
        fs::set_permissions(&fixture.executable, fs::Permissions::from_mode(0o700))?;
        Ok(fixture)
    }

    fn plugin(&self) -> PathBuf {
        self.shell_home.join(".gemini/config/plugins/matou")
    }

    fn history_file(&self) -> PathBuf {
        self.shell_home
            .join(".gemini/antigravity-cli/cache/conversation_metadata.json")
    }

    fn write_history(&self, title: &str) -> Result<()> {
        let history = self.history_file();
        fs::create_dir_all(history.parent().unwrap())?;
        fs::write(
            &history,
            serde_json::to_vec(&json!({"conversations": {
                SOURCE: {"last_modified_time": 200, "summary": {
                    "AppDataDir": "antigravity-cli", "WorkspaceURIs": [&self.cwd],
                    "Title": title, "NumSteps": 2,
                }},
                OTHER: {"last_modified_time": 100, "summary": {
                    "AppDataDir": "antigravity-cli", "WorkspaceURIs": [&self.cwd],
                    "Title": "Another conversation",
                }},
            }}))?,
        )?;
        let transcript = history.parent().unwrap().parent().unwrap().join(format!(
            "brain/{SOURCE}/.system_generated/logs/transcript.jsonl"
        ));
        fs::create_dir_all(transcript.parent().unwrap())?;
        fs::write(
            transcript,
            concat!(
                "{\"source\":\"USER_EXPLICIT\",\"content\":\"find fixture needle\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"content\":\"found fixture needle\"}\n",
            ),
        )?;
        Ok(())
    }

    fn start(&self) -> Result<RuntimeHost> {
        self.start_with_commands(&[])
    }

    fn start_with_commands(&self, overrides: &[&str]) -> Result<RuntimeHost> {
        let (options, fixtures) = self.launch_options(overrides);
        RuntimeHost::start_with_offline_fixtures(options, fixtures)
    }

    fn launch_options(&self, overrides: &[&str]) -> (LaunchOptions, OfflineFixtures) {
        (
            LaunchOptions {
                data_root: self.data.clone(),
                workspace: self.cwd.clone(),
                shell_home: self.shell_home.clone(),
                shell: "/bin/zsh".into(),
            },
            OfflineFixtures {
                dsh_session_root: Some(self.shell_home.join("dsh-sessions")),
                provider_environment: Some(
                    [
                        ("PATH".into(), "/usr/bin:/bin".into()),
                        (
                            "MATOU_DSH_COMMAND".into(),
                            self.executable.clone().into_os_string(),
                        ),
                        ("HOME".into(), self.traces.clone().into_os_string()),
                        (
                            "MATOU_ANTIGRAVITY_COMMAND".into(),
                            Self::agy_driver().into_os_string(),
                        ),
                        (
                            "AGY_TEST_TRACES".into(),
                            self.traces.clone().into_os_string(),
                        ),
                        ("MATOU_PROVIDER_HOOK_URL".into(), "stale-hook".into()),
                        ("MATOU_PROVIDER_HOOK_PROFILE".into(), "claude-code".into()),
                        (
                            "MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE".into(),
                            "stale-file".into(),
                        ),
                        ("CLAUDECODE".into(), "stale-caller".into()),
                        ("GEMINI_API_KEY".into(), "stale-gemini".into()),
                        ("AGY_LLM_GATEWAY_HEADERS".into(), "stale-header".into()),
                    ]
                    .into_iter()
                    .chain(
                        overrides
                            .iter()
                            .map(|key| ((*key).into(), self.executable.clone().into_os_string())),
                    )
                    .collect(),
                ),
                ..Default::default()
            },
        )
    }

    fn run(&self, count: usize) -> Result<Run> {
        let trace = wait(|| {
            let mut ready = fs::read_dir(&self.traces)?
                .collect::<std::io::Result<Vec<_>>>()?
                .into_iter()
                .map(|entry| entry.path())
                .filter(|path| path.join("ready").is_file())
                .collect::<Vec<_>>();
            if ready.len() < count {
                return Ok(None);
            }
            ready.sort_by_key(|trace| {
                fs::metadata(trace.join("ready"))
                    .unwrap()
                    .modified()
                    .unwrap()
            });
            Ok(Some(ready.pop().unwrap()))
        })
        .with_context(|| format!("waiting for fixture PTY run {count}"))?;
        let launch = fs::read_to_string(trace.join("launch"))?;
        let mut lines = launch.lines();
        let home = PathBuf::from(lines.next().context("Missing fixture agent home")?);
        assert_eq!(home, self.shell_home);
        let endpoint = lines
            .next()
            .context("Missing fixture hook endpoint")?
            .to_owned();
        let token = lines
            .next()
            .context("Missing fixture hook token")?
            .to_owned();
        let system_message = PathBuf::from(
            lines
                .next()
                .context("Missing fixture system message path")?,
        );
        assert!(system_message.starts_with(self.data.join("provider-hooks")));
        let args = fs::read_to_string(trace.join("args"))?
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(args.first().map(String::as_str), Some("--settings"));
        let settings: Value = serde_json::from_slice(&fs::read(&args[1])?)?;
        assert_eq!(settings["statusLine"]["stack_with_default"], false);
        Ok(Run {
            home,
            endpoint,
            token,
            system_message,
            statusline: settings["statusLine"]["command"]
                .as_str()
                .context("Missing statusline command")?
                .into(),
            args,
            trace,
        })
    }

    fn promote(&self, host: &RuntimeHost, session: &str) -> Result<()> {
        input(host, session, b"agy --mode=plan\r")?;
        graph(host, |graph| {
            node(graph, session)["currentMode"] == "antigravity"
        })?;
        Ok(())
    }
}

struct Run {
    home: PathBuf,
    endpoint: String,
    token: String,
    system_message: PathBuf,
    statusline: String,
    args: Vec<String>,
    trace: PathBuf,
}

impl Run {
    fn hook(&self, event: &str, conversation: &str) -> Result<()> {
        let code = self.post(
            "",
            json!({
                "hookEventName": event, "conversationId": conversation,
                "lastAssistantMessage": "Fixture completed",
            }),
        )?;
        assert_eq!(code, 200);
        Ok(())
    }

    fn status(&self, conversation: &str, state: &str) -> Result<()> {
        let code = self.post(
            "?kind=statusline",
            json!({
                "conversation_id": conversation, "agent_state": state, "cycle_mode": "plan",
            }),
        )?;
        assert_eq!(code, 200);
        Ok(())
    }

    fn post(&self, query: &str, payload: Value) -> Result<u16> {
        Self::post_to(&self.endpoint, query, payload)
    }

    fn post_to(endpoint: &str, query: &str, payload: Value) -> Result<u16> {
        let endpoint = endpoint
            .strip_prefix("http://127.0.0.1:")
            .context("Hook escaped loopback")?;
        let (port, path) = endpoint.split_once('/').context("Invalid hook endpoint")?;
        let mut stream = TcpStream::connect(("127.0.0.1", port.parse()?))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        let body = payload.to_string();
        write!(
            stream,
            "POST /{path}{query} HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        Ok(response
            .split_ascii_whitespace()
            .nth(1)
            .context("Missing hook HTTP response")?
            .parse()?)
    }

    fn run_native_hook(&self, command: &str, event: &str, payload: Value) -> Result<Vec<u8>> {
        // This in-process RuntimeHost generates commands for the test host.
        // Verify that executable and pass the generated arguments to the Cargo binary.
        let test_host = std::env::current_exe()?;
        let test_host = test_host.to_str().context("Invalid test host path")?;
        let prefix = format!("'{}' ", test_host.replace('\'', "'\\''"));
        let args: Vec<_> = command
            .strip_prefix(&prefix)
            .context("Native hook command does not select the current host")?
            .split_ascii_whitespace()
            .collect();
        assert_eq!(args, ["--hook", "agy", event]);

        let mut child = Process::new(env!("CARGO_BIN_EXE_matou-native-runtime"))
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .envs(
                fs::read_to_string(self.trace.join("destination"))
                    .ok()
                    .into_iter()
                    .flat_map(|url| {
                        [
                            ("AGY_LLM_GATEWAY_URL", url.trim().to_owned()),
                            if let Ok(model)=fs::read_to_string(self.trace.join("window-model")){
                                ("MATOU_AGY_WINDOW_MODEL",model.trim().to_owned())
                            }else{("AGY_LLM_GATEWAY_MODELS", fs::read_to_string(self.trace.join("gateway-model")).unwrap_or_default().trim().to_owned())},
                            ("AGY_LLM_GATEWAY_WIRE_PROTOCOL", "genai".to_owned()),
                        ]
                    }),
            )
            .env("MATOU_PROVIDER_HOOK_URL", &self.endpoint)
            .env("MATOU_PROVIDER_HOOK_TOKEN", &self.token)
            .env("MATOU_PROVIDER_HOOK_PROFILE", "antigravity")
            .env(
                "MATOU_ANTIGRAVITY_SYSTEM_MESSAGE_FILE",
                &self.system_message,
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("Missing native hook stdin")?
            .write_all(&serde_json::to_vec(&payload)?)?;
        let output = child.wait_with_output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(output.stdout)
    }

    fn run_statusline(&self, conversation: &str, state: &str) -> Result<()> {
        let output = self.run_native_hook(
            &self.statusline,
            "statusline",
            json!({"conversation_id": conversation, "agent_state": state, "cycle_mode": "plan"}),
        )?;
        assert!(output.is_empty());
        Ok(())
    }

    fn resume_arg(&self) -> Option<&str> {
        self.args
            .windows(2)
            .find(|args| args[0] == "--conversation")
            .map(|args| args[1].as_str())
    }

    fn input_log(&self) -> String {
        fs::read_to_string(self.trace.join("input")).unwrap_or_default()
    }
}

fn wait<T>(mut poll: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let end = Instant::now() + TIMEOUT;
    loop {
        if let Some(found) = poll()? {
            return Ok(found);
        }
        ensure!(Instant::now() < end, "Timed out waiting for Runtime");
        thread::sleep(Duration::from_millis(5));
    }
}

fn send(host: &RuntimeHost, command: Command) -> Result<()> {
    host.commands
        .send(command)
        .map_err(|_| anyhow::anyhow!("Runtime command channel closed"))
}

fn input(host: &RuntimeHost, session: &str, bytes: &[u8]) -> Result<()> {
    send(
        host,
        Command::Input {
            session_id: session.into(),
            bytes: bytes.to_vec(),
            defer_ordering: false,
        },
    )
}

fn receive<T>(host: &RuntimeHost, mut accept: impl FnMut(Event) -> Option<T>) -> Result<T> {
    wait(|| {
        while let Ok(event) = host.events.try_recv() {
            match &event {
                Event::Frame {
                    session_id,
                    sequence,
                    ..
                } => send(
                    host,
                    Command::Applied {
                        session_id: session_id.clone(),
                        sequence: *sequence,
                    },
                )?,
                Event::Diagnostic(message) => eprintln!("Runtime diagnostic: {message}"),
                Event::Closed => bail!("Runtime closed during verification"),
                _ => {}
            }
            if let Some(value) = accept(event) {
                return Ok(Some(value));
            }
        }
        Ok(None)
    })
}

fn ready(host: &RuntimeHost) -> Result<(String, String)> {
    receive(host, |event| match event {
        Event::Ready { graph, .. } => Some((
            graph["sceneId"].as_str()?.to_owned(),
            graph["focusedSessionId"].as_str()?.to_owned(),
        )),
        _ => None,
    })
}

fn graph(host: &RuntimeHost, predicate: impl Fn(&Value) -> bool) -> Result<Value> {
    receive(host, |event| match event {
        Event::Graph(graph) | Event::Navigation { graph, .. } if predicate(&graph) => Some(graph),
        _ => None,
    })
}

fn node<'a>(graph: &'a Value, session: &str) -> &'a Value {
    graph["nodes"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|node| node["sessionId"] == session)
        .unwrap_or(&Value::Null)
}

fn identity(host: &RuntimeHost, session: &str, result: &str) -> Result<Value> {
    let predicate = |value: &Value| {
        value["sessionId"] == session
            && value["provider"] == "antigravity"
            && value["result"] == result
    };
    let projection = graph(host, |graph| {
        graph["providerIdentityEvents"]
            .as_array()
            .into_iter()
            .flatten()
            .any(predicate)
    })
    .with_context(|| format!("waiting for Antigravity identity {result}"))?;
    Ok(projection["providerIdentityEvents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|value| predicate(value))
        .unwrap()
        .clone())
}

fn reply(host: &RuntimeHost, command: Command, id: u64, kind: &str) -> Result<Value> {
    send(host, command)?;
    graph(host, |graph| {
        graph["requestId"] == id && graph["type"] == kind
    })
    .with_context(|| format!("waiting for {kind} request {id}"))
}

fn load(host: &RuntimeHost, id: u64, session: &str, conversation: &str) -> Result<Value> {
    reply(
        host,
        Command::LoadAntigravitySession {
            request_id: id,
            session_id: session.into(),
            provider_session_id: conversation.into(),
        },
        id,
        "antigravitySessionLoadResult",
    )
}

fn browse(fixture: &Fixture, host: &RuntimeHost) -> Result<()> {
    let cwd = fixture.cwd.to_string_lossy().into_owned();
    let list = reply(
        host,
        Command::ListAntigravitySessions {
            request_id: 1,
            cwd: cwd.clone(),
            query: String::new(),
            full_text: false,
            offset: None,
            limit: Some(1),
        },
        1,
        "antigravitySessionListResult",
    )?;
    assert_eq!(list["result"]["total"], 2, "{list}");
    assert_eq!(list["result"]["hasMore"], true);
    assert_eq!(list["result"]["sessions"][0]["providerSessionId"], SOURCE);
    let detail = reply(
        host,
        Command::GetAntigravitySession {
            request_id: 2,
            cwd: cwd.clone(),
            provider_session_id: SOURCE.into(),
            before_event_index: Some(2),
            around_event_index: None,
            limit: Some(1),
        },
        2,
        "antigravitySessionDetailResult",
    )?;
    assert_eq!(
        detail["result"]["events"][0]["text"], "find fixture needle",
        "{detail}"
    );
    let search = reply(
        host,
        Command::SearchAntigravitySession {
            request_id: 3,
            cwd,
            provider_session_id: SOURCE.into(),
            query: "FIXTURE NEEDLE".into(),
            offset: Some(1),
            limit: Some(1),
        },
        3,
        "antigravitySessionSearchResult",
    )?;
    assert_eq!(search["result"]["total"], 2, "{search}");
    assert_eq!(search["result"]["hits"][0]["eventIndex"], 2);
    Ok(())
}

#[test]
fn project_catalog_previews_searches_and_loads_another_worktree() -> Result<()> {
    use matou_native_runtime::host::{ProjectSessionCatalogOperation, ProjectSessionProvider};

    let fixture = Fixture::new()?;
    let git = |args: &[&str]| -> Result<()> {
        let output = Process::new("/usr/bin/git")
            .current_dir(&fixture.cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(args)
            .output()?;
        ensure!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    };
    git(&["init", "--initial-branch=main"])?;
    git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "-m",
        "fixture",
    ])?;
    let linked = fixture.cwd.parent().unwrap().join("agy-linked");
    git(&[
        "worktree",
        "add",
        "-b",
        "agy-linked",
        linked.to_str().unwrap(),
    ])?;
    let unrelated = fixture.cwd.parent().unwrap().join("unrelated");
    fs::create_dir(&unrelated)?;
    fixture.write_history("Linked conversation")?;
    let mut metadata: Value = serde_json::from_slice(&fs::read(fixture.history_file())?)?;
    metadata["conversations"][SOURCE]["summary"]["WorkspaceURIs"] = json!([linked]);
    metadata["conversations"][OTHER]["summary"]["WorkspaceURIs"] = json!([unrelated]);
    fs::write(fixture.history_file(), serde_json::to_vec(&metadata)?)?;

    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    let cwd = fixture.cwd.display().to_string();
    let project = |request_id, operation| -> Result<Value> {
        send(
            &host,
            Command::ProjectSessionCatalog {
                request_id,
                provider: ProjectSessionProvider::Antigravity,
                cwd: cwd.clone(),
                workspace_root: Some(cwd.clone()),
                operation,
            },
        )?;
        let projection = graph(&host, |graph| {
            [
                "providerSessionCatalogResults",
                "providerSessionDetailResults",
            ]
            .iter()
            .any(|key| {
                graph[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|row| row["requestId"] == request_id)
            })
        })?;
        [
            "providerSessionCatalogResults",
            "providerSessionDetailResults",
        ]
        .iter()
        .find_map(|key| {
            projection[key]
                .as_array()?
                .iter()
                .find(|row| row["requestId"] == request_id)
                .cloned()
        })
        .context("project catalog reply")
    };
    let list = project(
        101,
        ProjectSessionCatalogOperation::List {
            query: String::new(),
            offset: None,
            limit: None,
        },
    )?;
    assert_eq!(list["total"], 1, "{list}");
    assert_eq!(list["sessions"][0]["providerSessionId"], SOURCE);
    let detail = project(
        102,
        ProjectSessionCatalogOperation::Detail {
            provider_session_id: SOURCE.into(),
            start_event_index: None,
            before_event_index: None,
            around_event_index: None,
            limit: None,
        },
    )?;
    assert_eq!(
        detail["events"][0]["text"], "find fixture needle",
        "{detail}"
    );
    let search = project(
        103,
        ProjectSessionCatalogOperation::Search {
            provider_session_id: SOURCE.into(),
            query: "needle".into(),
            offset: None,
            limit: None,
        },
    )?;
    assert_eq!(search["search"], true);
    assert_eq!(search["total"], 2, "{search}");
    assert_eq!(
        load(&host, 104, &session, SOURCE)?["result"]["status"],
        "restoring"
    );
    let run = fixture.run(1)?;
    assert_eq!(run.resume_arg(), Some(SOURCE));
    assert_eq!(
        Path::new(fs::read_to_string(run.trace.join("cwd"))?.trim()),
        linked.canonicalize()?
    );
    run.status(SOURCE, "idle")?;
    identity(&host, &session, "confirmed")?;
    let database = rusqlite::Connection::open(fixture.data.join("matou.sqlite"))?;
    let card =
        matou_native_core::sessions::get_session(&database, &session)?.context("loaded card")?;
    assert_eq!(Path::new(&card.cwd), linked.canonicalize()?);
    const MANUAL_TITLE: &str = "制作皮肤";
    send(
        &host,
        Command::SetSessionTitle {
            session_id: session.clone(),
            title: Some(MANUAL_TITLE.into()),
        },
    )?;
    graph(&host, |graph| {
        node(graph, &session)["title"] == MANUAL_TITLE
    })?;
    for (request_id, query, expected) in [(105, MANUAL_TITLE, 1), (106, "Linked conversation", 0)] {
        let list = project(
            request_id,
            ProjectSessionCatalogOperation::List {
                query: query.into(),
                offset: None,
                limit: None,
            },
        )?;
        assert_eq!(list["total"], expected, "{list}");
        if expected == 1 {
            assert_eq!(list["sessions"][0]["providerSessionId"], SOURCE);
            assert_eq!(list["sessions"][0]["title"], MANUAL_TITLE);
        }
    }
    let list = reply(
        &host,
        Command::ListAntigravitySessions {
            request_id: 107,
            cwd: linked.to_string_lossy().into_owned(),
            query: MANUAL_TITLE.into(),
            full_text: false,
            offset: None,
            limit: None,
        },
        107,
        "antigravitySessionListResult",
    )?;
    assert_eq!(list["result"]["sessions"][0]["title"], MANUAL_TITLE);
    host.shutdown()
}

#[test]
fn promotion_installs_and_repairs_plugin_and_projects_authenticated_activity() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.write_history("Observed title")?;
    let plugin = fixture.plugin();
    let third_party = plugin.with_file_name("third-party");
    fs::create_dir_all(&third_party)?;
    let third_party_manifest = third_party.join("plugin.json");
    let third_party_contents = r#"{"name":"third-party"}"#;
    fs::write(&third_party_manifest, third_party_contents)?;
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    let first = fixture.run(1)?;
    let egress = reply(
        &host,
        Command::GetEgressStatus { request_id: 90 },
        90,
        "egressStatusResult",
    )?;
    assert_eq!(
        egress["result"]["sessionFamilies"][&session],
        json!(["google"])
    );
    assert!(first.args.windows(2).any(|args| args == ["--mode", "plan"]));
    assert!(first.resume_arg().is_none());
    let managed_hook = plugin.join("hooks.json");
    let contents = fs::read(&managed_hook)?;
    let hooks: Value = serde_json::from_slice(&contents)?;
    let startup = hooks["matou"]["SessionStart"][0]["command"]
        .as_str()
        .context("Missing managed SessionStart command")?;
    for legacy in ["hooks/session-start.sh", "hooks/matou-hook.sh"] {
        assert!(!plugin.join(legacy).exists());
    }
    let version = fs::metadata(plugin.join("plugin.json"))?.modified()?;
    assert_eq!(
        fs::read_to_string(fixture.shell_home.join(".gemini/settings.json"))?,
        SETTINGS
    );
    assert_eq!(
        fs::read_to_string(third_party_manifest)?,
        third_party_contents
    );
    assert!(!fixture.traces.join(".gemini").exists());

    let injected = first.run_native_hook(
        startup,
        "session-start",
        json!({
            "data": {"conversationId": SOURCE, "cwd": fixture.cwd}, "event": "SessionStart",
        }),
    )?;
    assert_eq!(injected, fs::read(&first.system_message)?);
    assert_eq!(
        identity(&host, &session, "confirmed")?["providerSessionId"],
        SOURCE
    );
    first.run_statusline(SOURCE, "working")?;
    let working = graph(&host, |graph| {
        node(graph, &session)["workStatus"] == "running"
    })
    .context("statusline running")?;
    assert_eq!(node(&working, &session)["historyProviderSessionId"], SOURCE);
    first.hook("PreInvocation", SOURCE)?;
    first.hook("Stop", SOURCE)?;
    let stopped = graph(&host, |graph| {
        node(graph, &session)["providerTitle"] == "Observed title"
            && graph["agentNotifications"]
                .as_array()
                .is_some_and(|items| !items.is_empty())
    })
    .context("Stop title and notification")?;
    assert_eq!(node(&stopped, &session)["workStatus"], "idle");
    assert_eq!(node(&stopped, &session)["canFork"], true);

    send(
        &host,
        Command::SetSessionTitle {
            session_id: session.clone(),
            title: Some("Manual title".into()),
        },
    )?;
    graph(&host, |graph| {
        node(graph, &session)["titleSource"] == "manual"
    })?;
    first.hook("Stop", SOURCE)?;
    // Hook completion can precede the asynchronous catalog update.
    graph(&host, |graph| {
        graph["agentNotifications"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    })?;
    fixture.write_history("Later automatic title")?;
    let titled = graph(&host, |graph| {
        node(graph, &session)["providerTitle"] == "Later automatic title"
    })?;
    assert_eq!(node(&titled, &session)["title"], "Manual title");

    // Reload on the same card to exercise replacement and run token retirement.
    assert_eq!(
        load(&host, 4, &session, SOURCE)?["result"]["status"],
        "restoring"
    );
    let second = fixture.run(2)?;
    assert_eq!(second.resume_arg(), Some(SOURCE));
    assert!(
        second
            .args
            .windows(2)
            .any(|args| args == ["--mode", "plan"])
    );
    assert_eq!(
        fs::metadata(plugin.join("plugin.json"))?.modified()?,
        version
    );
    assert_eq!(fs::read(&managed_hook)?, contents);
    assert_eq!(
        first.post("", json!({"hookEventName":"Stop", "conversationId": OTHER}))?,
        200
    );
    assert_eq!(
        identity(&host, &session, "rejected")?["reason"],
        "retired-run"
    );
    second.status(SOURCE, "idle")?;
    assert_eq!(
        identity(&host, &session, "confirmed")?["providerSessionId"],
        SOURCE
    );
    let reloaded = matou_native_core::sessions::get_session(
        &rusqlite::Connection::open(fixture.data.join("matou.sqlite"))?,
        &session,
    )?
    .context("reloaded card")?;
    assert_eq!(reloaded.title, "Manual title");
    assert_eq!(reloaded.title_source.as_deref(), Some("manual"));
    assert_eq!(
        reloaded.provider_title.as_deref(),
        Some("Later automatic title")
    );
    fs::write(&managed_hook, "broken")?;
    assert_eq!(
        load(&host, 5, &session, SOURCE)?["result"]["status"],
        "restoring"
    );
    let third = fixture.run(3)?;
    assert_eq!(fs::read(&managed_hook)?, contents);
    third.status(SOURCE, "idle")?;
    assert_eq!(
        identity(&host, &session, "confirmed")?["providerSessionId"],
        SOURCE
    );
    host.shutdown()
}

#[test]
fn restart_opens_never_bound_card_then_resumes_its_binding_without_workspace_uris() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.write_history("Bound conversation")?;
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    let first = fixture.run(1)?;
    assert_eq!(first.resume_arg(), None);
    // The first frame can precede the committed Shell-to-provider handoff.
    // Input reaches the stub only after the host releases the promotion queue.
    input(&host, &session, b"fixture-ready\r")?;
    wait(|| Ok(first.input_log().contains("fixture-ready").then_some(())))?;
    host.shutdown()?;

    let mut host = fixture.start()?;
    assert_eq!(ready(&host)?.1, session);
    let fresh = fixture.run(2)?;
    assert_eq!(fresh.resume_arg(), None);
    fresh.status(SOURCE, "idle")?;
    assert_eq!(
        identity(&host, &session, "confirmed")?["restoreState"],
        "none"
    );
    host.shutdown()?;
    assert_eq!(fs::read_dir(&fixture.traces)?.count(), 2);

    let mut metadata: Value = serde_json::from_slice(&fs::read(fixture.history_file())?)?;
    metadata["conversations"][SOURCE]["summary"]["WorkspaceURIs"] = Value::Null;
    fs::write(fixture.history_file(), serde_json::to_vec(&metadata)?)?;
    let mut catalog = matou_native_runtime::antigravity_catalog::Catalog::new(
        fixture.shell_home.join(".gemini/antigravity-cli"),
    );
    let listed = catalog.list(&fixture.cwd, Default::default())?;
    assert_eq!(listed.sessions.len(), 1);
    assert_eq!(listed.sessions[0].provider_session_id, OTHER);
    assert!(
        catalog
            .detail(&fixture.cwd, SOURCE, Default::default())
            .is_err()
    );

    let mut host = fixture.start()?;
    assert_eq!(ready(&host)?.1, session);
    let restored = fixture.run(3)?;
    assert_eq!(restored.resume_arg(), Some(SOURCE));
    restored.status(SOURCE, "idle")?;
    assert_eq!(
        identity(&host, &session, "confirmed")?["providerSessionId"],
        SOURCE
    );
    host.shutdown()?;
    assert_eq!(fs::read_dir(&fixture.traces)?.count(), 3);
    Ok(())
}

#[test]
fn legacy_google_resume_retries_the_parked_card_and_pins_only_after_confirmation() -> Result<()> {
    use sha2::{Digest, Sha256};
    let f = Fixture::new()?;
    f.write_history("Older conversation")?;
    let mut host = f.start()?;
    let (_, session) = ready(&host)?;
    f.promote(&host, &session)?;
    f.run(1)?.status(SOURCE, "idle")?;
    identity(&host, &session, "confirmed")?;
    host.shutdown()?;

    // Reproduce the persisted state left by versions that failed before spawning agy.
    let db = rusqlite::Connection::open(f.data.join("matou.sqlite"))?;
    let root = f.shell_home.join(".gemini/antigravity-cli");
    let profile = format!("{:x}", Sha256::digest(root.to_string_lossy().as_bytes()));
    let previous_error = "无法确认原 Google 账号，请在原账号下恢复或新建会话。Original Google account unconfirmed.";
    let legacy = json!({
        "provider":"antigravity", "cwd":f.cwd, "model":"Gemini 4 Neon (High)",
        "agentOfficialRoot":profile, "agentOfficial":{"model":"Gemini 4 Neon (High)","contextWindow":1048576},
        "restoreFailure":"startup"
    });
    assert_eq!(db.execute(
        "UPDATE provider_bindings SET resume_state='failed',restore_state='failed',
         invalidated_at=updated_at,restore_error=?1,metadata_json=?2 WHERE session_id=?3",
        rusqlite::params![previous_error, legacy.to_string(), session],
    )?, 1);
    let read_pin = || db.query_row(
        "SELECT json_extract(metadata_json,'$.agentOAuthIdentity') FROM provider_bindings
         WHERE session_id=?1 AND provider_session_id=?2",
        [&session, SOURCE], |row| row.get::<_,Option<String>>(0),
    );
    fs::write(&f.executable, fs::read_to_string(&f.executable)?
        .replace("echo 1.5.30", "echo 1.6.1")
        .replace("Not signed in.", "Signed in as local (Google OAuth)."))?;
    let start = || {
        let (options, mut fixtures) = f.launch_options(&[]);
        let env = fixtures.provider_environment.as_mut().unwrap();
        env.remove(std::ffi::OsStr::new("GEMINI_API_KEY"));
        env.remove(std::ffi::OsStr::new("AGY_LLM_GATEWAY_HEADERS"));
        RuntimeHost::start_with_offline_fixtures(options, fixtures)
    };
    let mut host = start()?;
    assert_eq!(ready(&host)?.1, session);
    let restored = f.run(2)?;
    assert_eq!(restored.resume_arg(), Some(SOURCE));
    assert!(restored.args.windows(2).any(|args| args == ["--model", "gemini-4-neon-high"]));
    assert_eq!(read_pin()?, None);
    restored.transport_window(SOURCE, "Gemini Neon (High)", "idle", 1048576, 6)?;
    assert_eq!(identity(&host, &session, "confirmed")?["restoreState"], "none");
    let pin = read_pin()?.context("missing account after confirmed resume")?;
    assert_eq!(pin.len(), 64);
    host.shutdown()?;

    let mut host = start()?;
    assert_eq!(ready(&host)?.1, session);
    let next = f.run(3)?;
    assert_eq!(next.resume_arg(), Some(SOURCE));
    assert!(next.args.windows(2).any(|args| args == ["--model", "gemini-4-neon-high"]));
    next.status(SOURCE, "idle")?;
    assert_eq!(identity(&host, &session, "confirmed")?["providerSessionId"], SOURCE);
    assert_eq!(read_pin()?, Some(pin));
    host.shutdown()
}

#[test]
fn catalog_recovers_retries_and_obeys_read_only_storage() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.write_history("Catalog title")?;
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    browse(&fixture, &host)?;
    assert!(load(&host, 4, &session, "missing")?["error"].is_string());
    fs::write(fixture.history_file(), "{invalid")?;
    assert!(load(&host, 5, &session, SOURCE)?["error"].is_string());
    fixture.write_history("Repaired catalog title")?;
    assert_eq!(
        load(&host, 6, &session, SOURCE)?["result"]["status"],
        "restoring"
    );
    let first = fixture.run(1)?;
    assert_eq!(first.resume_arg(), Some(SOURCE));
    first.status(OTHER, "idle")?;
    assert_eq!(
        identity(&host, &session, "restore-failed")?["restoreState"],
        "failed"
    );

    fs::write(fixture.history_file(), "{invalid")?;
    send(
        &host,
        Command::RetryProviderRestore {
            session_id: session.clone(),
        },
    )?;
    let failed = identity(&host, &session, "restore-failed")?;
    assert!(
        failed["restoreError"]
            .as_str()
            .unwrap()
            .contains("history is unavailable")
    );
    fixture.write_history("Repaired catalog title")?;
    send(
        &host,
        Command::RetryProviderRestore {
            session_id: session.clone(),
        },
    )?;
    let second = fixture.run(2)?;
    assert_eq!(second.resume_arg(), Some(SOURCE));
    second.status(SOURCE, "idle")?;
    assert_eq!(
        identity(&host, &session, "confirmed")?["restoreState"],
        "none"
    );

    // A second failed restore can start a new conversation on the same card.
    assert_eq!(
        load(&host, 7, &session, SOURCE)?["result"]["status"],
        "restoring"
    );
    fixture.run(3)?.status(OTHER, "idle")?;
    identity(&host, &session, "restore-failed")?;
    send(
        &host,
        Command::StartFreshProviderSession {
            session_id: session.clone(),
        },
    )?;
    let fresh = fixture.run(4)?;
    assert_eq!(fresh.resume_arg(), None);
    fresh.status(OTHER, "idle")?;
    assert_eq!(
        identity(&host, &session, "confirmed")?["providerSessionId"],
        OTHER
    );
    host.shutdown()?;

    let database = rusqlite::Connection::open(fixture.data.join("matou.sqlite"))?;
    database.execute_batch(
        "PRAGMA wal_checkpoint(TRUNCATE);
         INSERT INTO schema_migrations (version, name, checksum, applied_at)
         VALUES (9999, 'fixture-newer', 'fixture-newer', 5);",
    )?;
    drop(database);
    let mut readonly = fixture.start()?;
    receive(&readonly, |event| {
        matches!(event, Event::ReadOnlyReady { .. }).then_some(())
    })?;
    browse(&fixture, &readonly)?;
    let rejected = load(&readonly, 8, &session, SOURCE)?;
    assert_eq!(rejected["code"], STORAGE_READ_ONLY);
    assert!(rejected["error"].is_string());
    assert_eq!(fs::read_dir(&fixture.traces)?.count(), 4);
    readonly.shutdown()
}

#[test]
fn fork_waits_for_parent_idle_and_retry_uses_a_new_run() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.write_history("Fork source")?;
    let mut host = fixture.start()?;
    let (scene, source) = ready(&host)?;
    fixture.promote(&host, &source)?;
    let parent = fixture.run(1)?;
    parent.hook("SessionStart", SOURCE)?;
    identity(&host, &source, "confirmed")?;
    parent.hook("PreInvocation", SOURCE)?;
    parent.hook("Stop", SOURCE)?;
    graph(&host, |graph| node(graph, &source)["canFork"] == true)?;
    send(
        &host,
        Command::SetProviderPermissionMode {
            session_id: source.clone(),
            mode: "turbo".into(),
        },
    )?;
    let parent = fixture.run(2)?;
    parent.status(SOURCE, "idle")?;
    let receipt = graph(&host, |graph| {
        graph["providerPermissionModeResults"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|result| result["sessionId"] == source && result["permissionMode"] == "turbo")
    })?;
    assert!(receipt["providerPermissionModeResults"][0]["error"].is_null());
    let assert_turbo = |run: &Run| -> Result<()> {
        let settings: Value = serde_json::from_slice(&fs::read(&run.args[1])?)?;
        assert_eq!(settings["agentMode"], "accept-edits");
        assert_eq!(settings["toolPermission"], "always-proceed");
        assert_eq!(settings["enableTerminalSandbox"], false);
        assert!(
            run.args
                .iter()
                .any(|arg| arg == "--dangerously-skip-permissions")
        );
        Ok(())
    };
    assert_turbo(&parent)?;
    send(
        &host,
        Command::ForkSession {
            scene_id: scene,
            source_session_id: source,
            expected_binding_id: None,
            placement: ForkPlacement::Child,
            name: "Fixture fork".into(),
            worktree_mode: ForkWorktreeMode::Current,
            submission_key: "fixture-fork".into(),
        },
    )?;
    let response = graph(&host, |graph| {
        graph["forkSessionResult"]["submissionKey"] == "fixture-fork"
    })?;
    let child = response["forkSessionResult"]["sessionId"]
        .as_str()
        .with_context(|| response.to_string())?
        .to_owned();
    let first = fixture.run(3)?;
    assert_eq!(first.resume_arg(), Some(SOURCE));
    assert_turbo(&first)?;
    first.status(SOURCE, "authenticating")?;
    first.status(CHILD, "idle")?;
    // This ordinary input is a PTY barrier while callbacks are processed.
    input(&host, &child, b"fixture barrier\r")?;
    wait(|| Ok(first.input_log().contains("fixture barrier").then_some(())))?;
    assert!(!first.input_log().contains("/fork"));
    first.status(SOURCE, "idle")?;
    first.status(SOURCE, "idle")?;
    wait(|| Ok(first.input_log().contains("/fork").then_some(())))?;
    input(&host, &child, b"/exit\r")?;
    identity(&host, &child, "fork-failed")?;
    assert_eq!(
        first
            .input_log()
            .lines()
            .filter(|line| *line == "/fork")
            .count(),
        1
    );

    send(
        &host,
        Command::RetryFork {
            session_id: child.clone(),
        },
    )?;
    let retry = graph(&host, |graph| {
        graph["forkSessionResult"]["sessionId"] == child
    })?;
    assert!(retry["forkSessionResult"]["error"].is_null(), "{retry}");
    let second = fixture.run(4)?;
    assert_eq!(second.resume_arg(), Some(SOURCE));
    assert_turbo(&second)?;
    assert_ne!(first.endpoint, second.endpoint);
    second.status(SOURCE, "idle")?;
    wait(|| Ok(second.input_log().contains("/fork").then_some(())))?;
    second.status(SOURCE, "idle")?;
    second.status(CHILD, "idle")?;
    let bound = identity(&host, &child, "confirmed")?;
    assert_eq!(bound["providerSessionId"], CHILD);
    assert_eq!(bound["metadata"]["canFork"], true);
    assert_eq!(bound["metadata"]["permissionMode"], "turbo");
    assert_eq!(
        second
            .input_log()
            .lines()
            .filter(|line| *line == "/fork")
            .count(),
        1
    );
    let mut history: Value = serde_json::from_slice(&fs::read(fixture.history_file())?)?;
    history["conversations"][CHILD] = history["conversations"][SOURCE].clone();
    fs::write(fixture.history_file(), serde_json::to_vec(&history)?)?;
    input(&host, &child, b"/exit\r")?;
    graph(&host, |graph| node(graph, &child)["workStatus"] == "exited")?;
    send(
        &host,
        Command::RestartSession {
            session_id: child.clone(),
        },
    )?;
    let restored = fixture.run(5)?;
    assert_eq!(restored.resume_arg(), Some(CHILD));
    assert_turbo(&restored)?;
    restored.status(CHILD, "idle")?;
    let restored = identity(&host, &child, "confirmed")?;
    assert_eq!(restored["metadata"]["permissionMode"], "turbo");
    host.shutdown()
}

#[test]
fn antigravity_forks_failed_history_using_the_cli_default_model() -> Result<()> {
    let fixture = Fixture::new()?;
    fixture.write_history("Fork source")?;
    let mut host = fixture.start()?;
    let (scene, source) = ready(&host)?;
    fixture.promote(&host, &source)?;
    let parent = fixture.run(1)?;
    parent.hook("SessionStart", SOURCE)?;
    identity(&host, &source, "confirmed")?;
    parent.hook("PreInvocation", SOURCE)?;
    parent.hook("Stop", SOURCE)?;
    graph(&host, |graph| node(graph, &source)["canFork"] == true)?;

    let db = rusqlite::Connection::open(fixture.data.join("matou.sqlite"))?;
    db.execute(
        "UPDATE provider_bindings SET resume_state='failed', restore_state='failed',
          restore_error='模型已不可用', invalidated_at=updated_at,
          metadata_json=json_set(metadata_json, '$.model','retired-model','$.permissionMode','plan')
          WHERE session_id=?",
        [&source],
    )?;
    send(
        &host,
        Command::ForkSession {
            scene_id: scene,
            source_session_id: source.clone(),
            expected_binding_id: None,
            placement: ForkPlacement::Child,
            name: "Failed source fork".into(),
            worktree_mode: ForkWorktreeMode::Current,
            submission_key: "failed-agy-fork".into(),
        },
    )?;
    let response = graph(&host, |graph| {
        graph["forkSessionResult"]["submissionKey"] == "failed-agy-fork"
    })?;
    let child = response["forkSessionResult"]["sessionId"]
        .as_str()
        .with_context(|| response.to_string())?;
    let fork = fixture.run(2)?;
    assert_eq!(fork.resume_arg(), Some(SOURCE));
    assert!(!fork.args.iter().any(|arg| arg == "--model"));
    fork.status(SOURCE, "idle")?;
    wait(|| Ok(fork.input_log().contains("/fork").then_some(())))?;
    fork.status(CHILD, "idle")?;
    let bound = identity(&host, child, "confirmed")?;
    assert_eq!(bound["providerSessionId"], CHILD);
    assert_eq!(bound["metadata"]["permissionMode"], "plan");
    assert_eq!(
        db.query_row(
            "SELECT restore_state FROM provider_bindings WHERE session_id=?",
            [&source],
            |row| row.get::<_, String>(0)
        )?,
        "failed"
    );
    host.shutdown()
}

#[test]
fn project_memory_antigravity_native_hook() -> Result<()> {
    use matou_native_runtime::project_memory::{Change, Snapshot};
    let mut fixture = Fixture::new()?;
    // The host control socket must fit the platform Unix-domain path limit.
    let local = tempfile::tempdir_in("/tmp")?;
    fixture.data = local.path().join("data");
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    let mut s = Snapshot::load(&fixture.data, &fixture.shell_home, &fixture.cwd)?;
    s.change(Change::Add("Intro".into(), "AGY_FIXTURE_NOTE".into(), true))?;
    s.change(Change::Enable(true))?;
    fixture.promote(&host, &session)?;
    let run = fixture.run(1)?;
    let hooks: Value = serde_json::from_slice(&fs::read(fixture.plugin().join("hooks.json"))?)?;
    let command = hooks["matou"]["SessionStart"][0]["command"]
        .as_str()
        .unwrap();
    let injected = run.run_native_hook(
        command,
        "session-start",
        json!({"data":{"conversationId":SOURCE,"cwd":fixture.cwd},"event":"SessionStart"}),
    )?;
    assert!(String::from_utf8(injected)?.contains("AGY_FIXTURE_NOTE"));
    assert!(!run.args.join(" ").contains("AGY_FIXTURE_NOTE"));
    host.shutdown()
}

#[test]
fn busy_card_restart_keeps_detached_worker_and_rejects_retired_hook() -> Result<()> {
    exercise_busy_card(BusyRestart::Permission)
}

#[test]
fn model_switch_busy_card_reverts_and_reclaims_once() -> Result<()> {
    exercise_busy_card(BusyRestart::Revert)
}

#[test]
fn model_switch_busy_card_new_destination_reclaims_once() -> Result<()> {
    exercise_busy_card(BusyRestart::Switch)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_subscription_worker_reclaims_once() -> Result<()> {
    exercise_busy_card(BusyRestart::OAuth)
}
#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_subscription_wrong_transport_rolls_back_once() -> Result<()> {
    exercise_busy_card(BusyRestart::BadTransport)
}

enum BusyRestart {
    OAuth,
    BadTransport,
    Permission,
    Switch,
    Revert,
}

fn exercise_busy_card(restart: BusyRestart) -> Result<()> {
    let switch = !matches!(restart, BusyRestart::Permission);
    let oauth = matches!(restart, BusyRestart::OAuth | BusyRestart::BadTransport);
    let mut fixture = Fixture::new()?;
    // The host control socket must fit sockaddr_un even in a long checkout path.
    let data = tempfile::tempdir()?;
    fixture.data = data.path().to_owned();
    fixture.write_history("Supervised work")?;
    let worker = fixture.cwd.join("worker");
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
test -z "${AGY_LLM_GATEWAY_API_KEY:-}${AGY_LLM_GATEWAY_URL:-}${AGY_LLM_GATEWAY_MODELS:-}${AGY_LLM_GATEWAY_WIRE_PROTOCOL:-}"
if [ "$1" = debug ]; then echo '{"models":[]}'; exit 0; fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then shift; out=$1; fi
  shift
done
echo launched >> launches
echo '{"type":"thread.started","thread_id":"detached"}'
echo question | "$TEST_RUNTIME" --mt-foreman ask independent --wait-min 0.5 > answer
cat answer > "$out"
echo '{"type":"turn.completed"}'
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    let cli = fs::read_to_string(&fixture.executable)?.replace(
        "while IFS= read -r line; do",
        &format!(
            r#"
export TEST_RUNTIME='{}' CODEX_BIN="$PWD/worker" FOREMAN_RUN_DIR="$PWD/runs"
foreman() {{ "$TEST_RUNTIME" --mt-foreman "$@" 2>>errors; }}
while IFS= read -r line; do
  case "$line" in
    dispatch) echo brief | foreman start independent --cd "$PWD" --model gpt-fixture --no-watch ;;
    reclaim)
      foreman owned > owned
      echo continued | foreman answer independent 1
      foreman watch independent > result
      echo accepted | foreman review independent 1 accept
      touch accepted ;;
  esac
"#,
            env!("CARGO_BIN_EXE_matou-native-runtime")
        ),
    );
    fs::write(&fixture.executable, cli)?;
    let routes = if oauth {
        Some(subscription_pair(&fixture, 19002, "official-b", "gateway-b", 64000)?)
    } else if switch {
        Some(Routes::new(&fixture)?)
    } else {
        None
    };
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    let first = fixture.run(1)?;
    if oauth {
        first.transport("official-b", "working")?;
    } else if switch {
        first.routed_status(SOURCE, "one", "working")?;
    } else {
        first.status(SOURCE, "working")?;
    }
    let original = identity(&host, &session, "confirmed")?;
    input(&host, &session, b"dispatch\r")?;
    let await_file = |name: &str| {
        wait(|| Ok(fixture.cwd.join(name).exists().then_some(()))).with_context(|| {
            format!(
                "waiting for {name}: {}",
                fs::read_to_string(fixture.cwd.join("errors")).unwrap_or_default()
            )
        })
    };
    await_file("runs/independent/questions/q-1.json")?;
    if let Some(routes) = &routes {
        let command = routes.review(&host, &session, &original, &routes.two, "running")?;
        assert_eq!(fs::read_dir(&fixture.traces)?.count(), 1);
        assert!(
            !fixture
                .cwd
                .join("runs/independent/answers/a-1.json")
                .exists()
        );
        send(&host, command)?;
        // No idle hook or task answer is sent before the replacement PTY starts.
    } else {
        send(
            &host,
            Command::SetProviderPermissionMode {
                session_id: session.clone(),
                mode: "default".into(),
            },
        )?;
    }
    let next = fixture.run(2)?;
    assert_eq!(next.resume_arg(), Some(SOURCE));
    assert!(next.input_log().is_empty());
    let late = first.post("", json!({"hookEventName":"Stop","conversationId":OTHER}))?;
    assert_eq!(late, 200);
    assert_eq!(
        identity(&host, &session, "rejected")?["reason"],
        "retired-run"
    );
    let recovered = if matches!(restart, BusyRestart::OAuth) {
        next.assert_route("gateway-b", 19002)?;
        next.transport_window(SOURCE,"gateway-b","idle",64000,25)?;
        next
    } else if matches!(restart, BusyRestart::Switch) {
        next.assert_route("two", 19002)?;
        next.routed_status(SOURCE, "two", "idle")?;
        next
    } else {
        if oauth {
            next.assert_route("gateway-b", 19002)?;
            fs::write(next.trace.join("destination"), "http://127.0.0.1:19003")?;
            next.transport_window(SOURCE,"gateway-b","idle",64000,25)?;
        } else if switch {
            next.routed_status(OTHER, "two", "idle")?;
        } else {
            next.status(OTHER, "idle")?;
        }
        assert_eq!(
            identity(&host, &session, "restore-failed")?["restoreState"],
            "failed"
        );
        assert!(
            !fixture
                .cwd
                .join("runs/independent/answers/a-1.json")
                .exists()
        );
        if !switch {
            send(
                &host,
                Command::RetryProviderRestore {
                    session_id: session.clone(),
                },
            )?;
        }
        let recovered = fixture.run(3)?;
        assert_eq!(recovered.resume_arg(), Some(SOURCE));
        assert!(recovered.input_log().is_empty());
        if oauth {
            recovered.transport("official-b", "idle")?;
        } else if switch {
            recovered.routed_status(SOURCE, "one", "idle")?;
        } else {
            recovered.status(SOURCE, "idle")?;
        }
        recovered
    };
    let restored = identity(&host, &session, "confirmed")?;
    if switch {
        assert_eq!(
            restored["metadata"]["model"],
            if matches!(restart, BusyRestart::OAuth) {
                "gateway-b"
            } else if oauth {
                "official-b"
            } else if matches!(restart, BusyRestart::Switch) {
                "two"
            } else {
                "one"
            }
        );
        assert!(recovered.input_log().is_empty());
        assert!(
            !fixture
                .cwd
                .join("runs/independent/answers/a-1.json")
                .exists()
        );
    }
    assert_ne!(original["runId"], restored["runId"]);
    assert_eq!(original["bindingId"], restored["bindingId"]);
    input(&host, &session, b"reclaim\r")?;
    await_file("accepted")?;
    assert!(fs::read_to_string(fixture.cwd.join("owned"))?.contains("waiting-answer #1"));
    assert!(fs::read_to_string(fixture.cwd.join("result"))?.contains("continued"));
    assert_eq!(
        fs::read_to_string(fixture.cwd.join("launches"))?,
        "launched\n"
    );
    host.shutdown()
}

use matou_native_core::provider_config::{
    AgentChoice, AgentTarget, ProviderConfigLocale, ProviderConfigStore,
};

struct Routes {
    one: AgentTarget,
    two: AgentTarget,
    revision: u64,
}

impl Routes {
    fn new(fixture: &Fixture) -> Result<Self> {
        Self::with_ports(fixture, 19001, 19002)
    }
    fn with_ports(fixture: &Fixture, first: u16, second: u16) -> Result<Self> {
        let store = ProviderConfigStore::new(&fixture.data, ProviderConfigLocale::En);
        let add = |source: &str, model: &str, port: u16| -> Result<AgentTarget> {
            let row=store.upsert(&json!({"cli":source,"name":model,"model":"other-client",
                "endpoint":format!("http://127.0.0.1:{port}"),"apiKey":format!("private-{model}"),
                "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":model,"contextWindow":50000},{"id":"small","contextWindow":16}]}}}))?;
            Ok(AgentTarget {
                source: source.into(),
                provider_id: row["id"].as_str().unwrap().into(),
                model: model.into(),
            })
        };
        let one = add("claude-code", "one", first)?;
        let two = add("codex", "two", second)?;
        let snapshot = store.save_agent_choice(
            "antigravity",
            false,
            Some(&AgentChoice {
                target: one.clone(),
                effort: None,
                compaction_effort: None,
                compact_at: None,
                compaction: None,
                context_window: None,
            }),
        )?;
        assert!(!snapshot.to_string().contains("private-"));
        let script = fs::read_to_string(&fixture.executable)?.replace(
            "touch \"$trace/ready\"",
            r#"
test "$AGY_LLM_GATEWAY_API_KEY" = "private-$MATOU_AGY_WINDOW_MODEL"
test -z "${GEMINI_API_KEY:-}${GOOGLE_API_KEY:-}${AGY_LLM_GATEWAY_HEADERS:-}"
echo "$AGY_LLM_GATEWAY_URL" > "$trace/destination"
touch "$trace/ready""#,
        );
        fs::write(&fixture.executable, script)?;
        Ok(Self {
            one,
            two,
            revision: snapshot["revision"].as_u64().unwrap(),
        })
    }

    // In paired mode run the GPUI test built in this same Cargo test directory.
    // Exchange only the redacted menu and the actual confirmation command.
    fn review(
        &self,
        host: &RuntimeHost,
        session: &str,
        identity: &Value,
        target: &AgentTarget,
        status: &str,
    ) -> Result<Command> {
        send(
            host,
            Command::InspectAgentModels {
                request_id: 401,
                session_id: session.into(),
            },
        )?;
        let menu = model_result(host, 401, "menu")?;
        assert_eq!(menu["draftSafe"], false);
        assert_eq!(menu["workStatus"], status);
        assert_eq!(menu["bindingId"], identity["bindingId"]);
        assert_eq!(menu["runId"], identity["runId"]);
        assert_eq!(menu["revision"], self.revision);
        assert!(menu.get("reason").is_none());
        let expected = |request_id| {
            if menu["compact"]["target"] == json!(target) {
                Command::CompactAgentSession {
                    request_id,
                    session_id: session.into(),
                    revision: self.revision,
                    run_id: identity["runId"].as_str().unwrap().into(),
                    binding_id: identity["bindingId"].as_str().unwrap().into(),
                    target: target.clone(),
                }
            } else {
                Command::ConfirmAgentModelSwitch {
                    request_id,
                    session_id: session.into(),
                    revision: self.revision,
                    run_id: identity["runId"].as_str().unwrap().into(),
                    binding_id: identity["bindingId"].as_str().unwrap().into(),
                    target: if menu["agent"] == "claude-code" {
                        AgentTarget {
                            source: format!("claude-role/sonnet/{}", target.source),
                            ..target.clone()
                        }
                    } else {
                        target.clone()
                    },
                }
            }
        };
        let Ok(binary) = std::env::var("MATOU_TEST_DESKTOP_BIN") else {
            return Ok(expected(402));
        };
        let command = desktop_command(binary, "model_footer_host_menu", &menu)?;
        let (Command::CompactAgentSession{request_id,..}|Command::ConfirmAgentModelSwitch { request_id, .. }) = command else {
            bail!("Unexpected GPUI command")
        };
        assert_eq!(
            serde_json::to_value(&command)?,
            serde_json::to_value(expected(request_id))?
        );
        eprintln!("paired GPUI accepted {status} -> {}", target.model);
        Ok(command)
    }

    fn switch(
        &self,
        host: &RuntimeHost,
        session: &str,
        identity: &Value,
        target: &AgentTarget,
        request_id: u64,
    ) -> Result<()> {
        let command = Command::ConfirmAgentModelSwitch {
            session_id: session.into(),
            request_id,
            revision: self.revision,
            run_id: identity["runId"].as_str().unwrap().into(),
            binding_id: identity["bindingId"].as_str().unwrap().into(),
            target: target.clone(),
        };
        assert!(!serde_json::to_string(&command)?.contains("private-"));
        send(host, command)
    }
}

impl Run {
    fn routed_status(&self, conversation: &str, model: &str, state: &str) -> Result<()> {
        if self.trace.join("window-model").exists() {
            return self.transport_window(conversation,model,state,if model=="gemini-4-neon"{128000}else{50000},10)
        }
        let code=self.post("?kind=statusline",json!({"conversation_id":conversation,"agent_state":state,"cycle_mode":"plan",
            "model":{"id":model},"context_window":{"context_window_size":50000,"used_percentage":25}}))?;
        assert_eq!(code, 200);
        Ok(())
    }
    fn assert_route(&self, model: &str, port: u16) -> Result<()> {
        assert!(self.args.windows(2).any(|pair| pair == ["--model", model]));
        assert_eq!(
            fs::read_to_string(self.trace.join("destination"))?.trim(),
            format!("http://127.0.0.1:{port}")
        );
        assert!(!self.args.join(" ").contains("private-"));
        Ok(())
    }
}

fn desktop_command(binary: String, test: &str, payload: &Value) -> Result<Command> {
    let hash = binary
        .strip_prefix("matou_native_desktop-")
        .context("Expected a desktop unit test binary")?;
    ensure!(
        !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid test build ID"
    );
    let output = Process::new(std::env::current_exe()?.with_file_name(binary))
        .args([
            "--exact",
            &format!("workspace::footer_controls::footer_models::interaction::{test}"),
            "--nocapture",
        ])
        .env("MATOU_TEST_FOOTER_MENU", payload.to_string())
        .output()?;
    ensure!(
        output.status.success(),
        "Footer interaction failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout)?;
    let mut replies = stdout
        .lines()
        .filter_map(|line| line.split_once("MATOU_CONFIRMED=").map(|(_, value)| value));
    let wire = replies.next().context("No GPUI confirmation")?;
    ensure!(
        replies.next().is_none() && !wire.contains("private-"),
        "Unexpected GPUI output"
    );
    let command: Command = serde_json::from_str(wire)?;
    Ok(command)
}

fn model_result(host: &RuntimeHost, request: u64, state: &str) -> Result<Value> {
    let matches = |r: &Value| r["requestId"] == request && r["state"] == state;
    let result = graph(host, |g| {
        g["agentModelResults"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(matches))
    })
    .with_context(|| format!("waiting for model request {request}: {state}"))?;
    assert!(!result.to_string().contains("private-"));
    Ok(result["agentModelResults"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| matches(r))
        .unwrap()
        .clone())
}

#[test]
fn model_switch_round_trip_is_bound_and_never_submits_input() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let data = tempfile::tempdir()?;
    fixture.data = data.path().to_owned();
    fixture.write_history("model change")?;
    let mut routes = Routes::new(&fixture)?;
    let prompted = fs::read_to_string(&fixture.executable)?.replace(
        "echo AGY_FIXTURE_READY",
        r#"if [ "$MATOU_AGY_WINDOW_MODEL" = two ]; then
  echo 'Accessing workspace: Do you trust the contents of this project?'
  echo 'Antigravity CLI requires permission to read, edit, and execute files here.'
  echo 'Yes, I trust this folder   No, exit   Enter confirm'
fi"#,
    );
    fs::write(&fixture.executable, prompted)?;
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    let first = fixture.run(1)?;
    first.assert_route("one", 19001)?;
    first.routed_status(SOURCE, "one", "idle")?;
    let original = identity(&host, &session, "confirmed")?;
    send(
        &host,
        Command::InspectAgentModels {
            request_id: 89,
            session_id: session.clone(),
        },
    )?;
    let menu = model_result(&host, 89, "menu")?;
    assert_eq!(menu["current"], json!(routes.one));
    assert_eq!(menu["default"], menu["current"]);
    assert_eq!(menu["bindingId"], original["bindingId"]);
    assert_eq!(menu["runId"], original["runId"]);
    assert_eq!(menu["revision"], routes.revision);
    assert_eq!(menu["groups"].as_array().unwrap().len(), 2);
    assert!(menu["used"].as_u64().unwrap() > 16);
    assert!(menu.get("reason").is_none());
    assert_eq!(menu["workStatus"], "idle");
    first.routed_status(SOURCE, "one", "tool_use")?;
    graph(&host, |g| node(g, &session)["workStatus"] == "needs-input")?;
    send(
        &host,
        Command::InspectAgentModels {
            request_id: 88,
            session_id: session.clone(),
        },
    )?;
    let awaiting = model_result(&host, 88, "menu")?;
    assert_eq!(awaiting["workStatus"], "needs-input");
    assert_eq!(awaiting["runId"], original["runId"]);
    assert_eq!(awaiting["current"], menu["current"]);
    assert_eq!(awaiting["draftSafe"], false);
    assert_eq!(fs::read_dir(&fixture.traces)?.count(), 1);
    assert!(first.input_log().is_empty());
    send(
        &host,
        Command::SaveAgentChoice {
            request_id: 90,
            agent: "antigravity".into(),
            draft: false,
            choice: None,
        },
    )?;
    let saved = graph(&host, |g| g["providerSettingsResult"]["requestId"] == 90)?;
    let revision = saved["providerSettingsResult"]["snapshot"]["revision"]
        .as_u64()
        .context("Missing preference revision")?;
    routes.switch(&host, &session, &original, &routes.two, 9)?;
    assert!(
        model_result(&host, 9, "blocked")?["error"]
            .as_str()
            .unwrap()
            .contains("settings changed")
    );
    routes.revision = revision;
    let mut small = routes.two.clone();
    small.model = "small".into();
    routes.switch(&host, &session, &original, &small, 10)?;
    assert!(
        model_result(&host, 10, "blocked")?["error"]
            .as_str()
            .unwrap()
            .contains("capacity")
    );
    let shared = fixture.shell_home.join(".gemini/config/config.json");
    let pristine = fs::read(&shared)?;
    let mut altered:Value=serde_json::from_slice(&pristine)?;
    altered["models"]["list"][0]["maxTokens"]=json!(125000);
    fs::write(&shared,serde_json::to_vec(&altered)?)?;
    routes.switch(&host,&session,&original,&routes.two,334)?;
    model_result(&host,334,"blocked")?;
    assert_eq!(serde_json::from_slice::<Value>(&fs::read(&shared)?)?,altered);
    fs::write(&shared,pristine)?;
    assert_eq!(fs::read_dir(&fixture.traces)?.count(), 1);
    let command = routes.review(&host, &session, &original, &routes.two, "needs-input")?;
    let Command::ConfirmAgentModelSwitch {
        request_id: forward,
        ..
    } = command
    else {
        unreachable!()
    };
    assert!(first.input_log().is_empty());
    send(&host, command)?;
    model_result(&host, forward, "switching")?;
    input(&host, &session, b"must-not-send\r")?;
    send(
        &host,
        Command::DeleteProvider {
            request_id: 81,
            cli: "codex".into(),
            id: routes.two.provider_id.clone(),
        },
    )?;
    graph(&host, |g| {
        g["providerSettingsResult"]["error"] == "Provider needed for model switch"
    })?;
    let second = fixture.run(2)?;
    second.assert_route("two", 19002)?;
    assert_eq!(second.resume_arg(), Some(SOURCE));
    // Leave the prompt visible beyond the existing 500 ms auto-trust timer.
    thread::sleep(Duration::from_millis(850));
    assert!(second.input_log().is_empty());
    second.hook("SessionStart", SOURCE)?;
    second.routed_status(SOURCE, "two", "idle")?;
    let result = model_result(&host, forward, "switched")?;
    assert_eq!(result["target"], json!(routes.two));
    assert_eq!(result["deliveryConfirmed"], false);
    assert!(second.input_log().is_empty());
    host.shutdown()?;
    let mut host = fixture.start()?;
    assert_eq!(ready(&host)?.1, session);
    let reopened = fixture.run(3)?;
    reopened.assert_route("two", 19002)?;
    assert_eq!(reopened.resume_arg(), Some(SOURCE));
    reopened.routed_status(SOURCE, "two", "idle")?;
    let current = identity(&host, &session, "confirmed")?;
    assert_eq!(original["bindingId"], current["bindingId"]);
    send(
        &host,
        Command::DeleteProvider {
            request_id: 80,
            cli: "codex".into(),
            id: routes.two.provider_id.clone(),
        },
    )?;
    graph(&host, |g| {
        g["providerSettingsResult"]
            .to_string()
            .contains("saved session")
    })?;
    routes.switch(&host, &session, &original, &routes.one, 12)?;
    model_result(&host, 12, "blocked")?;
    let command = routes.review(&host, &session, &current, &routes.one, "idle")?;
    let Command::ConfirmAgentModelSwitch {
        request_id: backward,
        ..
    } = command
    else {
        unreachable!()
    };
    send(&host, command)?;
    let back = fixture.run(4)?;
    back.assert_route("one", 19001)?;
    assert_eq!(back.resume_arg(), Some(SOURCE));
    back.routed_status(SOURCE, "one", "idle")?;
    assert_eq!(
        model_result(&host, backward, "switched")?["target"],
        json!(routes.one)
    );
    assert!(back.input_log().is_empty());
    host.shutdown()
}

#[test]
fn model_switch_wrong_model_twice_never_claims_recovery() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let data = tempfile::tempdir()?;
    fixture.data = data.path().to_owned();
    fixture.write_history("double failure")?;
    let routes = Routes::new(&fixture)?;
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    fixture.run(1)?.routed_status(SOURCE, "one", "working")?;
    let original = identity(&host, &session, "confirmed")?;
    routes.switch(&host, &session, &original, &routes.two, 50)?;
    let next = fixture.run(2)?;
    next.routed_status(SOURCE, "unexpected", "idle")?;
    model_result(&host, 50, "restoring-original")?;
    let back = fixture.run(3)?;
    back.assert_route("one", 19001)?;
    assert_eq!(back.resume_arg(), Some(SOURCE));
    back.routed_status(SOURCE, "unexpected", "idle")?;
    let result = model_result(&host, 50, "unconfirmed")?;
    assert!(result.get("target").is_none());
    assert!(next.input_log().is_empty() && back.input_log().is_empty());
    assert_eq!(fs::read_dir(&fixture.traces)?.count(), 3);
    host.shutdown()
}

#[test]
fn model_switch_unknown_origin_and_missing_binding_do_not_stop_the_card() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let data = tempfile::tempdir()?;
    fixture.data = data.path().to_owned();
    fixture.write_history("legacy")?;
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    let first = fixture.run(1)?;
    let routes = Routes::new(&fixture)?;
    routes.switch(
        &host,
        &session,
        &json!({"runId":"unknown","bindingId":"unknown"}),
        &routes.two,
        60,
    )?;
    model_result(&host, 60, "blocked")?;
    first.routed_status(SOURCE, "legacy", "working")?;
    let original = identity(&host, &session, "confirmed")?;
    routes.switch(&host, &session, &original, &routes.two, 61)?;
    assert!(
        model_result(&host, 61, "blocked")?["error"]
            .as_str()
            .unwrap()
            .contains("Unverified source")
    );
    input(&host, &session, b"still-running\r")?;
    wait(|| Ok(first.input_log().contains("still-running").then_some(())))?;
    assert_eq!(fs::read_dir(&fixture.traces)?.count(), 1);
    host.shutdown()
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated HOME, network sandbox and MATOU_TEST_AGY"]
fn stock_gateway_switch_without_sending_a_turn() -> Result<()> {
    stock_gateway_resume(false)
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "isolated synthetic history, loopback only, official side is a fixture"]
fn stock_gateway_from_subscription_fixture() -> Result<()> {
    stock_gateway_resume(true)
}

#[cfg(target_os = "macos")]
fn stock_gateway_resume(oauth: bool) -> Result<()> {
    use std::net::TcpListener;
    let cli = fs::canonicalize(std::env::var_os("MATOU_TEST_AGY").context("Missing test CLI")?)?;
    let mut fixture = Fixture::new()?;
    let data = tempfile::tempdir()?;
    fixture.data = data.path().to_owned();
    let seed = Process::new("/usr/bin/python3")
        .env_clear()
        .env("HOME", &fixture.shell_home)
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", &fixture.cwd)
        .current_dir(&fixture.cwd)
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/check-agy-resume.py"))
        .env("MATOU_TEST_AGY_SANDBOX", &fixture.cwd)
        .arg(&cli)
        .arg("--seed")
        .output()?;
    ensure!(
        seed.status.success(),
        "Seed failed: {}",
        String::from_utf8_lossy(&seed.stderr)
    );
    let stdout = String::from_utf8(seed.stdout)?;
    let conversation = stdout.lines().last().context("No seed identity")?;
    fs::rename(
        fixture.cwd.join("profile/antigravity-cli"),
        fixture.shell_home.join(".gemini/antigravity-cli"),
    )?;
    let a = TcpListener::bind("127.0.0.1:0")?;
    let b = TcpListener::bind("127.0.0.1:0")?;
    let routes = if oauth {
        subscription_at(&fixture, b.local_addr()?.port())?
    } else {
        Routes::with_ports(&fixture, a.local_addr()?.port(), b.local_addr()?.port())?
    };
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    // Bootstrap only the existing card. Both replacements below must actually
    // resume the stock history and report through the native hook executable.
    if oauth {
        fixture.run(1)?.transport_id(conversation, LEGACY_MODEL, "idle")?;
    } else {
        fixture.run(1)?.routed_status(conversation, "one", "idle")?;
    }
    let first = identity(&host, &session, "confirmed")?;
    install_stock_resume(&fixture,&cli,oauth)?;
    routes.switch(&host, &session, &first, &routes.two, 91)?;
    let started = model_result(&host, 91, "switching")?;
    assert_eq!(started["sessionId"], session);
    let second = fixture.run(2)?;
    assert_eq!(second.resume_arg(), Some(conversation));
    if oauth {
        // Identity and final switch result can be published on one graph.
        let mut confirmed = false;
        let mut switched = false;
        receive(&host, |event| {
            let graph = match event {
                Event::Graph(g) | Event::Navigation { graph: g, .. } => g,
                _ => return None,
            };
            confirmed |= graph["providerIdentityEvents"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|row| {
                    row["result"] == "confirmed"
                        && row["providerSessionId"] == conversation
                        && row["metadata"]["model"] == "astra"
                        && row["bindingId"] == first["bindingId"]
                });
            switched |= graph["agentModelResults"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|row| {
                    row["state"] == "switched"
                        && row["requestId"] == 91
                        && row["target"] == json!(routes.two)
                });
            (confirmed && switched).then_some(())
        })?;
        host.shutdown()?;
        b.set_nonblocking(true)?;
        assert_eq!(
            b.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        return Ok(());
    }
    let current = identity(&host, &session, "confirmed")?;
    assert_eq!(current["providerSessionId"], conversation);
    assert_eq!(current["metadata"]["model"], "two");
    routes.switch(&host, &session, &current, &routes.one, 92)?;
    let third = fixture.run(3)?;
    assert_eq!(third.resume_arg(), Some(conversation));
    assert_eq!(
        model_result(&host, 92, "switched")?["target"],
        json!(routes.one)
    );
    host.shutdown()?;
    for listener in [a, b] {
        listener.set_nonblocking(true)?;
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    Ok(())
}

#[test]
fn shared_main_dsh_cold_resume_keeps_private_overlay() -> Result<()> {
    dsh_main_with_summary(false, false)
}

#[test]
fn shared_main_dsh_cold_resume_keeps_separate_summary_receiver() -> Result<()> {
    dsh_main_with_summary(true, false)
}

#[test]
fn dsh_supervisor_reclaims_waiting_worker_after_bound_cold_restart() -> Result<()> {
    dsh_main_with_summary(true, true)
}

#[test]
fn dsh_model_switch_reclaims_once() -> Result<()> {
    exercise_dsh(false, true, Some(false), false, false)
}

#[test]
fn dsh_model_switch_wrong_readback_reverts_and_reclaims_once() -> Result<()> {
    exercise_dsh(false, true, Some(true), false, false)
}

fn dsh_main_with_summary(separate: bool, supervise: bool) -> Result<()> {
    exercise_dsh(separate, supervise, None, false, false)
}

fn dsh_ready(patch: &str, cwd: &Path, seq: u64, wrong: bool) -> Result<()> {
    let get = |key: &str| -> Result<Value> {
        Ok(serde_json::from_str(
            patch
                .lines()
                .find_map(|line| line.trim().strip_prefix(key))
                .context("missing patch field")?,
        )?)
    };
    let selection: Value = serde_json::from_str(
        patch
            .split_once("- id: agent-default-model\n  config: ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap(),
    )?;
    if patch.contains("switchId:") {
        assert_eq!(get("switchId: ")?, "dsh-bound");
        assert_eq!(get("switchChoice: ")?, selection);
        assert!(patch.contains("recapOnOpen: false"));
    }
    let url = get("hookUrl: ")?;
    let mut payload = json!({"dsh_observation":1,"run_id":get("runId: ")?,"foreground":true,"sequence":seq,
        "generation":1,"session_id":"dsh-bound","event_type":"ready","ready":true,"persisted":true,"cwd":cwd,
        "agent_status":if seq==2 {"running"} else {"idle"},"selectable":true,"switchApplied":patch.contains("switchId:"),
        "hud":{"provider":selection["provider"],"model":selection["model"],"effort":if patch.contains("192000"){"low"}else{"high"},
            "projectedTokens":11,"contextWindowSize":if patch.contains("192000"){192000}else{128000}},"switchTokens":555});
    if wrong {
        payload["hud"]["provider"] = json!("wrong");
    }
    assert_eq!(Run::post_to(url.as_str().unwrap(), "", payload)?, 200);
    Ok(())
}

#[test]
fn dsh_model_switch_allocation_uses_target_effort_and_window() -> Result<()> {
    exercise_dsh(false, true, Some(false), true, false)
}

#[test]
fn dsh_model_switch_allocated_same_provider_and_cold_resume() -> Result<()> {
    exercise_dsh(false, true, Some(false), true, true)
}

fn exercise_dsh(
    separate: bool,
    supervise: bool,
    fail: Option<bool>,
    allocated: bool,
    same: bool,
) -> Result<()> {
    use matou_native_runtime::dsh_catalog::encode_project_path;
    let mut f = Fixture::new()?;
    let temp = tempfile::tempdir()?;
    f.data = temp.path().into();
    let store = ProviderConfigStore::new(&f.data, ProviderConfigLocale::En);
    let saved=store.upsert(&json!({"cli":"codex","name":"Shared","model":"legacy","apiKey":"fixture-only","endpoint":"http://127.0.0.1:4322/v1",
        "agentCatalogs":{"dsh":{"protocol":"openai-completions","models":[{"id":"dsh-main","contextWindow":128000},{"id":"dsh-next","contextWindow":256000}]}}}))?;
    let summary=store.upsert(&json!({"cli":"claude-code","name":"Summary","model":"legacy","apiKey":"summary-only","endpoint":"http://127.0.0.1:4323/v1",
        "agentCatalogs":{"dsh":{"protocol":"openai-completions","models":[{"id":"summary-b","contextWindow":256000}]}}}))?;
    let summary_id = summary["id"].as_str().unwrap();
    let summary_target = AgentTarget {
        source: "claude-code".into(),
        provider_id: summary_id.into(),
        model: "summary-b".into(),
    };
    let destination = if same {
        AgentTarget {
            source: "codex".into(),
            provider_id: saved["id"].as_str().unwrap().to_owned(),
            model: "dsh-next".into(),
        }
    } else {
        summary_target.clone()
    };
    let choice = AgentChoice {
        target: AgentTarget {
            source: "codex".into(),
            provider_id: saved["id"].as_str().unwrap().into(),
            model: "dsh-main".into(),
        },
        effort: Some("high".into()),
        context_window: Some(if fail.is_some() { 128000 } else { 64000 }),
        compaction_effort: None,
        compact_at: None,
        compaction: separate.then_some(summary_target.clone()),
    };
    fs::write(
        &f.executable,
        r#"#!/bin/sh
set -eu
if [ "${4:-}" = --dump-config ]; then
  test -z "${MATOU_DSH_ROUTE_KEY:-}${MATOU_DSH_SUMMARY_KEY:-}"
  awk '{print} /^- id:/ {print "  name: \"@deepseek-ai/dsh-" $3 "\""}' "$3"
  exit 0
fi
if [ "$2" = --dump-config ]; then
  test -z "${MATOU_DSH_ROUTE_KEY:-}${MATOU_DSH_SUMMARY_KEY:-}"
  if [ -e "$0.disabled" ]; then
    printf '%s\n' '- id: compaction-basic' "  name: '@deepseek-ai/dsh-compaction-basic'" '  disabled: true'
  else
    printf '%s\n' '- id: compaction-basic' "  name: '@deepseek-ai/dsh-compaction-basic'" '  config:' '    headroomTokens: 4096' '    retainRatio: 0.16' '    modelPolicies:' '      - provider: unrelated' '        model: keep' '        maxTokens: 2048'
  fi
  printf '%s\n' '- id: llm-pi-ai' '- id: agent-default-model' '- id: dsh-tui' '  config:' '    existing: true'
  exit 0
fi
if grep -q '4323/v1' "$3" && ! grep -q summarizationProvider "$3"; then
  test "$MATOU_DSH_ROUTE_KEY" = summary-only
else
  test "$MATOU_DSH_ROUTE_KEY" = fixture-only
fi
test "$2" = --patch
if grep -q summarizationProvider "$3"; then
  test "$MATOU_DSH_SUMMARY_KEY" = summary-only
else
  test -z "${MATOU_DSH_SUMMARY_KEY:-}"
fi
stage=fresh
if [ "${4:-}" = --resume ]; then test "$5" = dsh-bound; stage=resume; fi
cp "$3" "$PWD/$stage"
echo DSH_READY
while read -r line; do :; done
"#,
    )?;
    if supervise {
        install_supervisor_worker(&f)?;
        let script = fs::read_to_string(&f.executable)?.replace(
            "echo DSH_READY",
            &format!(
                r#"
export TEST_RUNTIME='{}' CODEX_BIN="$PWD/worker" FOREMAN_RUN_DIR="$PWD/runs"
foreman() {{ "$TEST_RUNTIME" --mt-foreman "$@" 2>>errors; }}
echo "$MATOU_SESSION_ID" > "$stage.card.tmp" && mv "$stage.card.tmp" "$stage.card"
while read -r command; do
  case "$stage:$command" in
    fresh:dispatch)
      echo brief | foreman start independent --cd "$PWD" --model gpt-fixture --no-watch ;;
    resume:reclaim)
      foreman owned > owned
      grep -F progress-one runs/independent/progress.log > observed
      echo continued | foreman answer independent 1
      foreman watch independent > result
      echo accepted | foreman review independent 1 accept
      touch accepted ;;
    *) echo unexpected >> unexpected; exit 7 ;;
  esac
done
"#,
                env!("CARGO_BIN_EXE_matou-native-runtime")
            ),
        );
        fs::write(&f.executable, script)?;
    }
    let cwd = f.cwd.to_string_lossy();
    let path = f
        .shell_home
        .join("dsh-sessions")
        .join(encode_project_path(&cwd))
        .join("dsh-bound");
    fs::create_dir_all(&path)?;
    fs::write(
        path.join("session.v4.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"type":"session","version":4,"id":"dsh-bound","cwd":cwd,"createdAt":1000}),
            json!({"type":"request/header","seq":0,"data":{"header":{"config":{"model":"dsh-main"}}}})
        ),
    )?;
    let mut first_run = None;
    let mut previous = None;
    // Both the config/summary probes and the actual PTY must keep the same
    // selected profile, even after a different new-session default is saved.
    let custom_profile = separate && !supervise;
    if custom_profile {
        let script = fs::read_to_string(&f.executable)?.replace("set -eu", "set -eu\ntest \"$1\" = studio");
        fs::write(&f.executable, script)?;
    }
    for stage in ["fresh", "resume"] {
        if custom_profile {
            let name = if stage == "fresh" { "studio" } else { "other" };
            fs::write(f.data.join("dsh-profile.json"), json!(name).to_string())?;
        }
        let mut host = f.start()?;
        let (_, session) = ready(&host)?;
        if stage == "fresh" {
            if separate {
                let marker = PathBuf::from(format!("{}.disabled", f.executable.display()));
                fs::write(&marker, "")?;
                send(
                    &host,
                    Command::SaveAgentChoice {
                        request_id: 100,
                        agent: "dsh".into(),
                        draft: false,
                        choice: Some(choice.clone()),
                    },
                )?;
                let reply = graph(&host, |g| g["providerSettingsResult"]["requestId"] == 100)?;
                assert!(
                    reply["providerSettingsResult"]["error"]
                        .as_str()
                        .is_some_and(|s| s.contains("disabled")),
                    "{}",
                    reply["providerSettingsResult"]["error"]
                );
                assert!(store.agent_default("dsh")?.is_none());
                fs::remove_file(marker)?;
                send(
                    &host,
                    Command::CheckDshCompaction {
                        request_id: 99,
                        choice: choice.clone(),
                    },
                )?;
                let reply = graph(&host, |g| g["providerSettingsResult"]["requestId"] == 99)?;
                assert_eq!(reply["providerSettingsResult"]["accepted"], true);
                assert!(store.agent_default("dsh")?.is_none());
            }
            send(
                &host,
                Command::SaveAgentChoice {
                    request_id: 101,
                    agent: "dsh".into(),
                    draft: false,
                    choice: Some(choice.clone()),
                },
            )?;
            let reply = graph(&host, |g| g["providerSettingsResult"]["requestId"] == 101)?;
            assert_eq!(
                reply["providerSettingsResult"]["snapshot"]["agentSettings"]["dsh"]["default"],
                json!(choice),
                "{}",
                reply["providerSettingsResult"]["error"]
            );
            if allocated {
                let plan = json!({"rows":[{"target":choice.target,"contextWindow":128000,"effort":"high"},{"target":destination,"contextWindow":192000,"effort":"low"}],"defaultIndex":0});
                store.edit_agent_allocation(
                    "dsh",
                    false,
                    store.snapshot()?["revision"].as_u64().unwrap(),
                    Some(&plan),
                )?;
            }
            input(&host, &session, b"dsh\r")?;
        }
        let file = f.cwd.join(stage);
        let patch = wait(|| {
            Ok(fs::read_to_string(&file)
                .ok()
                .filter(|s| s.contains("agent-default-model")))
        })
        .with_context(|| format!("DSH {stage} launch"))?;
        for needle in [
            "existing: true",
            "MATOU_DSH_ROUTE_KEY",
            "dsh-main",
            if fail.is_some() { "128000" } else { "64000" },
            "high",
            "http://127.0.0.1:4322/v1",
        ] {
            assert!(patch.contains(needle), "{needle}");
        }
        assert!(!patch.contains("fixture-only") && !patch.contains("summary-only"));
        if separate {
            let policy: Value = serde_json::from_str(
                patch
                    .split_once("- id: compaction-basic\n  config: ")
                    .unwrap()
                    .1
                    .trim(),
            )?;
            assert_eq!(policy["summarizationModel"], "summary-b");
            assert_eq!(policy["retainRatio"], 0.16);
            assert_eq!(policy["modelPolicies"][0]["model"], "keep");
            let providers: Value = serde_json::from_str(
                patch
                    .lines()
                    .find_map(|s| s.trim().strip_prefix("providers: "))
                    .unwrap(),
            )?;
            let receiver = &providers[policy["summarizationProvider"].as_str().unwrap()];
            assert_eq!(receiver["apiKeyEnv"], "MATOU_DSH_SUMMARY_KEY");
            assert_eq!(receiver["baseURL"], "http://127.0.0.1:4323/v1");
            assert_eq!(receiver["models"][0]["id"], "summary-b");
            // Only synthetic model selections, never the patch or the hook URL.
            let main: Value = serde_json::from_str(
                patch
                    .split_once("- id: agent-default-model\n  config: ")
                    .unwrap()
                    .1
                    .lines()
                    .next()
                    .unwrap(),
            )?;
            assert_eq!(main["model"], "dsh-main");
            assert_ne!(policy["summarizationProvider"], main["provider"]);
            if stage == "resume" {
                println!(
                    "DSH_ENGINE_FIXTURE {}",
                    json!({"main":main,"policy":policy})
                );
            }
        } else {
            assert!(!patch.contains("compaction-basic") && !patch.contains("summary-b"));
        }
        let field = |key: &str| -> Result<String> {
            Ok(serde_json::from_str(
                patch
                    .lines()
                    .find_map(|s| s.trim().strip_prefix(key))
                    .context("missing bridge field")?,
            )?)
        };
        let run = field("runId: ")?;
        let endpoint = field("hookUrl: ")?;
        if let Some(retired) = first_run.as_ref() {
            // Even a higher sequence from the old process cannot claim this
            // generation or prevent the real sequence 1 from binding below.
            assert_eq!(
                Run::post_to(
                    &endpoint,
                    "",
                    json!({
                        "dsh_observation":1, "run_id":retired, "foreground":true, "sequence":90,
                        "generation":2, "session_id":"retired-session", "event_type":"ready",
                        "ready":true, "persisted":true, "cwd":cwd
                    })
                )?,
                200
            );
        }
        assert_eq!(
            Run::post_to(
                &endpoint,
                "",
                json!({"dsh_observation":1,"run_id":run,"foreground":true,"sequence":1,
            "generation":1,"session_id":"dsh-bound","event_type":"ready","ready":true,"persisted":true,"cwd":cwd})
            )?,
            200
        );
        let g = graph(&host, |g| {
            g["providerIdentityEvents"]
                .as_array()
                .is_some_and(|e| e.iter().any(|v| v["result"] == "confirmed"))
        })?;
        let event = &g["providerIdentityEvents"][0];
        assert_eq!(event["metadata"]["providerSource"], "codex");
        assert_eq!(event["metadata"]["model"], "dsh-main");
        if supervise {
            assert_eq!(
                fs::read_to_string(f.cwd.join(format!("{stage}.card")))?.trim(),
                session
            );
            let question = f.cwd.join("runs/independent/questions/q-1.json");
            if stage == "fresh" {
                first_run = Some(run.clone());
                input(&host, &session, b"dispatch\r")?;
                wait(|| Ok(question.exists().then_some(())))?;
                if let Some(wrong) = fail {
                    let before = store.snapshot()?;
                    let routes = Routes {
                        one: choice.target.clone(),
                        two: destination.clone(),
                        revision: before["revision"].as_u64().unwrap(),
                    };
                    // A mere persisted session has neither a priced history nor an effective target.
                    routes.switch(&host, &session, event, &routes.two, 391)?;
                    model_result(&host, 391, "blocked")?;
                    dsh_ready(&patch, &f.cwd, 2, false)?;
                    routes.switch(&host, &session, event, &routes.two, 394)?;
                    model_result(&host, 394, "blocked")?;
                    let settings = f.traces.join(".dsh-tui/settings.json");
                    fs::create_dir_all(settings.parent().unwrap())?;
                    let write_settings = |enabled: bool| {
                        fs::write(
                            &settings,
                            json!({"version":1,"values":{"recapOnOpen":enabled}}).to_string(),
                        )
                    };
                    write_settings(true)?;
                    routes.switch(&host, &session, event, &routes.two, 395)?;
                    model_result(&host, 395, "blocked")?;
                    write_settings(false)?;
                    let mut stale = event.clone();
                    stale["runId"] = json!("retired");
                    routes.switch(&host, &session, &stale, &routes.two, 392)?;
                    model_result(&host, 392, "blocked")?;
                    routes.switch(&host, &session, event, &routes.one, 393)?;
                    model_result(&host, 393, "blocked")?;
                    assert!(!f.cwd.join("resume").exists());
                    let command = routes.review(&host, &session, event, &routes.two, "running")?;
                    let Command::ConfirmAgentModelSwitch { request_id, .. } = &command else {
                        unreachable!()
                    };
                    let req = *request_id;
                    send(&host, command)?;
                    model_result(&host, req, "switching")?;
                    let next_patch = |model: &str| -> Result<String> {
                        wait(|| {
                            Ok(fs::read_to_string(f.cwd.join("resume"))
                                .ok()
                                .filter(|text| {
                                    text.contains(model) && text.contains("agent-default-model")
                                }))
                        })
                    };
                    let dest = next_patch(&destination.model)?;
                    assert!(
                        dest.contains(if same { "4322/v1" } else { "4323/v1" })
                            && !dest.contains("summary-only")
                    );
                    assert!(!dest.contains(&run));
                    if allocated {
                        assert!(dest.contains("192000") && dest.contains("low"));
                    }
                    dsh_ready(&dest, &f.cwd, 1, wrong)?;
                    let expected = if wrong {
                        model_result(&host, req, "restoring-original")?;
                        let back = next_patch("dsh-main")?;
                        assert!(back.contains("4322/v1"));
                        dsh_ready(&back, &f.cwd, 1, false)?;
                        &routes.one
                    } else {
                        &routes.two
                    };
                    let result =
                        model_result(&host, req, if wrong { "restored" } else { "switched" })?;
                    assert_eq!(result["target"], json!(expected));
                    assert_eq!(result["deliveryConfirmed"], false);
                    send(
                        &host,
                        Command::InspectAgentModels {
                            request_id: 501,
                            session_id: session.clone(),
                        },
                    )?;
                    let current = model_result(&host, 501, "menu")?;
                    assert_eq!(current["bindingId"], event["bindingId"]);
                    assert_eq!(current["current"], json!(expected));
                    assert_ne!(current["runId"], run);
                    assert_eq!(current["default"], json!(routes.one));
                    assert!(!f.cwd.join("runs/independent/answers/a-1.json").exists());
                    input(&host, &session, b"reclaim\r")?;
                    wait(|| Ok(f.cwd.join("accepted").exists().then_some(())))?;
                    assert_supervisor_result(&f, &session)?;
                    assert!(!f.cwd.join("unexpected").exists());
                    assert!(store.snapshot()? == before);
                    host.shutdown()?;
                    let mut cold = f.start()?;
                    assert_eq!(ready(&cold)?.1, session);
                    let restored = wait(|| {
                        Ok(fs::read_to_string(f.cwd.join("resume"))
                            .ok()
                            .filter(|s| s.contains(&expected.model) && !s.contains("switchId:")))
                    })?;
                    if allocated {
                        assert!(restored.contains("192000") && restored.contains("low"));
                    }
                    dsh_ready(&restored, &f.cwd, 1, false)?;
                    graph(&cold, |g| {
                        g["providerIdentityEvents"].as_array().is_some_and(|rows| {
                            rows.iter().any(|e| {
                                e["result"] == "confirmed"
                                    && e["bindingId"] == event["bindingId"]
                                    && e["metadata"]["model"] == expected.model
                            })
                        })
                    })?;
                    return cold.shutdown();
                }
            } else {
                assert!(question.exists());
                assert!(!f.cwd.join("runs/independent/answers/a-1.json").exists());
                assert_ne!(first_run.as_ref(), Some(&run));
                // Before the TUI can attest its destination, even a direct confirm
                // must leave the restored supervisor available to answer.
                send(
                    &host,
                    Command::InspectAgentModels {
                        request_id: 201,
                        session_id: session.clone(),
                    },
                )?;
                let menu = model_result(&host, 201, "menu")?;
                assert_eq!(menu["reason"], "unsupported");
                assert_eq!(menu["current"], json!(choice.target));
                assert_eq!(menu["runId"], run);
                assert_eq!(menu["bindingId"], event["bindingId"]);
                send(
                    &host,
                    Command::ConfirmAgentModelSwitch {
                        request_id: 202,
                        session_id: session.clone(),
                        run_id: run.clone(),
                        binding_id: menu["bindingId"].as_str().unwrap().into(),
                        revision: menu["revision"].as_u64().unwrap(),
                        target: choice.compaction.clone().unwrap(),
                    },
                )?;
                assert_eq!(
                    model_result(&host, 202, "blocked")?["error"],
                    "Unsupported model switch"
                );
                input(&host, &session, b"reclaim\r")?;
                wait(|| Ok(f.cwd.join("accepted").exists().then_some(())))?;
                assert_supervisor_result(&f, &session)?;
                assert!(!f.cwd.join("unexpected").exists());
                assert!(!f.cwd.join("runs/nested").exists());
            }
        }
        let current = (session, event["bindingId"].clone());
        if let Some(original) = previous {
            assert_eq!(original, current);
        }
        previous = Some(current);
        store.save_agent_choice("dsh", false, None)?;
        send(
            &host,
            Command::DeleteProvider {
                request_id: 102,
                cli: "codex".into(),
                id: choice.target.provider_id.clone(),
            },
        )?;
        let reply = graph(&host, |g| g["providerSettingsResult"]["requestId"] == 102)?;
        assert!(
            reply["providerSettingsResult"]["error"]
                .as_str()
                .is_some_and(|s| s.contains("saved session"))
        );
        if separate {
            send(
                &host,
                Command::DeleteProvider {
                    request_id: 103,
                    cli: "claude-code".into(),
                    id: summary_id.into(),
                },
            )?;
            let reply = graph(&host, |g| g["providerSettingsResult"]["requestId"] == 103)?;
            assert!(
                reply["providerSettingsResult"]["error"]
                    .as_str()
                    .is_some_and(|s| s.contains("saved session"))
            );
        }
        host.shutdown()?;
    }
    Ok(())
}

#[test]
fn managed_neon_effort_survives_cold_resume_after_default_changes() -> Result<()> {
    let mut fixture = Fixture::new()?;
    let data = tempfile::tempdir()?;
    fixture.data = data.path().to_owned();
    fixture.write_history("neon effort")?;
    let store = ProviderConfigStore::new(&fixture.data, ProviderConfigLocale::En);
    let row = store.upsert(&json!({"cli":"codex","name":"test","model":"legacy",
    "endpoint":"http://127.0.0.1:19001","apiKey":"private-test",
    "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[
        {"id":"gemini-4-neon","contextWindow":128000},{"id":"astra","contextWindow":32000}
    ]}}}))?;
    let mut choice = AgentChoice {
        target: AgentTarget {
            source: "codex".into(),
            provider_id: row["id"].as_str().unwrap().into(),
            model: "astra".into(),
        },
        effort: Some("low".into()),
        compaction_effort: None,
        compact_at: None,
        context_window: None,
        compaction: None,
    };
    let save = |c: &AgentChoice| store.edit_agent_choice("antigravity", false, Some(c));
    assert!(save(&choice).is_err());
    choice.target.model = "gemini-4-neon".into();
    choice.context_window = Some(64000);
    assert!(save(&choice).is_err());
    choice.context_window = None;
    choice.effort = Some("xhigh".into());
    assert!(save(&choice).is_err());
    choice.effort = Some("low".into());
    save(&choice)?;
    let mut host = fixture.start()?;
    let (_, session) = ready(&host)?;
    fixture.promote(&host, &session)?;
    let first = fixture.run(1)?;
    assert!(first.args.windows(2).any(|a| a == ["--effort", "low"]));
    first.routed_status(SOURCE, "gemini-4-neon", "idle")?;
    let original = identity(&host, &session, "confirmed")?;
    host.shutdown()?;
    choice.effort = Some("medium".into());
    save(&choice)?;
    assert_eq!(
        store
            .agent_default("antigravity")?
            .unwrap()
            .effort
            .as_deref(),
        Some("medium")
    );
    let mut host = fixture.start()?;
    assert_eq!(ready(&host)?.1, session);
    let old = fixture.run(2)?;
    assert_eq!(old.resume_arg(), Some(SOURCE));
    assert!(old.args.windows(2).any(|a| a == ["--effort", "low"]));
    old.routed_status(SOURCE, "gemini-4-neon", "idle")?;
    let restored = identity(&host, &session, "confirmed")?;
    assert_eq!(restored["bindingId"], original["bindingId"]);
    let mut target = choice.target.clone();
    target.model = "astra".into();
    send(
        &host,
        Command::ConfirmAgentModelSwitch {
            session_id: session.clone(),
            request_id: 441,
            revision: store.snapshot()?["revision"].as_u64().unwrap(),
            run_id: restored["runId"].as_str().unwrap().into(),
            binding_id: restored["bindingId"].as_str().unwrap().into(),
            target,
        },
    )?;
    let alternate = fixture.run(3)?;
    assert_eq!(alternate.resume_arg(), Some(SOURCE));
    assert!(!alternate.args.iter().any(|a| a == "--effort"));
    alternate.routed_status(SOURCE, "wrong", "idle")?;
    model_result(&host, 441, "restoring-original")?;
    let back = fixture.run(4)?;
    assert_eq!(back.resume_arg(), Some(SOURCE));
    assert!(back.args.windows(2).any(|a| a == ["--effort", "low"]));
    back.routed_status(SOURCE, "gemini-4-neon", "idle")?;
    let outcome = model_result(&host, 441, "restored")?;
    assert_eq!(outcome["target"], json!(choice.target));
    assert!(alternate.input_log().is_empty() && back.input_log().is_empty());
    host.shutdown()
}

#[test]
fn supervisor_claude_main() -> Result<()> {
    exercise_supervisor("claude", "claude-code")
}

#[test]
fn supervisor_codex_main() -> Result<()> {
    exercise_supervisor("codex", "codex")
}

#[test]
fn supervisor_dsh_main() -> Result<()> {
    exercise_supervisor("dsh", "dsh")
}

#[test]
fn supervisor_agy_main() -> Result<()> {
    exercise_supervisor("agy", "antigravity")
}

#[test]
fn supervisor_claude_reclaims_after_cold_restart() -> Result<()> {
    exercise_supervisor_inner("claude", "claude-code", true)
}

#[test]
fn supervisor_codex_reclaims_after_cold_restart() -> Result<()> {
    exercise_supervisor_inner("codex", "codex", true)
}

fn exercise_supervisor(command: &str, profile: &str) -> Result<()> {
    exercise_supervisor_inner(command, profile, false)
}

fn supervisor_identity(
    f: &Fixture,
    host: &RuntimeHost,
    session: &str,
    profile: &str,
    resumed: bool,
) -> Result<(String, Value)> {
    const ID: &str = "01a1ddc1-88fd-7fc1-8c66-ab8d38719da8";
    let argv = fs::read_to_string(
        f.cwd
            .join(if resumed { "resume.argv" } else { "fresh.argv" }),
    )?;
    let (url, payload) = if profile == "codex" {
        if resumed {
            assert!(argv.ends_with(&format!("resume\0{ID}\0")));
        }
        let path = f
            .traces
            .join(".codex/sessions")
            .join(format!("rollout-fixture-{ID}.jsonl"));
        fs::create_dir_all(path.parent().unwrap())?;
        if !resumed && !f.cwd.join("codex-test").exists() {
            fs::write(
                &path,
                format!("{}\n", json!({"type":"session_meta","payload":{"id":ID}})),
            )?;
        }
        let (_, cmd) = argv.split_once("command = ").context("Codex hook")?;
        let cmd = serde_json::Deserializer::from_str(cmd)
            .into_iter::<String>()
            .next()
            .unwrap()?;
        let script = fs::read_to_string(cmd.trim_matches('\''))?;
        let url = script
            .split('\'')
            .find(|s| s.starts_with("http://127.0.0.1:"))
            .context("Codex hook URL")?;
        (
            url.to_owned(),
            json!({"hook_event_name":"SessionStart","sessionId":ID,"transcript_path":path}),
        )
    } else {
        if resumed {
            assert!(argv.contains(&format!("--resume\0{ID}\0")));
        }
        let settings = argv
            .split_once("--settings\0")
            .context("Claude settings")?
            .1
            .split('\0')
            .next()
            .unwrap();
        let cfg: Value = serde_json::from_slice(&fs::read(settings)?)?;
        let url = cfg["hooks"]["UserPromptSubmit"][0]["hooks"][0]["url"]
            .as_str()
            .context("Claude hook URL")?;
        (
            url.to_owned(),
            json!({"hook_event_name":"SessionStart","session_id":ID,"permission_mode":"default","model":"fixture-main"}),
        )
    };
    assert_eq!(Run::post_to(&url, "", payload)?, 200);
    graph(host, |g| {
        g["providerIdentityEvents"].as_array().is_some_and(|es| {
            es.iter().any(|e| {
                e["sessionId"] == session
                    && e["providerSessionId"] == ID
                    && e["result"] == "confirmed"
            })
        })
    })
    .context("confirm supervisor identity")?;
    send(
        host,
        Command::InspectAgentModels {
            request_id: 203,
            session_id: session.into(),
        },
    )?;
    let menu = model_result(host, 203, "menu")?;
    assert_eq!(menu["currentName"], "Managed");
    if f.cwd.join("codex-test").exists() {
        assert_eq!(menu["used"], 256, "{menu}");
    } else {
        assert_eq!(menu["reason"], "unsupported");
    }
    assert!(menu["bindingId"].is_string() && menu["runId"].is_string());
    Ok((url, menu))
}

fn exercise_supervisor_inner(command: &str, profile: &str, restart: bool) -> Result<()> {
    supervisor_case(command, profile, restart, None)
}

#[test]
fn codex_model_switch_same_thread_reclaims_once() -> Result<()> {
    supervisor_case("codex", "codex", true, Some(false))
}

#[test]
fn codex_model_switch_wrong_title_reverts_and_reclaims_once() -> Result<()> {
    supervisor_case("codex", "codex", true, Some(true))
}

#[test]
fn codex_model_switch_retains_summary_routing_on_resume() -> Result<()> {
    supervisor_with_summary("codex", "codex", true, Some(false), true, None)
}

fn supervisor_case(
    command: &str,
    profile: &str,
    restart: bool,
    switch: Option<bool>,
) -> Result<()> {
    supervisor_with_summary(command, profile, restart, switch, false, None)
}

#[test]
fn codex_model_switch_allocated_provider_keeps_thread_and_uses_row() -> Result<()> {
    supervisor_with_summary(
        "codex",
        "codex",
        true,
        Some(false),
        false,
        Some(("gpt-5.4", "gpt-5.3-codex")),
    )
}

#[test]
fn codex_model_switch_same_slug_between_allocated_providers() -> Result<()> {
    supervisor_with_summary(
        "codex",
        "codex",
        true,
        Some(false),
        false,
        Some(("deepseek-v3.2", "deepseek-v3.2")),
    )
}

#[test]
fn codex_model_switch_third_party_slugs() -> Result<()> {
    supervisor_with_summary(
        "codex",
        "codex",
        true,
        Some(false),
        false,
        Some(("glm-5.1", "deepseek/deepseek-v3.2")),
    )
}

#[test]
fn codex_model_switch_into_chat_adapter_persists_new_transport() -> Result<()> {
    supervisor_with_summary("codex","codex",true,Some(false),false,Some(("glm-5.1","fixture-chat")))
}

fn supervisor_with_summary(
    command: &str,
    profile: &str,
    restart: bool,
    switch: Option<bool>,
    summary: bool,
    allocation: Option<(&str, &str)>,
) -> Result<()> {
    let allocated = allocation.is_some();
    let (first_model, second_model) = allocation.unwrap_or(("gpt-5.4", "gpt-5.3-codex"));
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    let store = ProviderConfigStore::new(&f.data, ProviderConfigLocale::En);
    if restart {
        let models = if switch.is_some() {
            json!([{"id":first_model,"contextWindow":258400},{"id":"gpt-5.3-codex","contextWindow":258400}])
        } else {
            json!([{"id":"fixture-main","contextWindow":128000}])
        };
        let saved = store.upsert(&json!({
            "cli":"claude-code","name":"Managed","model":"fixture-main",
            "endpoint":"http://127.0.0.1:4322","apiKey":"fixture-only",
            "agentCatalogs":{"codex":{"protocol":"openai-responses",
                "models":models}}
        }))?;
        let id = saved["id"].as_str().unwrap();
        if profile == "codex" {
            store.save_agent_choice(
                profile,
                false,
                Some(&AgentChoice {
                    target: AgentTarget {
                        source: "claude-code".into(),
                        provider_id: id.into(),
                        model: if switch.is_some() {
                            first_model
                        } else {
                            "fixture-main"
                        }
                        .into(),
                    },
                    context_window: Some(64000),
                    effort: None,
                    compaction_effort: None,
                    compact_at: None,
                    compaction: summary.then(|| AgentTarget {
                        source: "claude-code".into(),
                        provider_id: id.into(),
                        model: "gpt-5.3-codex".into(),
                    }),
                }),
            )?;
        } else {
            store.set_active(profile, id)?;
        }
        if summary {
            fs::write(f.cwd.join("expect-summary"), "")?;
        }
        fs::write(f.cwd.join("managed"), profile)?;
    }
    if allocated {
        let one = store.agent_default("codex")?.unwrap().target;
        let (group, protocol)=if second_model=="fixture-chat" {("dsh","openai-completions")}else{("codex","openai-responses")};
        let other=store.upsert(&json!({"cli":"claude-code","name":"Other","model":"fixture-main","endpoint":"http://127.0.0.1:4323","apiKey":"fixture-only","agentCatalogs":{(group):{"protocol":protocol,"models":[{"id":second_model,"contextWindow":258400}]}}}))?;
        store.edit_agent_allocation("codex",false,store.snapshot()?["revision"].as_u64().unwrap(),Some(&json!({"defaultIndex":0,"rows":[{"target":one,"effort":"low","contextWindow":64000},{"target":{"source":"claude-code","providerId":other["id"],"model":second_model},"effort":"high","contextWindow":128000}]})))?;
    }
    if let Some(wrong) = switch {
        fs::write(
            f.cwd.join("codex-test"),
            if wrong { "wrong" } else { "right" },
        )?;
    }
    install_supervisor_worker(&f)?;
    fs::write(
        &f.executable,
        format!(
            r#"#!/bin/sh
set -eu
if [ "${{2:-}}" = --dump-config ]; then
  printf '%s\n' '- id: dsh-tui' '  config:' '    existing: true'
  exit 0
fi
test -n "${{MATOU_SESSION_ID:-}}" || exit 0
unset MATOU_CODEX_COMMAND
exec 2>>errors
export TEST_RUNTIME='{}' CODEX_BIN="$PWD/worker" FOREMAN_RUN_DIR="$PWD/runs"
if [ -f managed ]; then
  case "$(cat managed)" in
    claude-code) test "${{ANTHROPIC_AUTH_TOKEN:-}}" = fixture-only ;;
    codex)
      case "$*" in *'model_reasoning_effort=""'*) exit 45 ;; esac
      case " $* " in *' --model fixture-chat '*)
        test -n "${{MATOU_CODEX_ROUTE_KEY:-}}" && test "$MATOU_CODEX_ROUTE_KEY" != fixture-only || exit 43
        case "$*" in *web_search*) ;; *) exit 44 ;; esac ;;
      *) if [ -f expect-summary ]; then
        test -n "${{MATOU_CODEX_ROUTE_KEY:-}}" && test "$MATOU_CODEX_ROUTE_KEY" != fixture-only || exit 43
        case "$*" in *remote_compaction*) ;; *) exit 44 ;; esac
      else
        test "${{MATOU_CODEX_ROUTE_KEY:-}}" = fixture-only
      fi ;; esac ;;
  esac
fi
stage=fresh
for arg do case "$arg" in --resume|resume) stage=resume;; esac; done
printf '%s\0' "$@" > "$stage.argv"
echo "$MATOU_SESSION_ID" > "$stage.card.tmp" && mv "$stage.card.tmp" "$stage.card"
if [ -f codex-test ]; then
  prev=""
  for arg do
    if [ "$prev" = "--model" ]; then model="$arg"; fi
    case "$arg" in model_provider=*) provider=$(echo "$arg" | cut -d'"' -f2);; esac
    prev="$arg"
  done
  id=01a1ddc1-88fd-7fc1-8c66-ab8d38719da8
  mkdir -p "$HOME/.codex/sessions"
  record="$HOME/.codex/sessions/rollout-fixture-$id.jsonl"
  if [ "$stage" = fresh ]; then
    echo '{{"type":"session_meta","payload":{{"cli_version":"0.169.1","id":"'$id'","model_provider":"'$provider'","cwd":"'$PWD'"}}}}' > "$record"
    echo '{{"id":"'$id'","thread_name":"Fixture title","updated_at":"2026-12-10T10:00:00Z"}}' > "$HOME/.codex/session_index.jsonl"
    echo '{{"type":"event_msg","payload":{{"type":"token_count","info":{{"last_token_usage":{{"total_tokens":256}}}}}}}}' >> "$record"
    echo '{{"type":"event_msg","payload":{{"type":"task_complete"}}}}' >> "$record"
  else
    test "$arg" = "$id"
    echo "$model" >> resumed
  fi
  echo '{{"type":"event_msg","payload":{{"type":"thread_settings_applied","thread_id":"'$id'","thread_settings":{{"model":"'$model'","model_provider_id":"'$provider'"}}}}}}' >> "$record"
  if [ "$model" = gpt-5.3-codex ] && [ "$(cat codex-test)" = wrong ]; then model=gpt-5.4; fi
  printf 'OpenAI Codex (v0.169.1)\n\033]2;01a1ddc1-88fd-7fc1-8c66-ab8d3... | %s\007' "$model"
  if [ -f cold-check ]; then
    echo "$model" > cold-model.tmp && mv cold-model.tmp cold-model
    while read -r line; do echo unexpected >> sent; done
    exit 0
  fi
fi
echo FIXTURE TUI READY

foreman() {{ "$TEST_RUNTIME" --mt-foreman "$@" 2>>errors; }}
wait_signal() {{
  n=0
  while [ ! -f "$1" ]; do n=$((n+1)); test "$n" -le 400 || exit 22; sleep 0.05; done
}}
if [ "$stage" = fresh ]; then
  wait_signal dispatch
  echo brief | foreman start independent --cd "$PWD" --model gpt-fixture --no-watch
fi
wait_signal accept
grep -F progress-one "$FOREMAN_RUN_DIR/independent/progress.log" > observed
foreman owned > owned
echo continued | foreman answer independent 1
foreman watch independent > result
echo accepted | foreman review independent 1 accept
touch accepted
while read -r line; do :; done
"#,
            env!("CARGO_BIN_EXE_matou-native-runtime")
        ),
    )?;
    let mut host = f.start_with_commands(&["MATOU_CODEX_COMMAND", "MATOU_CLAUDE_COMMAND"])?;
    let (_, session) = ready(&host)?;
    input(&host, &session, format!("{command}\r").as_bytes())?;
    let await_file = |name: &str| {
        wait(|| Ok(f.cwd.join(name).exists().then_some(()))).with_context(|| {
            format!(
                "waiting for {name}: {} {}",
                fs::read_to_string(f.cwd.join("errors")).unwrap_or_default(),
                fs::read_to_string(f.cwd.join("denied")).unwrap_or_default()
            )
        })
    };
    await_file("fresh.card")?;
    assert_eq!(
        fs::read_to_string(f.cwd.join("fresh.card"))?.trim(),
        session
    );
    graph(&host, |g| node(g, &session)["currentMode"] == profile)?;
    let before = store.snapshot()?;
    let first = restart
        .then(|| supervisor_identity(&f, &host, &session, profile, false))
        .transpose()?;
    fs::write(f.cwd.join("dispatch"), "")?;
    await_file("runs/independent/questions/q-1.json")?;
    assert!(
        fs::read_to_string(f.cwd.join("runs/independent/progress.log"))?.contains("progress-one")
    );
    assert!(!f.cwd.join("runs/nested").exists());
    if let Some(wrong) = switch {
        let (old, menu) = first.unwrap();
        let one = store.agent_default("codex")?.unwrap().target;
        let mut two = one.clone();
        two.model = "gpt-5.3-codex".into();
        if allocated {
            let rows = store.agent_allocation("codex")?.unwrap();
            two = serde_json::from_value(rows["rows"][1]["target"].clone())?;
        }
        let routes = Routes {
            one,
            two,
            revision: menu["revision"].as_u64().unwrap(),
        };
        let index = f.traces.join(".codex/session_index.jsonl");
        let saved_index = index.with_extension("inactive");
        fs::rename(&index, &saved_index)?;
        // A missing display name must not invalidate an authenticated thread.
        // Keep the index absent through confirmation, rollback and cold restart.
        send(&host, Command::InspectAgentModels { request_id: 800, session_id: session.clone() })?;
        let unnamed = model_result(&host, 800, "menu")?;
        assert_eq!(unnamed["used"], 256);
        assert_eq!(unnamed["bindingId"], menu["bindingId"]);
        if allocated {
            let groups = unnamed["groups"].as_array().unwrap();
            assert_eq!(groups.len(), 2);
            assert!(
                groups
                    .iter()
                    .all(|g| g["models"].as_array().unwrap().len() == 1)
            );
            let other = &groups
                .iter()
                .find(|g| g["providerId"] == routes.two.provider_id)
                .unwrap()["models"][0];
            assert_eq!(other["fits"], true);
            assert_eq!(other["contextWindow"], 128000);
            assert_eq!(other["effort"], "high");
            let mut unassigned = routes.one.clone();
            unassigned.model = "gpt-5.3-codex".into();
            routes.switch(&host, &session, &menu, &unassigned, 803)?;
            model_result(&host, 803, "blocked")?;
        } else {
            assert_eq!(unnamed["groups"][0]["models"][1]["fits"], true);
        }
        let duplicate = f
            .traces
            .join(".codex/sessions/rollout-test-01a1ddc1-88fd-7fc1-8c66-ab8d38719da9.jsonl");
        fs::write(&duplicate, "")?;
        routes.switch(&host, &session, &menu, &routes.two, 801)?;
        model_result(&host, 801, "blocked")?;
        fs::rename(&duplicate, duplicate.with_extension("inactive"))?;
        let mut unexpected = routes.two.clone();
        unexpected.provider_id = "other".into();
        routes.switch(&host, &session, &menu, &unexpected, 802)?;
        model_result(&host, 802, "blocked")?;
        assert!(!f.cwd.join("resumed").exists());
        let review = routes.review(
            &host,
            &session,
            &menu,
            &routes.two,
            menu["workStatus"].as_str().unwrap(),
        )?;
        let Command::ConfirmAgentModelSwitch { request_id, .. } = review else {
            unreachable!()
        };
        send(&host, review)?;
        let outcome = model_result(
            &host,
            request_id,
            if wrong { "restored" } else { "switched" },
        )?;
        assert_eq!(outcome["deliveryConfirmed"], false);
        assert_eq!(
            outcome["target"],
            json!(if wrong { &routes.one } else { &routes.two })
        );
        assert_eq!(
            fs::read_to_string(f.cwd.join("resumed"))?,
            if wrong {
                "gpt-5.3-codex\ngpt-5.4\n".to_owned()
            } else {
                format!("{second_model}\n")
            }
        );
        let _ = Run::post_to(
            &old,
            "",
            json!({"hook_event_name":"SessionStart","sessionId":"late"}),
        );
        send(
            &host,
            Command::InspectAgentModels {
                request_id: 805,
                session_id: session.clone(),
            },
        )?;
        let next = model_result(&host, 805, "menu")?;
        assert_eq!(next["bindingId"], menu["bindingId"]);
        assert_ne!(next["runId"], menu["runId"]);
        assert_eq!(next["current"], outcome["target"]);
        assert_eq!(next["used"], 256);
        routes.switch(&host, &session, &menu, &routes.two, 806)?;
        model_result(&host, 806, "blocked")?;
        assert!(!f.cwd.join("runs/independent/answers/a-1.json").exists());
    } else if let Some((old, first)) = first {
        host.shutdown()?;
        host = f.start_with_commands(&["MATOU_CODEX_COMMAND", "MATOU_CLAUDE_COMMAND"])?;
        assert_eq!(ready(&host)?.1, session);
        await_file("resume.card")?;
        assert_eq!(
            fs::read_to_string(f.cwd.join("resume.card"))?.trim(),
            session
        );
        assert!(!matches!(
            Run::post_to(
                &old,
                "",
                json!({"hook_event_name":"SessionStart","session_id":"late","sessionId":"late"})
            ),
            Ok(200)
        ));
        let (_, next) = supervisor_identity(&f, &host, &session, profile, true)?;
        assert_ne!(first["runId"], next["runId"]);
        assert_eq!(first["bindingId"], next["bindingId"]);
        send(
            &host,
            Command::ConfirmAgentModelSwitch {
                request_id: 204,
                session_id: session.clone(),
                run_id: next["runId"].as_str().unwrap().into(),
                binding_id: next["bindingId"].as_str().unwrap().into(),
                revision: next["revision"].as_u64().unwrap(),
                target: AgentTarget {
                    source: profile.into(),
                    provider_id: "other".into(),
                    model: "other".into(),
                },
            },
        )?;
        assert_eq!(
            model_result(&host, 204, "blocked")?["error"],
            "Unsupported model switch"
        );
        assert!(!f.cwd.join("runs/independent/answers/a-1.json").exists());
    }
    fs::write(f.cwd.join("accept"), "")?;
    await_file("accepted")?;
    assert_supervisor_result(&f, &session)?;
    if let Some(wrong) = switch {
        host.shutdown()?;
        fs::write(f.cwd.join("cold-check"), "")?;
        host = f.start_with_commands(&["MATOU_CODEX_COMMAND", "MATOU_CLAUDE_COMMAND"])?;
        assert_eq!(ready(&host)?.1, session);
        await_file("cold-model")?;
        if allocated {
            let argv = fs::read_to_string(f.cwd.join("resume.argv"))?;
            assert!(
                argv.contains("model_context_window=128000")
                    && argv.contains("model_reasoning_effort=\"high\"")
                    && if second_model=="fixture-chat" {
                        argv.contains("web_search=\"disabled\"") && !argv.contains("127.0.0.1:4323")
                    } else {argv.contains("127.0.0.1:4323")}
            );
            let fresh = fs::read_to_string(f.cwd.join("fresh.argv"))?;
            let provider = fresh
                .split('\0')
                .find(|arg| arg.starts_with("model_provider="))
                .unwrap();
            assert!(argv.split('\0').any(|arg| arg == provider));
        }
        assert_eq!(
            fs::read_to_string(f.cwd.join("cold-model"))?.trim(),
            if wrong { first_model } else { second_model }
        );
        assert!(!f.cwd.join("sent").exists());
    }
    if restart {
        assert!(store.snapshot()? == before, "changed provider defaults");
    }
    assert!(
        !f.cwd.join("inherited-route").exists(),
        "worker inherited main route"
    );
    host.shutdown()
}

fn install_supervisor_worker(f: &Fixture) -> Result<()> {
    let worker = f.cwd.join("worker");
    fs::write(
        &worker,
        r#"#!/bin/sh
set -eu
if [ "$1" = debug ]; then echo '{"models":[]}'; exit 0; fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then shift; out=$1; fi
  shift
done
test -z "${MATOU_DSH_ROUTE_KEY:-}${MATOU_DSH_SUMMARY_KEY:-}"
if [ -n "${MATOU_PROVIDER_HOOK_PROFILE:-}${MATOU_PROVIDER_HOOK_URL:-}${ANTHROPIC_BASE_URL:-}${MATOU_PROVIDER_HOOK_TOKEN:-}${ANTHROPIC_AUTH_TOKEN:-}${MATOU_CODEX_ROUTE_KEY:-}${ANTHROPIC_API_KEY:-}" ]; then touch inherited-route; fi
echo launched >> launches
echo '{"type":"thread.started","thread_id":"fixture"}'
test "$MATOU_FOREMAN_DEPTH" = 1
if echo nested | "$TEST_RUNTIME" --mt-foreman start nested --cd "$PWD" --no-watch > denied 2>&1; then exit 21; fi
grep -q '执行者' denied
echo progress-one >> "$FOREMAN_RUN_DIR/independent/progress.log"
echo question | "$TEST_RUNTIME" --mt-foreman ask independent --wait-min 0.5 > answer
cat answer > "$out"
echo '{"type":"turn.completed"}'
"#,
    )?;
    fs::set_permissions(&worker, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

fn assert_supervisor_result(f: &Fixture, session: &str) -> Result<()> {
    let state: Value =
        serde_json::from_slice(&fs::read(f.cwd.join("runs/independent/state.json"))?)?;
    let verdict: Value = serde_json::from_slice(&fs::read(
        f.cwd.join("runs/independent/reviews/turn-1.json"),
    )?)?;
    assert_eq!(verdict["verdict"], "accept");
    assert_eq!(verdict["text"], "accepted");
    assert_eq!(state["turns"].as_array().unwrap().len(), 1);
    assert_eq!(
        fs::read_to_string(f.cwd.join("observed"))?.trim(),
        "progress-one"
    );
    assert_eq!(state["ownerSession"]["ref"], format!("session:{session}"));
    assert!(fs::read_to_string(f.cwd.join("owned"))?.contains("waiting-answer #1"));
    assert!(fs::read_to_string(f.cwd.join("result"))?.contains("continued"));
    assert_eq!(fs::read_to_string(f.cwd.join("launches"))?, "launched\n");
    Ok(())
}

#[test]
#[cfg(target_os = "macos")]
fn claude_model_switch_live_role_and_worker() -> Result<()> {
    claude_role_restart(false, false)
}

#[test]
#[cfg(target_os = "macos")]
fn claude_model_switch_wrong_role_reverts_and_reclaims() -> Result<()> {
    claude_role_restart(true, false)
}

#[cfg(target_os = "macos")]
#[test]
fn claude_model_switch_between_roles_on_the_same_provider_and_model() -> Result<()> {
    claude_role_restart(false, true)
}

#[cfg(target_os = "macos")]
#[test]
fn claude_model_switch_with_independent_compaction_and_search() -> Result<()> {
    claude_role_restart_with_aux(false, false, true)
}

#[cfg(target_os = "macos")]
fn claude_role_restart(wrong: bool, same: bool) -> Result<()> {
    claude_role_restart_with_aux(wrong, same, false)
}

#[cfg(target_os = "macos")]
fn claude_role_restart_with_aux(wrong: bool, same: bool, independent: bool) -> Result<()> {
    const ID: &str = "0aeb587d-8357-4c1d-a952-88bc7a51b500";
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    let store = ProviderConfigStore::new(&f.data, ProviderConfigLocale::En);
    let add = |name: &str, port: u16| -> Result<AgentTarget> {
        let row=store.upsert(&json!({"cli":"claude-code","name":name,"apiKey":format!("fixture-{port}"),
            "endpoint":format!("http://127.0.0.1:{port}"),"model":"shared-model",
            "modelMapping":{"opus":"shared-model","sonnet":"shared-model"},"modelMetadata":[{"id":"shared-model"}],
            "agentCatalogs":{"claude-code":{"protocol":"anthropic-messages","models":[{"id":"shared-model","contextWindow":128000}]}}}))?;
        Ok(AgentTarget {
            source: "claude-code".into(),
            provider_id: row["id"].as_str().unwrap().into(),
            model: "shared-model".into(),
        })
    };
    let one = add("First", 4322)?;
    let two = if same {
        one.clone()
    } else {
        add("Second", 4323)?
    };
    store.set_active("claude-code", &one.provider_id)?;
    let launch = || f.start_with_commands(&["MATOU_CODEX_COMMAND", "MATOU_CLAUDE_COMMAND"]);
    let mut seed = launch()?;
    let (_, session) = ready(&seed)?;
    seed.shutdown()?;
    let db = rusqlite::Connection::open(f.data.join("matou.sqlite"))?;
    let mut prefs = json!({"contextWindows":{},"compaction":{"mode":"follow","effort":"follow"},
        "claudeRoleAssignments":{"opus":{"providerId":one.provider_id,"model":"shared-model"},
            "sonnet":{"providerId":two.provider_id,"model":"shared-model"}}});
    if independent {
        // No subscription service is running in the offline host. This
        // unused role must not prevent the two API roles from switching.
        let subscription = store.adopt_subscription(&json!({
            "name":"Unused", "modelMapping":{"opus":"sub","sonnet":"sub","haiku":"sub"},
            "subscription":{"provider":"codex","credentialRef":{"name":"synthetic.json"},
                "account":{"status":"ready"},"modelMetadata":[{"id":"sub","contextWindow":128000}]}
        }))?;
        prefs["claudeRoleAssignments"]["fable"] =
            json!({"providerId":subscription["id"],"model":"sub"});
        let compact = add("Compact", 4324)?;
        let search = add("Search", 4325)?;
        prefs["claudeRoleAssignments"]["haiku"] = prefs["claudeRoleAssignments"]["opus"].clone();
        prefs["compaction"] = json!({"mode":"custom","providerId":compact.provider_id,"model":"shared-model","effort":"follow"});
        prefs["claudeWebSearch"] = json!({"providerId":search.provider_id,"model":"shared-model"});
    }
    db.execute(
        "INSERT OR REPLACE INTO preferences VALUES ('agent.modelPreferences', ?1, 1)",
        [prefs.to_string()],
    )?;
    let before = store.snapshot()?;
    let routes = Routes {
        one,
        two,
        revision: before["revision"].as_u64().unwrap(),
    };
    let projects = f.traces.join(".claude/projects").join(
        f.cwd
            .to_string_lossy()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
    );
    fs::create_dir_all(&projects)?;
    let transcript = projects.join(format!("{ID}.jsonl"));
    fs::write(
        &transcript,
        ["user", "assistant"]
            .map(|role| {
                format!(
                    "{}\n",
                    json!({"sessionId":ID,"cwd":f.cwd,"type":role,
        "message":{"role":role,"content":"retained"}})
                )
            })
            .concat(),
    )?;
    let original_history = fs::read(&transcript)?;
    install_supervisor_worker(&f)?;
    fs::write(
        &f.executable,
        format!(
            r#"#!/bin/sh
set -eu
exec 2>>errors
unset MATOU_CODEX_COMMAND
export TEST_RUNTIME='{}' CODEX_BIN="$PWD/worker" FOREMAN_RUN_DIR="$PWD/runs"
test "$ANTHROPIC_API_KEY" = matou-local-role-gateway
n=1
while [ -e "$n.argv" ]; do n=$((n+1)); done
printf '%s\0' "$@" > "$n.argv"
echo "$MATOU_SESSION_ID" > "$n.card.tmp" && mv "$n.card.tmp" "$n.card"
echo FIXTURE READY
source=startup
if [ "$n" -gt 1 ]; then source=resume; fi
printf '{{"hook_event_name":"SessionStart","source":"%s","session_id":"{ID}","permission_mode":"default","cwd":"%s","transcript_path":"{}"}}' "$source" "$PWD" | "$TEST_RUNTIME" --hook claude-session-start >/dev/null
echo "$MATOU_PROVIDER_HOOK_URL" > "$n.hook"
foreman() {{ "$TEST_RUNTIME" --mt-foreman "$@" 2>>errors; }}
if [ "$n" = 1 ]; then
  while [ ! -f dispatch ]; do sleep .05; done
  echo brief | foreman start independent --cd "$PWD" --model gpt-fixture --no-watch
fi
while read -r line; do
  if [ "$line" != reclaim ]; then touch unexpected; exit 14; fi
  grep -F progress-one "$FOREMAN_RUN_DIR/independent/progress.log" > observed
  foreman owned > owned
  echo continued | foreman answer independent 1
  foreman watch independent > result
  echo accepted | foreman review independent 1 accept
  touch accepted
done
"#,
            env!("CARGO_BIN_EXE_matou-native-runtime"),
            transcript.display()
        ),
    )?;
    let mut host = launch()?;
    assert_eq!(ready(&host)?.1, session);
    input(&host, &session, b"claude\r")?;
    let observe = |n: usize, bad: bool| -> Result<String> {
        let url = wait(|| {
            Ok(fs::read_to_string(f.cwd.join(format!("{n}.hook")))
                .ok()
                .filter(|s| s.ends_with('\n')))
        })
        .with_context(|| {
            format!(
                "launch {n}, errors {:?}",
                fs::read_to_string(f.cwd.join("errors"))
            )
        })?;
        let argv = fs::read_to_string(f.cwd.join(format!("{n}.argv")))?;
        assert_eq!(
            fs::read_to_string(f.cwd.join(format!("{n}.card")))?.trim(),
            session
        );
        let role = if n == 2 || (n == 3 && !wrong) {
            "sonnet"
        } else {
            "opus"
        };
        assert!(argv.contains(&format!("--model\0matou-role/{role}\0")));
        if n > 1 {
            assert!(argv.contains(&format!("--resume\0{ID}\0")));
        }
        let selector = if bad { "opus" } else { role };
        let payload = json!({"session_id":ID,"version":"2.1.346","cwd":f.cwd,"transcript_path":transcript,
            "model":{"id":format!("matou-role/{selector}")},"context_window":{"context_window_size":1000000,
            "current_usage":{"input_tokens":80,"output_tokens":5,"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}});
        assert_eq!(Run::post_to(url.trim(), "?kind=statusline", payload)?, 200);
        Ok(url.trim().into())
    };
    let initial = graph(&host, |g| {
        g["providerIdentityEvents"].as_array().is_some_and(|r| {
            r.iter()
                .any(|v| v["providerSessionId"] == ID && v["result"] == "confirmed")
        })
    })
    .context("first Claude identity")?;
    let event = &initial["providerIdentityEvents"][0];
    let old = observe(1, false)?;
    fs::write(f.cwd.join("dispatch"), "")?;
    wait(|| {
        Ok(f.cwd
            .join("runs/independent/questions/q-1.json")
            .is_file()
            .then_some(()))
    })?;
    send(
        &host,
        Command::InspectAgentModels {
            request_id: 388,
            session_id: session.clone(),
        },
    )?;
    let menu = model_result(&host, 388, "menu")?;
    assert_eq!(menu["current"], json!(routes.one), "{menu}");
    assert_eq!(menu["used"], 85, "{menu}");
    if independent {
        assert!(menu["groups"][1]["models"][0]["fits"].is_null());
        assert_eq!(menu["groups"][2]["models"][0]["fits"], true);
    }
    let command = routes.review(
        &host,
        &session,
        event,
        &routes.two,
        menu["workStatus"].as_str().unwrap(),
    )?;
    let Command::ConfirmAgentModelSwitch { request_id, .. } = command else {
        unreachable!()
    };
    send(&host, command)?;
    model_result(&host, request_id, "switching")?;
    wait(|| Ok(f.cwd.join("2.argv").exists().then_some(())))?;
    // The hook server acknowledges a retired endpoint but rejects its identity.
    assert_eq!(
        Run::post_to(
            &old,
            "",
            json!({"hook_event_name":"SessionStart","session_id":"stale"})
        )?,
        200
    );
    graph(&host, |g| {
        g["providerIdentityEvents"].as_array().is_some_and(|rows| {
            rows.iter().any(|v| {
                v["provider"] == "claude-code"
                    && v["sessionId"] == session
                    && v["runId"] == event["runId"]
                    && v["result"] == "rejected"
                    && v["reason"] == "retired-run"
            })
        })
    })
    .context("retired Claude callback")?;
    observe(2, wrong)?;
    if wrong {
        model_result(&host, request_id, "restoring-original")?;
        observe(3, false)?;
    }
    let result = model_result(
        &host,
        request_id,
        if wrong { "restored" } else { "switched" },
    )?;
    let expected = if wrong { &routes.one } else { &routes.two };
    assert_eq!(result["target"], json!(expected));
    assert_eq!(result["deliveryConfirmed"], false);
    assert!(!f.cwd.join("runs/independent/answers/a-1.json").exists());
    input(&host, &session, b"reclaim\r")?;
    wait(|| Ok(f.cwd.join("accepted").exists().then_some(())))?;
    assert_supervisor_result(&f, &session)?;
    assert!(!f.cwd.join("unexpected").exists());
    host.shutdown()?;
    let mut cold = launch()?;
    assert_eq!(ready(&cold)?.1, session);
    observe(if wrong { 4 } else { 3 }, false)?;
    graph(&cold, |g| {
        g["providerIdentityEvents"].as_array().is_some_and(|r| {
            r.iter().any(|v| {
                v["bindingId"] == event["bindingId"]
                    && v["providerSessionId"] == ID
                    && v["metadata"]["providerConfigId"] == expected.provider_id
            })
        })
    })?;
    assert!(before == store.snapshot()?);
    assert_eq!(fs::read(&transcript)?, original_history);
    let saved: String = db.query_row(
        "SELECT value_json FROM preferences WHERE key='agent.modelPreferences'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(serde_json::from_str::<Value>(&saved)?, prefs);
    cold.shutdown()
}

#[cfg(target_os = "macos")]
#[test]
fn claude_native_model_switch_updates_hud_and_keeps_footer_verification() -> Result<()> {
    const ID: &str = "a1b2c3d4-1111-4222-8333-444455556666";
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    let store = ProviderConfigStore::new(&f.data, ProviderConfigLocale::En);
    let add = |name: &str, port: u16, model: &str| -> Result<AgentTarget> {
        let row = store.upsert(&json!({
            "cli": "claude-code", "name": name, "apiKey": format!("fixture-{port}"),
            "endpoint": format!("http://127.0.0.1:{port}"), "model": model,
            "modelMapping": {"opus": model, "fable": model, "sonnet": model, "haiku": model},
            "modelMetadata": [{"id": model, "contextWindow": 128000}],
            "agentCatalogs": {"claude-code": {"protocol": "anthropic-messages",
                "models": [{"id": model, "contextWindow": 128000}]}}
        }))?;
        Ok(AgentTarget {
            source: "claude-code".into(),
            provider_id: row["id"].as_str().unwrap().into(),
            model: model.into(),
        })
    };
    let one = add("First", 4322, "opus-model")?;
    let two = add("Second", 4323, "sonnet-model")?;
    store.set_active("claude-code", &one.provider_id)?;
    let launch = || f.start_with_commands(&["MATOU_CLAUDE_COMMAND"]);
    let mut seed = launch()?;
    let (_, session) = ready(&seed)?;
    seed.shutdown()?;
    let db = rusqlite::Connection::open(f.data.join("matou.sqlite"))?;
    let prefs = json!({
        "contextWindows": {},
        "compaction": {"mode": "follow", "effort": "follow"},
        "claudeRoleAssignments": {
            "opus": {"providerId": one.provider_id, "model": "opus-model", "effort": "high"},
            "sonnet": {"providerId": two.provider_id, "model": "sonnet-model", "effort": "low"}
        }
    });
    db.execute(
        "INSERT OR REPLACE INTO preferences VALUES ('agent.modelPreferences', ?1, 1)",
        [prefs.to_string()],
    )?;
    let projects = f.traces.join(".claude/projects").join(
        f.cwd
            .to_string_lossy()
            .replace(|c: char| !c.is_ascii_alphanumeric(), "-"),
    );
    fs::create_dir_all(&projects)?;
    let transcript = projects.join(format!("{ID}.jsonl"));
    fs::write(
        &transcript,
        ["user", "assistant"]
            .map(|role| {
                format!(
                    "{}\n",
                    json!({"sessionId":ID,"cwd":f.cwd,"type":role,
                        "message":{"role":role,"content":"retained"}})
                )
            })
            .concat(),
    )?;
    fs::write(
        &f.executable,
        format!(
            r#"#!/bin/sh
set -eu
exec 2>>errors
export TEST_RUNTIME='{}'
test "$ANTHROPIC_API_KEY" = matou-local-role-gateway
n=1
while [ -e "$n.argv" ]; do n=$((n+1)); done
printf '%s\0' "$@" > "$n.argv"
echo "$MATOU_SESSION_ID" > "$n.card.tmp" && mv "$n.card.tmp" "$n.card"
echo FIXTURE READY
source=startup
if [ "$n" -gt 1 ]; then source=resume; fi
printf '{{"hook_event_name":"SessionStart","source":"%s","session_id":"{ID}","permission_mode":"default","cwd":"%s","transcript_path":"{}"}}' "$source" "$PWD" | "$TEST_RUNTIME" --hook claude-session-start >/dev/null
echo "$MATOU_PROVIDER_HOOK_URL" > "$n.hook"
exec /bin/sleep 60
"#,
            env!("CARGO_BIN_EXE_matou-native-runtime"),
            transcript.display()
        ),
    )?;
    let mut host = launch()?;
    assert_eq!(ready(&host)?.1, session);
    input(&host, &session, b"claude\r")?;
    let hook = wait(|| {
        Ok(fs::read_to_string(f.cwd.join("1.hook"))
            .ok()
            .filter(|s| s.ends_with('\n')))
    })?;
    let hook = hook.trim();
    graph(&host, |g| {
        g["providerIdentityEvents"].as_array().is_some_and(|rows| {
            rows.iter()
                .any(|row| row["providerSessionId"] == ID && row["result"] == "confirmed")
        })
    })?;
    let status = |role: &str, model: &str| -> Value {
        json!({
            "session_id": ID, "version": "2.1.346", "cwd": f.cwd,
            "transcript_path": transcript, "model": {"id": format!("matou-role/{role}")},
            "context_window": {"context_window_size": 128000, "used_percentage": 20,
                "current_usage": {"input_tokens": 80, "output_tokens": 5,
                    "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}},
            "fixture_model": model
        })
    };
    assert_eq!(
        Run::post_to(hook, "?kind=statusline", status("opus", "opus-model"))?,
        200
    );
    let mut request_id = 650;
    send(
        &host,
        Command::InspectAgentModels {
            request_id,
            session_id: session.clone(),
        },
    )?;
    let menu = model_result(&host, request_id, "menu")?;
    assert!(menu["reason"].is_null(), "{menu}");
    assert_eq!(menu["currentRole"], json!("opus"), "{menu}");
    assert_eq!(menu["current"]["model"], json!("opus-model"), "{menu}");

    assert_eq!(
        Run::post_to(
            hook,
            "",
            json!({
                "hook_event_name": "PostModelSwitch", "source": "command",
                "requested_model": "sonnet", "to_model": "matou-role/sonnet",
                "session_id": ID, "cwd": f.cwd, "transcript_path": transcript
            })
        )?,
        200
    );
    let binding = wait(|| {
        let binding = matou_native_core::sessions::claude_binding(&db, &session)?;
        Ok(binding
            .filter(|b| b.metadata["assignedRole"] == "sonnet")
            .map(|b| b.metadata))
    })?;
    assert_eq!(binding["providerConfigId"], json!(two.provider_id));
    assert_eq!(binding["model"], json!("sonnet-model"));
    assert!(binding["modelSelection"].is_null(), "{binding}");
    request_id += 1;
    send(
        &host,
        Command::GetAgentHud {
            request_id,
            session_id: session.clone(),
            foreground: false,
        },
    )?;
    let hud = graph(&host, |g| {
        g["type"] == "agentHudResult" && g["requestId"] == request_id
    })?;
    assert_eq!(hud["result"]["hud"]["model"], json!("Mt-Sonnet/sonnet-model"));
    request_id += 1;
    send(
        &host,
        Command::InspectAgentModels {
            request_id,
            session_id: session.clone(),
        },
    )?;
    let menu = model_result(&host, request_id, "menu")?;
    assert!(menu["reason"].is_null(), "{menu}");
    assert_eq!(menu["currentRole"], json!("sonnet"), "{menu}");
    assert_eq!(menu["current"]["model"], json!("sonnet-model"), "{menu}");
    host.shutdown()
}

const LEGACY_MODEL: &str = "gemini-4-neon-low";

fn subscription_routes(f: &Fixture) -> Result<Routes> {
    subscription_at(f, 19002)
}
fn subscription_at(f: &Fixture, port: u16) -> Result<Routes> {
    subscription_pair(f, port, LEGACY_MODEL, "astra", 50000)
}
fn subscription_pair(f: &Fixture, port: u16, official: &str, gateway: &str, capacity: u64) -> Result<Routes> {
    let script=fs::read_to_string(&f.executable)?.replace("set -eu",r#"set -eu
if [ "$1" = --gemini_dir ]; then test "$2" = "$HOME/.gemini"; shift 2; fi
case "$1" in
 --version) if [ -f wrong-version ]; then echo 1.5.31; else echo 1.5.30; fi; exit 0;;
 login)
   test "$2" = --status
   if [ -n "${AGY_LLM_GATEWAY_URL:-}" ]; then echo "Signed in via Enterprise LLM Gateway ($AGY_LLM_GATEWAY_URL)."
   elif [ -f logout ]; then echo 'Not signed in.'
   elif [ -f changed-login ]; then echo 'Signed in as another (Google OAuth).'
   else echo 'Signed in as synthetic (Google OAuth).'; fi
   exit 0;;
esac"#).replace("touch \"$trace/ready\"",r#"
if [ -n "${AGY_LLM_GATEWAY_URL:-}" ]; then
 test "$AGY_LLM_GATEWAY_API_KEY" = "private-$MATOU_AGY_WINDOW_MODEL"
 test "$AGY_LLM_GATEWAY_WIRE_PROTOCOL" = genai
 echo "$MATOU_AGY_WINDOW_MODEL" > "$trace/window-model"
 test -z "${GEMINI_API_KEY:-}${AGY_LLM_GATEWAY_HEADERS:-}"
 echo "$AGY_LLM_GATEWAY_URL" > "$trace/destination"
elif echo "$*" | grep -q -- '--conversation'; then
 test -z "${AGY_LLM_GATEWAY_API_KEY:-}${AGY_LLM_GATEWAY_HEADERS:-}${GEMINI_API_KEY:-}${MATOU_AGY_CARD_GATEWAY:-}"
fi
touch "$trace/ready""#);
    fs::write(&f.executable, script)?;
    let store = ProviderConfigStore::new(&f.data, ProviderConfigLocale::En);
    let row=store.upsert(&json!({"cli":"codex","name":"Test Astra","model":"other","endpoint":format!("http://127.0.0.1:{port}"),"apiKey":format!("private-{gateway}"),
        "agentCatalogs":{"antigravity":{"protocol":"gemini","models":[{"id":gateway,"contextWindow":capacity}]}}}))?;
    let snapshot = store.agent_model_menu("antigravity", &Value::Null)?;
    Ok(Routes {
        one: AgentTarget {
            source: "agy-google-oauth".into(),
            provider_id: String::new(),
            model: official.into(),
        },
        two: AgentTarget {
            source: "codex".into(),
            provider_id: row["id"].as_str().unwrap().into(),
            model: gateway.into(),
        },
        revision: snapshot["revision"].as_u64().unwrap(),
    })
}

impl Run {
    fn transport(&self, model: &str, state: &str) -> Result<()> {
        self.transport_id(SOURCE, model, state)
    }
    fn transport_id(&self, id: &str, model: &str, state: &str) -> Result<()> {
        self.transport_window(id, model, state, 50000, 25)
    }
    fn transport_window(&self, id: &str, model: &str, state: &str, window: u64, used: u64) -> Result<()> {
        let cwd = fs::read_to_string(self.trace.join("cwd"))?;
        let row = json!({"version":"1.5.30","product":"antigravity","cwd":cwd.trim(),
            "session_id":id,"conversation_id":id,"agent_state":state,"cycle_mode":"plan",
            "model":{"id":model},"context_window":{"context_window_size":window,"used_percentage":used}});
        assert!(
            self.run_native_hook(&self.statusline, "statusline", row)?
                .is_empty()
        );
        Ok(())
    }
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_subscription_roundtrip_and_cold_resume() -> Result<()> {
    for (official, window) in [(LEGACY_MODEL, 50000), ("official-b", 72000)] {
        for (gateway, capacity) in [("astra", 40000), ("gateway-b", 80000)] {
            subscription_roundtrip(official, window, gateway, capacity)?;
        }
    }
    Ok(())
}

fn subscription_roundtrip(official: &str, window: u64, gateway: &str, capacity: u64) -> Result<()> {
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    f.write_history("subscription")?;
    let routes = subscription_pair(&f, 19002, official, gateway, capacity)?;
    let mut host = f.start()?;
    let (_, session) = ready(&host)?;
    f.promote(&host, &session)?;
    let first = f.run(1)?;
    first.transport_window(SOURCE, official, "idle", window, 50)?;
    let original = identity(&host, &session, "confirmed")?;
    for (n, name) in [(81, "wrong-version"), (82, "logout"), (95, "changed-login")] {
        let flag = f.cwd.join(name);
        fs::write(&flag, "")?;
        routes.switch(&host, &session, &original, &routes.two, n)?;
        model_result(&host, n, "blocked")?;
        fs::remove_file(flag)?;
    }
    routes.switch(&host, &session, &original, &routes.one, 83)?;
    model_result(&host, 83, "blocked")?;
    let mut untested = routes.one.clone();
    untested.model = "gemini-4-neon-high".into();
    routes.switch(&host, &session, &original, &untested, 84)?;
    model_result(&host, 84, "blocked")?;
    assert_eq!(fs::read_dir(&f.traces)?.count(), 1);
    // Identity events intentionally expose only public fields. Inspect the
    // isolated durable binding, which is what a cold launch will consume.
    let db = rusqlite::Connection::open(f.data.join("matou.sqlite"))?;
    let saved = || -> Result<Value> {
        let text: String = db.query_row(
            "SELECT metadata_json FROM provider_bindings WHERE id=?",
            [original["bindingId"].as_str().unwrap()], |row| row.get(0),
        )?;
        Ok(serde_json::from_str(&text)?)
    };
    let observed = json!({"model":official,"contextWindow":window});
    assert_eq!(saved()?["agentOfficial"], observed);
    let mut missing = routes.two.clone();
    missing.model = "not-in-catalog".into();
    routes.switch(&host, &session, &original, &missing, 87)?;
    model_result(&host, 87, "blocked")?;
    send(&host, Command::InspectAgentModels { request_id: 88, session_id: session.clone() })?;
    let menu = model_result(&host, 88, "menu")?;
    assert_eq!(menu["groups"][0]["models"][0]["contextWindow"], capacity.min(window));
    let forward = routes.review(&host, &session, &original, &routes.two, "idle")?;
    send(&host, forward)?;
    let second = f.run(2)?;
    second.assert_route(gateway, 19002)?;
    assert_eq!(second.resume_arg(), Some(SOURCE));
    second.transport_window(SOURCE, gateway, "idle", capacity, 25)?;
    let switched = identity(&host, &session, "confirmed")?;
    assert_eq!(switched["bindingId"], original["bindingId"]);
    assert_eq!(switched["metadata"]["providerSource"], "codex");
    assert_eq!(saved()?["agentOfficial"], observed);
    assert_eq!(saved()?["model"], gateway);
    assert!(second.input_log().is_empty());
    routes.switch(&host, &session, &original, &routes.one, 85)?;
    model_result(&host, 85, "blocked")?;
    send(&host, Command::InspectAgentModels { request_id: 89, session_id: session.clone() })?;
    let menu = model_result(&host, 89, "menu")?;
    assert_eq!(menu["groups"][1]["models"][0], json!({"id":official,"contextWindow":capacity.min(window)}));
    routes.switch(&host, &session, &switched, &untested, 90)?;
    model_result(&host, 90, "blocked")?;
    assert_eq!(fs::read_dir(&f.traces)?.count(), 2);
    let back = routes.review(&host, &session, &switched, &routes.one, "idle")?;
    send(&host, back)?;
    let third = f.run(3)?;
    assert_eq!(third.resume_arg(), Some(SOURCE));
    third.transport_window(SOURCE, official, "idle", window, 50)?;
    let restored = identity(&host, &session, "confirmed")?;
    assert_eq!(restored["metadata"]["providerSource"], "agy-google-oauth");
    assert!(third.input_log().is_empty());
    host.shutdown()?;
    let mut host = f.start()?;
    assert_eq!(ready(&host)?.1, session);
    let fourth = f.run(4)?;
    assert_eq!(fourth.resume_arg(), Some(SOURCE));
    assert!(
        fourth
            .args
            .windows(2)
            .any(|w| w[0] == "--gemini_dir" && Path::new(&w[1]) == f.shell_home.join(".gemini"))
    );
    assert!(fourth.args.windows(2).any(|w| w == ["--model", official]));
    fourth.transport_window(SOURCE, official, "idle", window, 50)?;
    assert_eq!(
        identity(&host, &session, "confirmed")?["bindingId"],
        original["bindingId"]
    );
    assert!(
        ProviderConfigStore::new(&f.data, ProviderConfigLocale::En)
            .agent_default("antigravity")?
            .is_none()
    );
    host.shutdown()
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_subscription_missing_official_capacity_keeps_gateway_alive() -> Result<()> {
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    f.write_history("gateway only")?;
    let mut routes = subscription_routes(&f)?;
    let store = ProviderConfigStore::new(&f.data,ProviderConfigLocale::En);
    let snapshot = store.save_agent_choice("antigravity",false,Some(&AgentChoice{
        target:routes.two.clone(),effort:None,context_window:None,compaction_effort:None,compact_at:None,compaction:None,
    }))?;
    routes.revision=snapshot["revision"].as_u64().unwrap();
    let mut host=f.start()?;
    let (_, session)=ready(&host)?;
    f.promote(&host,&session)?;
    let first=f.run(1)?;
    first.transport("astra","idle")?;
    let original=identity(&host,&session,"confirmed")?;
    send(&host,Command::InspectAgentModels{request_id:92,session_id:session.clone()})?;
    let menu=model_result(&host,92,"menu")?;
    assert_eq!(menu["officialWindowUnknown"],true);
    assert_eq!(menu["default"],json!(routes.two));
    assert_eq!(menu["groups"][1]["source"],"agy-google-oauth");
    assert_eq!(menu["groups"][1]["models"], json!([]));
    routes.switch(&host,&session,&original,&routes.one,93)?;
    model_result(&host,93,"blocked")?;
    assert_eq!(fs::read_dir(&f.traces)?.count(),1);
    assert!(first.input_log().is_empty());
    host.shutdown()
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_subscription_wrong_official_model_restores_gateway() -> Result<()> {
    wrong_subscription_readback("gemini-4-neon-medium", 50000)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_subscription_changed_official_window_restores_gateway() -> Result<()> {
    wrong_subscription_readback("official-b", 49000)
}

fn wrong_subscription_readback(reported: &str, window: u64) -> Result<()> {
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    f.write_history("subscription rollback")?;
    let routes=subscription_pair(&f, 19002, "official-b", "gateway-b", 50000)?;
    let mut host=f.start()?;
    let (_, session)=ready(&host)?;
    f.promote(&host,&session)?;
    let first=f.run(1)?;
    first.transport("official-b","idle")?;
    let original=identity(&host,&session,"confirmed")?;
    routes.switch(&host,&session,&original,&routes.two,86)?;
    f.run(2)?.transport("gateway-b","idle")?;
    let switched=identity(&host,&session,"confirmed")?;
    let back=routes.review(&host,&session,&switched,&routes.one,"idle")?;
    let Command::ConfirmAgentModelSwitch{request_id,..}=back else{bail!("missing confirmation")};
    send(&host,back)?;
    let third=f.run(3)?;
    assert_eq!(third.resume_arg(),Some(SOURCE));
    third.transport_window(SOURCE, reported, "idle", window, 25)?;
    identity(&host,&session,"restore-failed")?;
    let rollback=f.run(4)?;
    assert_eq!(rollback.resume_arg(),Some(SOURCE));
    rollback.assert_route("gateway-b",19002)?;
    rollback.transport("gateway-b","idle")?;
    let restored=model_result(&host,request_id,"restored")?;
    assert_eq!(restored["target"],json!(routes.two));
    assert_eq!(restored["deliveryConfirmed"],false);
    assert!(third.input_log().is_empty() && rollback.input_log().is_empty());
    host.shutdown()
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_subscription_small_catalog_stops_before_interrupt() -> Result<()> {
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    f.write_history("small gateway")?;
    let routes = subscription_pair(&f, 19002, "official-b", "small-b", 12000)?;
    let mut host = f.start()?;
    let (_, session) = ready(&host)?;
    f.promote(&host, &session)?;
    let first = f.run(1)?;
    first.transport("official-b", "working")?;
    let original = identity(&host, &session, "confirmed")?;
    routes.switch(&host, &session, &original, &routes.two, 94)?;
    model_result(&host, 94, "blocked")?;
    assert_eq!(fs::read_dir(&f.traces)?.count(), 1);
    assert!(first.input_log().is_empty());
    host.shutdown()
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_manual_compact_reclaims_worker() -> Result<()> {
    agy_compact_case(CompactCase::Switch)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_manual_compact_missing_checkpoint_restores() -> Result<()> {
    agy_compact_case(CompactCase::NoCheckpoint)
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated HOME, loopback sandbox, MATOU_TEST_AGY"]
fn agy_window_manual_compact_stock_print() -> Result<()> {
    agy_compact_case(CompactCase::Stock)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_manual_compact_wrong_window_never_reports_success() -> Result<()> {
    agy_compact_case(CompactCase::WrongWindow)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_manual_compact_model_default_drops_summary_window() -> Result<()> {
    agy_compact_case(CompactCase::NativeWindow)
}

#[cfg(target_os = "macos")]
#[derive(PartialEq)]
enum CompactCase {
    Auto,
    AutoFailure,
    AutoStock,
    Revoked,
    Draft,
    Official,
    ViaGateway,
    Switch,
    NoCheckpoint,
    Stock,
    WrongWindow,
    NativeWindow,
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_manual_compact_official_and_via_gateway() -> Result<()> {
    agy_compact_case(CompactCase::Official)?;
    agy_compact_case(CompactCase::ViaGateway)
}

#[cfg(target_os = "macos")]
fn agy_compact_case(case: CompactCase) -> Result<()> {
    let auto = matches!(case, CompactCase::Auto | CompactCase::AutoFailure | CompactCase::Draft | CompactCase::AutoStock | CompactCase::Revoked);
    let missing = matches!(case, CompactCase::NoCheckpoint | CompactCase::AutoFailure);
    let stock = matches!(case, CompactCase::Stock | CompactCase::AutoStock);
    let wrong_window = case == CompactCase::WrongWindow;
    let native = case == CompactCase::NativeWindow;
    let via = case == CompactCase::ViaGateway;
    let official = case == CompactCase::Official || via;
    let live_window = if native || via { 512000 } else { 128000 };
    let primary = if official && !via {
        "official-a"
    } else {
        "deepseek-chat"
    };
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().into();
    install_supervisor_worker(&f)?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let store = ProviderConfigStore::new(&f.data, ProviderConfigLocale::En);
    let add = |model: &str, url: &str| -> Result<AgentTarget> {
        let row = store.upsert(
            &json!({"cli":"codex","name":model,"model":"legacy","endpoint":url,
            "apiKey":"private-test","agentCatalogs":{"antigravity":{"protocol":"gemini",
            "models":[{"id":model,"contextWindow":512000}]}}}),
        )?;
        Ok(AgentTarget {
            source: "codex".into(),
            provider_id: row["id"].as_str().unwrap().into(),
            model: model.into(),
        })
    };
    let one = add("deepseek-chat", &endpoint)?;
    let two = add("atlas-b", &format!("{endpoint}/summary"))?;
    let choice = AgentChoice {
        target: if official {
            AgentTarget {
                source: "agy-native".into(),
                provider_id: String::new(),
                model: String::new(),
            }
        } else {
            one.clone()
        },
        compaction: Some(two.clone()),
        effort: None,
        compaction_effort: None,
        context_window: (!native && !official).then_some(128000),
        compact_at: None,
    };
    let snapshot = store.edit_agent_choice("antigravity", false, Some(&choice))?;
    let routes = Routes {
        one,
        two,
        revision: snapshot["revision"].as_u64().unwrap(),
    };
    let print = if stock {
        format!(
            "exec {:?} \"$@\"",
            fs::canonicalize(std::env::var_os("MATOU_TEST_AGY").context("Missing agy")?)?
        )
    } else {
        format!(
            r#"echo '{{"event":"init","init":{{"model":"atlas-b"}},"conversation_id":"{SOURCE}"}}'
{}
echo '{{"event":"result","result":{{"status":"SUCCESS","conversation_id":"{SOURCE}"}}}}'
exit 0"#,
            if missing {
                ""
            } else {
                r#"echo '{"event":"step_update","step_update":{"step_type":"checkpoint","conversation_id":"agy-source-fixture"}}'"#
            }
        )
    };
    let script = fs::read_to_string(&f.executable)?
        .replace(
            "set -eu",
            &format!(
                r#"set -eu
case "$*" in
 *--version*) echo 1.5.30;exit 0;;
 *"login --status"*) if [ -z "${{AGY_LLM_GATEWAY_URL:-}}" ];then echo "Signed in as synthetic (Google OAuth).";exit 0;fi; echo "Signed in via Enterprise LLM Gateway ($AGY_LLM_GATEWAY_URL).";exit 0;;
 *"/compact"*)
   test "$AGY_LLM_GATEWAY_URL" = "{endpoint}/summary"
   test -z "${{AGY_LLM_GATEWAY_MODELS:-}}"
   echo once >> invoked
   {print} ;;
esac
  test -z "${{AGY_LLM_GATEWAY_MODELS:-}}"
  case "${{MATOU_AGY_WINDOW_MODEL:-}}" in deepseek-chat|atlas-b) ;; "") test -z "${{GEMINI_API_KEY:-}}${{AGY_LLM_GATEWAY_URL:-}}${{AGY_LLM_GATEWAY_API_KEY:-}}" ;; *) exit 42;; esac
export TEST_RUNTIME='{}' CODEX_BIN="$PWD/worker" FOREMAN_RUN_DIR="$PWD/runs"
foreman() {{ "$TEST_RUNTIME" --mt-foreman "$@" 2>>errors; }}
"#,
                env!("CARGO_BIN_EXE_matou-native-runtime")
            ),
        )
        .replace(
            "while IFS= read -r line; do",
            r#"while IFS= read -r line; do
 case "$line" in
   dispatch) echo brief | foreman start independent --cd "$PWD" --model gpt-fixture --no-watch ;;
   reclaim)
     grep -F progress-one "$FOREMAN_RUN_DIR/independent/progress.log" > observed
     foreman owned > owned
     echo continued | foreman answer independent 1
     foreman watch independent > result
     echo accepted | foreman review independent 1 accept
     touch accepted ;;
 esac"#,
        );
    let script = if stock {
        let cli = fs::canonicalize(std::env::var_os("MATOU_TEST_AGY").unwrap())?;
        script.replace("case \"$*\" in", &format!("case \"$*\" in *--version*|*'login --status'*) exec {cli:?} \"$@\";; esac\ncase \"$*\" in"))
    } else {
        script
    };
    fs::write(&f.executable, script)?;
    let mut host = f.start()?;
    let (_, session) = ready(&host)?;
    f.promote(&host, &session)?;
    let first = f.run(1)?;
    let profile = f.shell_home.join(".gemini");
    let config = profile.join("config/config.json");
    let expected = json!({"models":{"list":[{"modelId":"atlas-b","displayName":"atlas-b","maxTokens":512000,"maxOutputTokens":8192},{"modelId":"deepseek-chat","displayName":"deepseek-chat","maxTokens":if official {512000}else{live_window},"maxOutputTokens":8192}]}});
    {
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&config)?)?,
            expected
        );
    }
    let mut probe = None;
    let id = if stock {
        let (s, r) = std::sync::mpsc::channel();
        let l = listener.try_clone()?;
        thread::spawn(move || {
            use std::io::BufRead;
            for marker in ["ACK-A", "SUMMARY-B", "DONE-A"] {
                let (mut stream, _) = l.accept().unwrap();
                let mut reader = std::io::BufReader::new(&stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut len = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(v) = header.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; len];
                reader.read_exact(&mut body).unwrap();
                let text = String::from_utf8(body).unwrap();
                s.send((
                    line.contains("/atlas-b:"),
                    text.matches("apple ").count(),
                    text.contains("SUMMARY-B"),
                    text.contains("/compact"),
                ))
                .unwrap();
                let payload = format!(
                    "data: {}\n\n",
                    json!({"candidates":[{"index":0,"content":{"role":"model","parts":[{"text":marker}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":23000,"candidatesTokenCount":3,"totalTokenCount":23003}})
                );
                write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",payload.len()).unwrap();
            }
        });
        probe = Some(r);
        stock_print(&f, &profile, &endpoint, None)?
    } else {
        f.write_history("synthetic")?;
        SOURCE.into()
    };
    first.transport_window(
        &id,
        if official { "official-a" } else { primary },
        "idle",
        if official { 128000 } else { live_window },
        10,
    )?;
    let initial = identity(&host, &session, "confirmed")?;
    let offset = usize::from(via);
    let (first, original) = if via {
        routes.switch(&host, &session, &initial, &routes.one, 600)?;
        let gateway = f.run(2)?;
        assert_eq!(gateway.resume_arg(), Some(id.as_str()));
        gateway.transport_window(&id, primary, "idle", live_window, 10)?;
        (gateway, identity(&host, &session, "confirmed")?)
    } else {
        (first, initial.clone())
    };
    if !wrong_window {
        input(&host, &session, b"dispatch\r")?;
        wait(|| {
            Ok(f.cwd
                .join("runs/independent/questions/q-1.json")
                .exists()
                .then_some(()))
        })
        .context("worker question")?;
        first.hook("PreInvocation", &id)?;
        graph(&host, |g| node(g, &session)["workStatus"] == "running")
            .context("dispatch active")?;
        if auto {
            first.hook("PostInvocation", &id)?;
            assert_eq!(first.post("", json!({"hookEventName":"Stop","conversationId":id,
                "rootConversationId":id,"fullyIdle":true,"continuationActive":false,
                "error":"","terminationReason":"NO_TOOL_CALL"}))?, 200);
        } else {
            first.hook("Stop", &id)?;
        }
        graph(&host, |g| node(g, &session)["workStatus"] == "idle").context("dispatch finished")?;
    } else {
        first.hook("PreInvocation", &id)?;
        graph(&host, |g| node(g, &session)["workStatus"] == "running")?;
        send(
            &host,
            Command::CompactAgentSession {
                session_id: session.clone(),
                request_id: 330,
                run_id: original["runId"].as_str().unwrap().into(),
                binding_id: original["bindingId"].as_str().unwrap().into(),
                revision: routes.revision,
                target: routes.two.clone(),
            },
        )?;
        model_result(&host, 330, "blocked")?;
        assert!(!f.cwd.join("invoked").exists());
        first.hook("Stop", &id)?;
        graph(&host, |g| node(g, &session)["workStatus"] == "idle")?;
    }
    if wrong_window {
        let saved = fs::read(&config)?;
        let mut foreign = expected.clone();
        foreign["models"]["list"][0]["maxTokens"] = json!(200000);
        fs::write(&config, serde_json::to_vec(&foreign)?)?;
        send(
            &host,
            Command::CompactAgentSession {
                session_id: session.clone(),
                request_id: 332,
                run_id: original["runId"].as_str().unwrap().into(),
                binding_id: original["bindingId"].as_str().unwrap().into(),
                revision: routes.revision,
                target: routes.two.clone(),
            },
        )?;
        model_result(&host, 332, "blocked")?;
        assert_eq!(fs::read_dir(&f.traces)?.count(), 1);
        assert!(!f.cwd.join("invoked").exists());
        fs::write(&config, saved)?;
    }
    let request_id = if auto {
        assert!(store.agy_auto_compaction(&routes.two)?);
        let row = json!({"version":"1.5.30","product":"antigravity","cwd":f.cwd,
            "session_id":id,"conversation_id":id,"agent_state":"idle","cycle_mode":"plan",
            "model":{"id":primary},"context_window":{"context_window_size":live_window,
            "used_percentage":1,"current_usage":{"input_tokens":116000}}});
        first.run_native_hook(&first.statusline, "statusline", row.clone())?;
        let offer_graph = graph(&host, |g| g["agentModelResults"].as_array().is_some_and(|rows| {
            rows.iter().any(|r| r["sessionId"] == session && r["state"] == "auto-compact-ready")
        }))?;
        let ready = offer_graph["agentModelResults"].as_array().unwrap().iter()
            .find(|r| r["sessionId"] == session && r["state"] == "auto-compact-ready").unwrap();
        assert_eq!(ready["requestId"], 0);
        let current = node(&offer_graph, &session);
        assert_eq!(current["currentMode"], "antigravity");
        assert_eq!(current["workStatus"], "idle");
        assert_eq!(current["model"], primary);
        assert_eq!(ready["target"], json!(routes.two));
        assert_eq!(ready["bindingId"], original["bindingId"]);
        assert!(!f.cwd.join("invoked").exists());
        first.run_native_hook(&first.statusline, "statusline", row)?;
        if case == CompactCase::Draft {
            input(&host, &session, b"recl")?;
        }
        if case == CompactCase::Revoked {
            store.edit_agent_choice("antigravity", false, None)?;
        }
        let expected_command = Command::AutoCompactAgentSession {
            session_id: session.clone(), run_id: ready["runId"].as_str().unwrap().into(),
            binding_id: ready["bindingId"].as_str().unwrap().into(),
            revision: ready["revision"].as_u64().unwrap(), target: routes.two.clone(),
            turn_id: ready["turnId"].as_u64().unwrap(),
        };
        let ack = if let Ok(binary) = std::env::var("MATOU_TEST_DESKTOP_BIN") {
            let payload = json!({"offer":ready,"model":current["model"]});
            let command = desktop_command(binary, "auto_compaction_locks_only_current_terminal_until_final_result", &payload)?;
            assert_eq!(serde_json::to_value(&command)?, serde_json::to_value(&expected_command)?);
            command
        } else {
            expected_command
        };
        send(&host, ack)?;
        if matches!(case, CompactCase::Draft | CompactCase::Revoked) {
            model_result(&host, 0, "blocked")?;
            input(&host, &session, if case == CompactCase::Draft { b"aim\r" } else { b"reclaim\r" })?;
            wait(|| Ok(f.cwd.join("accepted").exists().then_some(())))?;
            assert!(!f.cwd.join("invoked").exists());
            assert_eq!(fs::read_dir(&f.traces)?.count(), 1);
            return host.shutdown();
        }
        model_result(&host, 0, "compacting")?;
        0
    } else {
        let command = routes.review(&host, &session, &original, &routes.two, "idle")?;
        let Command::CompactAgentSession { request_id, .. } = command else {
            bail!("wrong action")
        };
        assert!(!f.cwd.join("invoked").exists());
        assert_eq!(fs::read_dir(&f.traces)?.count(), 1 + offset);
        send(&host, command)?;
        request_id
    };
    let second = f.run(2 + offset)?;
    assert_eq!(second.resume_arg(), Some(id.as_str()));
    assert!(second.input_log().is_empty());
    assert_eq!(fs::read_to_string(f.cwd.join("invoked"))?, "once\n");
    let post: Value = serde_json::from_slice(&fs::read(&config)?)?;
    assert_eq!(post["models"], expected["models"]);
    if stock {
        assert_eq!(post["plugins"]["matou"]["enabled"], true);
    } else {
        assert_eq!(post, expected);
    }
    if wrong_window {
        second.transport_window(&id, "deepseek-chat", "idle", 32000, 10)?;
        model_result(&host, request_id, "compact-restore-failed")?;
        assert_eq!(fs::read_dir(&f.traces)?.count(), 2);
        return host.shutdown();
    }
    second.transport_window(&id, primary, "idle", live_window, 10)?;
    model_result(
        &host,
        request_id,
        if missing {
            "compact-unconfirmed"
        } else {
            "compacted"
        },
    )?;
    input(&host, &session, b"reclaim\r")?;
    wait(|| Ok(f.cwd.join("accepted").exists().then_some(())))?;
    assert_supervisor_result(&f, &session)?;
    host.shutdown()?;
    if let Some(r) = probe {
        assert_eq!(stock_print(&f, &profile, &endpoint, Some(&id))?, id);
        let samples: Vec<_> = r.try_iter().collect();
        assert_eq!(samples.len(), 3);
        assert_eq!(samples[0].1, 20000);
        assert!(samples[1].0 && samples[1].3 && samples[1].1 > 0);
        assert!(!samples[2].0 && samples[2].2);
        eprintln!("A/B/A same ID: {samples:?}");
    }
    if stock {
        let cli = fs::canonicalize(std::env::var_os("MATOU_TEST_AGY").unwrap())?;
        install_stock_resume(&f, &cli, false)?;
    }
    let cleared = store.edit_agent_choice("antigravity", false, None)?;
    let mut host = f.start()?;
    assert_eq!(ready(&host)?.1, session);
    let third = f.run(3 + offset)?;
    assert_eq!(third.resume_arg(), Some(id.as_str()));
    if !stock {
        third.transport_window(&id, primary, "idle", live_window, 10)?;
    }
    let cold = identity(&host, &session, "confirmed").context("cold identity")?;
    if stock {
        assert_eq!(cold["providerSessionId"], id);
        assert_eq!(cold["metadata"]["model"], "deepseek-chat");
        listener.set_nonblocking(true)?;
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        eprintln!("stock cold TUI native hook confirmed same ID, 128000, no new request");
    }
    assert_eq!(cold["bindingId"], original["bindingId"]);
    if via {
        let target = AgentTarget {
            source: "agy-google-oauth".into(),
            provider_id: String::new(),
            model: "official-a".into(),
        };
        let routes = Routes {
            revision: cleared["revision"].as_u64().unwrap(),
            ..routes
        };
        routes.switch(&host, &session, &cold, &target, 601)?;
        let back = f.run(5)?;
        assert_eq!(back.resume_arg(), Some(id.as_str()));
        back.transport_window(&id, "official-a", "idle", 128000, 10)?;
        assert_eq!(
            identity(&host, &session, "confirmed")?["bindingId"],
            initial["bindingId"]
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&config)?)?,
            expected
        );
        return host.shutdown();
    }
    if case == CompactCase::Switch {
        let routes = Routes {
            revision: cleared["revision"].as_u64().unwrap(),
            ..routes
        };
        routes.switch(&host, &session, &cold, &routes.two, 501)?;
        let fourth = f.run(4)?;
        assert_eq!(fourth.resume_arg(), Some(id.as_str()));
        let config_b: Value = serde_json::from_slice(&fs::read(&config)?)?;
        assert_eq!(config_b, expected);
        assert_eq!(config_b["models"]["list"][0]["modelId"], "atlas-b");
        fourth.transport_window(&id, "atlas-b", "idle", 512000, 10)?;
        model_result(&host, 501, "switched")?;
        send(
            &host,
            Command::InspectAgentModels {
                request_id: 502,
                session_id: session.clone(),
            },
        )?;
        let menu = model_result(&host, 502, "menu")?;
        assert_eq!(menu["compact"]["target"], json!(routes.two));
        assert!(store.agent_default("antigravity")?.is_none());
    }
    host.shutdown()
}

#[cfg(target_os = "macos")]
fn stock_print(f: &Fixture, profile: &Path, url: &str, id: Option<&str>) -> Result<String> {
    let mut cmd = Process::new(std::env::var_os("MATOU_TEST_AGY").unwrap());
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &f.shell_home)
        .env("TMPDIR", &f.cwd)
        .current_dir(&f.cwd)
        .env("AGY_LLM_GATEWAY_URL", url)
        .env("AGY_LLM_GATEWAY_API_KEY", "private-test")
        .env("AGY_LLM_GATEWAY_WIRE_PROTOCOL", "genai")
        .arg("--gemini_dir")
        .arg(profile)
        .args([
            "--model",
            "deepseek-chat",
            "--output-format",
            "stream-json",
            "--print-timeout",
            "10s",
        ]);
    if let Some(id) = id {
        cmd.args(["--conversation", id]);
    }
    let out = cmd
        .arg("-p")
        .arg(if id.is_some() {
            "AFTER".into()
        } else {
            "apple ".repeat(20000)
        })
        .stdin(Stdio::null())
        .output()?;
    ensure!(out.status.success(), "stock turn failed");
    let first: Value = serde_json::from_slice(out.stdout.split(|b| *b == 10).next().unwrap())?;
    Ok(first["conversation_id"]
        .as_str()
        .context("missing conversation")?
        .into())
}

#[cfg(target_os = "macos")]
fn install_stock_resume(fixture: &Fixture, cli: &Path, oauth: bool) -> Result<()> {
    let script = fs::read_to_string(&fixture.executable)?.replace("echo AGY_FIXTURE_READY", "");
    let script = script.split("while IFS=").next().unwrap();
    let script = if oauth {
        script.replace("case \"$1\" in",&format!("if [ \"$1\" = --version ] || [ \"$1\" = login -a -n \"${{AGY_LLM_GATEWAY_URL:-}}\" ]; then exec {cli:?} --gemini_dir \"$HOME/.gemini\" \"$@\"; fi\ncase \"$1\" in"))
    } else {
        script.to_owned()
    };
    fs::write(
        &fixture.executable,
        format!(
            r#"{script}
cat > "$trace/run.py" <<'WRAPPER'
import json,os,sys,shlex
args=sys.argv[1:]
cfg=json.load(open(args[1]))
cfg['statusLine']['command']=shlex.quote({runtime:?})+' --hook agy statusline'
args[1]=json.dumps(cfg)
cli={cli:?}
os.execv(cli,[cli]+([] if '--gemini_dir' in args else ['--gemini_dir',os.environ['HOME']+'/.gemini'])+args)
WRAPPER
exec /usr/bin/python3 "$trace/run.py" "$@"
"#,
            runtime = env!("CARGO_BIN_EXE_matou-native-runtime")
        ),
    )?;
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_new_gateway_uses_verified_sibling_in_same_profile() -> Result<()> {
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().to_owned();
    f.write_history("sibling")?;
    let mut routes = subscription_pair(&f, 19002, "native-sibling", "managed-sibling", 256000)?;
    let mut host = f.start()?;
    let (scene_id, session) = ready(&host)?;
    f.promote(&host, &session)?;
    let native = f.run(1)?;
    native.transport_window(SOURCE, "native-sibling", "idle", 128000, 10)?;
    identity(&host, &session, "confirmed")?;
    let db =
        ProviderConfigStore::new(&f.data, ProviderConfigLocale::En).with_agy_profile(&f.shell_home);
    let choice: AgentChoice = serde_json::from_value(json!({"target":routes.two}))?;
    routes.revision = db.edit_agent_choice("antigravity", false, Some(&choice))?["revision"]
        .as_u64()
        .unwrap();
    send(
        &host,
        Command::CreateShellSibling {
            scene_id,
            source_session_id: session.clone(),
            parent_session_id: None,
        },
    )?;
    let g = graph(&host, |g| {
        g["focusedSessionId"].is_string() && g["focusedSessionId"] != session
    })?;
    let sibling = g["focusedSessionId"].as_str().unwrap();
    f.promote(&host, sibling)?;
    let gateway = f.run(2)?;
    gateway.assert_route("managed-sibling", 19002)?;
    gateway.transport_window(OTHER, "managed-sibling", "idle", 256000, 10)?;
    let initial = identity(&host, sibling, "confirmed")?;
    let command = routes.review(&host, sibling, &initial, &routes.one, "idle")?;
    send(&host, command)?;
    let back = f.run(3)?;
    assert_eq!(back.resume_arg(), Some(OTHER));
    back.transport_window(OTHER, "native-sibling", "idle", 128000, 10)?;
    let result = identity(&host, sibling, "confirmed")?;
    assert_eq!(result["bindingId"], initial["bindingId"]);
    assert_eq!(result["metadata"]["providerSource"], "agy-google-oauth");
    assert_eq!(db.agent_default("antigravity")?.unwrap().target, routes.two);
    assert!(
        native.input_log().is_empty()
            && gateway.input_log().is_empty()
            && back.input_log().is_empty()
    );
    host.shutdown()
}

#[cfg(target_os = "macos")]
#[test]
fn agy_model_switch_native_picker_cannot_rebind_a_foreign_gateway() -> Result<()> {
    let mut f = Fixture::new()?;
    let data = tempfile::tempdir()?;
    f.data = data.path().into();
    let routes = Routes::new(&f)?;
    let mut host = f.start()?;
    let (_, session) = ready(&host)?;
    f.promote(&host, &session)?;
    let run = f.run(1)?;
    run.routed_status(SOURCE, "one", "idle")?;
    let first = identity(&host, &session, "confirmed")?;
    run.routed_status(SOURCE, "two", "idle")?;
    receive(&host, |event| match event {
        Event::Diagnostic(text) if text.contains("gateway model changed") => Some(()),
        _ => None,
    })?;
    let db = rusqlite::Connection::open(f.data.join("matou.sqlite"))?;
    let text: String = db.query_row(
        "SELECT metadata_json FROM provider_bindings WHERE id=?",
        [first["bindingId"].as_str().unwrap()],
        |r| r.get(0),
    )?;
    let meta: Value = serde_json::from_str(&text)?;
    assert_eq!(meta["model"], "one");
    assert_eq!(meta["providerConfigId"], routes.one.provider_id);
    assert!(run.input_log().is_empty());
    host.shutdown()
}

#[test]
fn fresh_agy_payload_is_data_and_each_probe_observes_the_current_script() -> Result<()> {
    let f = Fixture::new()?;
    fs::set_permissions(&f.executable, fs::Permissions::from_mode(0o600))?;
    for version in ["1.5.30", "1.5.31"] {
        fs::write(
            &f.executable,
            format!("test \"$3\" = --version || exit 1\necho {version}\n"),
        )?;
        let out = Process::new(Fixture::agy_driver())
            .env_clear()
            .env("HOME", &f.shell_home)
            .env("AGY_TEST_TRACES", &f.traces)
            .current_dir(&f.cwd)
            .arg("--gemini_dir")
            .arg(f.shell_home.join(".gemini"))
            .arg("--version")
            .output()?;
        assert!(out.status.success());
        assert_eq!(out.stdout, format!("{version}\n").as_bytes());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_auto_compact_reclaims_worker() -> Result<()> {
    agy_compact_case(CompactCase::Auto)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_auto_compact_preserves_racing_draft() -> Result<()> {
    agy_compact_case(CompactCase::Draft)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_auto_compact_missing_checkpoint_restores() -> Result<()> {
    agy_compact_case(CompactCase::AutoFailure)
}

#[cfg(target_os = "macos")]
#[test]
fn agy_window_auto_compact_revoked_before_ack() -> Result<()> {
    agy_compact_case(CompactCase::Revoked)
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires isolated HOME, loopback sandbox, MATOU_TEST_AGY"]
fn agy_window_auto_compact_stock_print() -> Result<()> {
    agy_compact_case(CompactCase::AutoStock)
}
