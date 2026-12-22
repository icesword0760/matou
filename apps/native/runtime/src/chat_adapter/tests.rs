use super::*;
use matou_native_core::provider_config::AgentTarget;
use std::io::{BufRead, BufReader, Read, Write};

fn fixture() -> (AgentRoute, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    (
        AgentRoute {
            thinking_switch: false,
            via_chat: true,
            upstream_protocol: None,
            target: AgentTarget {
                source: "codex".into(),
                provider_id: "fixture".into(),
                model: "deepseek-chat".into(),
            },
            endpoint: format!("http://{}/v1", listener.local_addr().unwrap()),
            api_key: "synthetic-provider-key".into(),
            capacity: 100000,
            compaction: None,
            effort: None,
            context_window: None,
        },
        listener,
    )
}

#[test]
fn refuses_unknown_tools_and_modalities() {
    for (protocol, body) in [
        (
            Protocol::Responses,
            json!({"input":"hello","tools":[{"type":"web_search"}]}),
        ),
        (
            Protocol::Messages,
            json!({"messages":[{"role":"user","content":[{"type":"image"}]}]}),
        ),
        (
            Protocol::Gemini,
            json!({"contents":[{"parts":[{"text":"a"},{"inlineData":{}}]}]}),
        ),
    ] {
        assert!(request::convert(protocol, &body, "demo", true).is_err())
    }
}

fn mock(listener: TcpListener, reply: String) -> thread::JoinHandle<Value> {
    mock_model(listener, reply, "deepseek-chat".into())
}
fn mock_model(
    listener: TcpListener,
    reply: String,
    expected_model: String,
) -> thread::JoinHandle<Value> {
    mock_wire(
        listener,
        reply,
        expected_model,
        "/v1/chat/completions".into(),
        "Bearer synthetic-provider-key".into(),
    )
}
fn mock_wire(
    listener: TcpListener,
    reply: String,
    expected_model: String,
    path: String,
    auth: String,
) -> thread::JoinHandle<Value> {
    thread::spawn(move || {
        listener.set_nonblocking(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok((mut socket, _)) = listener.accept() {
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert!(reader.read_line(&mut headers).unwrap() > 0)
                }
                assert!(
                    headers.starts_with(&format!("POST {path} HTTP/1.1")),
                    "{headers}"
                );
                assert!(headers.contains(&auth));
                let mut data = vec![
                    0;
                    headers
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .unwrap()
                        .parse()
                        .unwrap()
                ];
                reader.read_exact(&mut data).unwrap();
                let body: Value = serde_json::from_slice(&data).unwrap();
                if !path.contains("/models/") {
                    assert_eq!(body["model"], expected_model);
                }
                assert!(body.to_string().contains("MARKER"));
                assert!(!headers.contains("private-header"));
                assert!(!body.to_string().contains("private-metadata"));
                let content_type = if body["stream"] == true {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{reply}",reply.len()).unwrap();
                return body;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "No Chat Completions request"
            );
            thread::sleep(Duration::from_millis(10));
        }
    })
}

fn send(url: &str, path: &str, auth: &str, body: Value) -> String {
    let addr = url.strip_prefix("http://").unwrap();
    let mut socket = std::net::TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}\r\nX-Test: private-header\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.to_string().len()
    );
    socket.write_all(request.as_bytes()).unwrap();
    let mut reply = String::new();
    socket.read_to_string(&mut reply).unwrap();
    reply
}
#[test]
fn opencode_session_is_host_scoped_and_stable_only_for_the_run() {
    use crate::codex_launch::compaction::tests::exchange_body;
    const ANSWER: &str =
        r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}]}"#;
    let mut sessions = std::collections::HashSet::new();
    for (agent, host, required) in [
        ("antigravity", "opencode.ai", true),
        ("codex", "gateway.opencode.ai", true),
        ("dsh", "opencode.ai", true),
        ("dsh", "opencode.ai", true),
        ("codex", "notopencode.ai", false),
        ("antigravity", "opencode.ai.example.org", false),
    ] {
        let (mut route, listener) = fixture();
        route.endpoint = format!("https://{host}/inference/go/v1");
        route.via_chat = agent != "dsh";
        let adapter = ChatAdapter::start_with_proxy(
            agent,
            &route,
            ProxyEnvironment::loopback(listener.local_addr().unwrap()),
            None,
        )
        .unwrap();
        let (path, body) = match agent {
            "antigravity" => (
                "/v1beta/models/deepseek-chat:generateContent",
                json!({"contents":[{"role":"user","parts":[{"text":"hello"}]}]}),
            ),
            "codex" => (
                "/v1/responses",
                json!({"model":"deepseek-chat","input":"hello"}),
            ),
            _ => (
                "/v1/chat/completions",
                json!({"model":"deepseek-chat","messages":[{"role":"user","content":"hello"}]}),
            ),
        };
        let mut previous = None;
        for _ in 0..2 {
            let server = exchange_body(&listener, "200 OK", ANSWER);
            let headers = format!(
                "Authorization: Bearer {}\r\nx-opencode-session: child-controlled",
                adapter.token
            );
            let reply = send(&adapter.base_url, path, &headers, body.clone());
            assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
            let (request, _) = server.join().unwrap();
            assert!(request.starts_with("post /inference/go/v1/chat/completions "));
            assert!(request.contains(&format!("host: {host}\r\n")));
            assert!(!request.contains("child-controlled"));
            let mut ids = request
                .lines()
                .filter_map(|line| line.strip_prefix("x-opencode-session: "));
            if required {
                let text = ids.next().expect("missing OpenCode session");
                let id = uuid::Uuid::parse_str(text).unwrap();
                assert_eq!(id.get_version_num(), 4);
                assert_eq!(id.to_string(), text);
                assert_ne!(id.simple().to_string(), adapter.token);
                if let Some(previous) = previous {
                    assert_eq!(id, previous);
                } else {
                    assert!(sessions.insert(id), "session reused across runs");
                    previous = Some(id);
                }
            }
            assert!(ids.next().is_none(), "unexpected session header for {host}");
        }
    }
}

#[test]
fn token_host_path_and_lifetime_are_run_scoped() {
    let (mut route, listener) = fixture();
    listener.set_nonblocking(true).unwrap();
    let adapter = ChatAdapter::start("codex", &route, &Default::default()).unwrap();
    let auth = format!("Authorization: Bearer {}", adapter.token);
    for (path, headers, status) in [
        ("/v1/responses", "Authorization: Bearer unrelated", 403),
        (
            "/v1/responses",
            &format!("{auth}\r\nOrigin: https://example.invalid"),
            403,
        ),
        (
            "/v1/responses",
            &format!("{auth}\r\nx-api-key: unrelated"),
            403,
        ),
        (
            "/v1/responses",
            &format!("{auth}\r\nHost: example.invalid"),
            403,
        ),
        ("/v1/messages", &auth, 404),
        ("/v1/responses/compact", &auth, 404),
    ] {
        let res = send(&adapter.base_url, path, headers, json!({"input":"MARKER"}));
        assert!(res.starts_with(&format!("HTTP/1.1 {status}")), "{res}");
    }
    assert!(listener.accept().is_err());
    let url = adapter.base_url.clone();
    drop(adapter);
    assert!(std::net::TcpStream::connect(url.strip_prefix("http://").unwrap()).is_err());
    for invalid in [
        "http://example.invalid",
        "https://user:pass@example.invalid",
        "https://example.invalid/?token=x",
        "https://example.invalid/#fragment",
    ] {
        route.endpoint = invalid.into();
        assert!(ChatAdapter::start("codex", &route, &Default::default()).is_err());
    }
}
#[test]
fn tool_calls_stream_in_fragments_and_round_trip_in_all_protocols() {
    for (agent, path, mut body, alias, expected) in [
        (
            "codex",
            "/v1/responses",
            json!({"tools":[{"type":"namespace","name":"files","tools":[{"type":"function","name":"read"}]}],"input":[{"role":"user","content":"MARKER"},{"type":"function_call","namespace":"files","name":"read","arguments":"{}","call_id":"old"},{"type":"function_call_output","call_id":"old","output":"tool_ok"}]}),
            "files__read",
            "response.completed",
        ),
        (
            "antigravity",
            "/v1beta/models/deepseek-chat:streamGenerateContent?alt=sse",
            json!({"tools":[{"functionDeclarations":[{"name":"read"}]}],"contents":[{"role":"user","parts":[{"text":"MARKER"}]},{"role":"model","parts":[{"functionCall":{"name":"read","args":{}}}]},{"role":"user","parts":[{"functionResponse":{"name":"read","response":{"output":"tool_ok"}}}]}]}),
            "read",
            "functionCall",
        ),
        (
            "claude-code",
            "/v1/messages?beta=true",
            json!({"tools":[{"name":"read","input_schema":{"type":"object"}}],"messages":[{"role":"user","content":"MARKER"},{"role":"assistant","content":[{"type":"tool_use","name":"read","input":{},"id":"old"}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"old","content":"tool_ok"}]}]}),
            "read",
            "message_stop",
        ),
    ] {
        let (route, listener) = fixture();
        let adapter = ChatAdapter::start(agent, &route, &Default::default()).unwrap();
        let chunks = [
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"new-id","type":"function","function":{"name":alias,"arguments":"{\"x\":"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"42}"}}]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3}}),
        ];
        let server = mock(
            listener,
            chunks
                .iter()
                .map(|v| format!("data: {v}\r\n\r\n"))
                .collect::<String>()
                + "data: [DONE]\r\n\r\n",
        );
        body["stream"] = json!(true);
        body["metadata"] = json!({"id":"private-metadata"});
        let res = send(
            &adapter.base_url,
            path,
            &format!("Authorization: Bearer {}", adapter.token),
            body,
        );
        assert!(
            res.contains(expected)
                && res.contains("new-id")
                && res.contains("42")
                && res.contains("\"name\":\"read\""),
            "{res}"
        );
        if agent == "codex" {
            assert!(res.contains("\"namespace\":\"files\""))
        }
        let chat = server.join().unwrap();
        assert_eq!(chat["tools"][0]["function"]["name"], alias);
        let call = &chat["messages"][1]["tool_calls"][0];
        assert_eq!(call["function"]["name"], alias);
        assert_eq!(chat["messages"][2]["tool_call_id"], call["id"]);
        assert!(
            chat["messages"][2]["content"]
                .as_str()
                .unwrap()
                .contains("tool_ok")
        );
    }
}
#[test]
fn non_streaming_and_incomplete_tool_rejection() {
    for (agent, path, body, expected) in [
        (
            "codex",
            "/v1/responses",
            json!({"input":"MARKER"}),
            "output_text",
        ),
        (
            "claude-code",
            "/v1/messages",
            json!({"messages":[{"role":"user","content":"MARKER"}]}),
            "end_turn",
        ),
        (
            "antigravity",
            "/v1beta/models/deepseek-chat:generateContent",
            json!({"contents":[{"parts":[{"text":"MARKER"}]}]}),
            "STOP",
        ),
    ] {
        let (route, listener) = fixture();
        let adapter = ChatAdapter::start(agent, &route, &Default::default()).unwrap();
        let auth = format!("Authorization: Bearer {}", adapter.token);
        let incomplete=mock(listener.try_clone().unwrap(),json!({"choices":[{"message":{"tool_calls":[{"id":"bad","function":{"name":"invented","arguments":"{"}}]},"finish_reason":"length"}]}).to_string());
        assert!(send(&adapter.base_url, path, &auth, body.clone()).starts_with("HTTP/1.1 502"));
        incomplete.join().unwrap();
        let server = mock(
            listener,
            json!({"choices":[{"message":{"content":"hello"},"finish_reason":"stop"}]}).to_string(),
        );
        let res = send(&adapter.base_url, path, &auth, body);
        assert!(res.contains(expected) && res.contains("hello"), "{res}");
        assert_eq!(server.join().unwrap()["stream"], false);
    }
}

fn stock(agent: &str, bin: &str) {
    stock_level(agent, bin, None)
}

fn stock_level(agent: &str, bin: &str, level: Option<&str>) {
    let root = tempfile::tempdir().unwrap();
    let (mut route, listener) = fixture();
    if let Some(level) = level {
        use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};
        let store = ProviderConfigStore::new(root.path(), ProviderConfigLocale::En);
        let provider=store.upsert(&json!({"cli":"claude-code","name":"fixture","model":"deepseek-flash","apiKey":route.api_key,"endpoint":"https://api.deepseek.com/anthropic",
            "modelMetadata":[{"id":"deepseek-flash","contextWindow":1048576,"supportedEfforts":["low","high","max"]}]})).unwrap();
        let plan = json!({"rows":[{"target":{"source":"claude-code","providerId":provider["id"],"model":"deepseek-flash"},"effort":"none"}],"defaultIndex":0});
        store
            .edit_agent_allocation(
                agent,
                false,
                store.snapshot().unwrap()["revision"].as_u64().unwrap(),
                Some(&plan),
            )
            .unwrap();
        let mut card = store.agent_default(agent).unwrap().unwrap().binding();
        assert!(
            store
                .session_efforts(agent, &card)
                .unwrap()
                .iter()
                .any(|v| v == level)
        );
        card["agentEffort"] = json!(level);
        let local = route.endpoint;
        route = store.agent_launch(agent, Some(&card)).unwrap().unwrap();
        assert!(route.thinking_switch);
        // The sole network destination in this test is the loopback fixture.
        route.endpoint = local;
    }
    let adapter = ChatAdapter::start(agent, &route, &Default::default()).unwrap();
    let server = mock_model(listener,"data: {\"choices\":[{\"delta\":{\"content\":\"FIXTURE_OK\"}}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into(),route.target.model.clone());
    let mut cmd = std::process::Command::new(std::env::var_os(bin).unwrap());
    cmd.env_clear()
        .env("HOME", root.path())
        .env("TMPDIR", root.path())
        .env("PATH", "/usr/bin:/bin")
        .current_dir(root.path());
    match agent {
        "antigravity" => cmd
            .env("AGY_LLM_GATEWAY_URL", &adapter.base_url)
            .env("AGY_LLM_GATEWAY_API_KEY", &adapter.token)
            .env("AGY_LLM_GATEWAY_WIRE_PROTOCOL", "genai")
            .arg("--gemini_dir")
            .arg(root.path().join(".gemini"))
            .args([
                "--model",
                "deepseek-chat",
                "--output-format",
                "stream-json",
                "--print-timeout",
                "10s",
                "-p",
            ]),
        "dsh" => {
            let patch = root.path().join("fixture.yml");
            let dump = "- id: llm-pi-ai\n- id: agent-default-model\n";
            let content = crate::dsh_launch::model_patch_at(
                dump,
                &route,
                &format!("{}/v1", adapter.base_url),
            )
            .unwrap();
            assert!(!content.contains("reasoningEffort"));
            std::fs::write(&patch, content).unwrap();
            cmd.env("DSH_HOME", root.path().join("dsh"))
                .env("MATOU_DSH_ROUTE_KEY", &adapter.token)
                .args(["headless", "--patch"])
                .arg(patch)
        }
        "codex" => cmd
            .env("CODEX_HOME", root.path())
            .env("DEMO_KEY", &adapter.token)
            .args([
                "exec",
                "--skip-git-repo-check",
                "--json",
                "-c",
                "check_for_update_on_startup=false",
                "-c",
                "web_search=\"disabled\"",
                "-c",
                "model_provider=\"fixture\"",
                "-c",
                &format!("model={}", json!(route.target.model)),
                "-c",
                "model_providers.fixture.name=\"fixture\"",
                "-c",
                &format!(
                    "model_providers.fixture.base_url=\"{}/v1\"",
                    adapter.base_url
                ),
                "-c",
                "model_providers.fixture.wire_api=\"responses\"",
                "-c",
                "model_providers.fixture.env_key=\"DEMO_KEY\"",
                "-c",
                "model_providers.fixture.request_max_retries=0",
                "-c",
                "model_providers.fixture.stream_max_retries=0",
            ]),
        _ => cmd
            .env("ANTHROPIC_BASE_URL", &adapter.base_url)
            .env("ANTHROPIC_API_KEY", &adapter.token)
            .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
            .args(["--bare", "--model", "deepseek-chat", "-p"]),
    };
    if agent == "codex"
        && let Some(value) =
            level.filter(|v| matou_native_core::provider_config::CODEX_EFFORTS.contains(v))
    {
        cmd.arg("-c")
            .arg(format!("model_reasoning_effort={}", json!(value)));
    }
    let out = cmd.arg("MARKER").output().unwrap();
    assert!(
        out.status.success() && String::from_utf8_lossy(&out.stdout).contains("FIXTURE_OK"),
        "{out:?}"
    );
    let body = server.join().unwrap();
    if let Some(level) = level {
        assert_eq!(
            body["thinking"]["type"],
            if level == "none" {
                "disabled"
            } else {
                "enabled"
            }
        );
        if level == "none" {
            assert!(body.get("reasoning_effort").is_none())
        } else {
            assert_eq!(body["reasoning_effort"], level)
        }
        println!(
            "{agent} {level}: thinking={} reasoning_effort={}",
            body["thinking"], body["reasoning_effort"]
        );
    }
}
#[test]
#[ignore = "requires loopback-only sandbox and isolated CLI executables"]
fn stock_effort_matrix() {
    for (agent, bin) in [("codex", "MATOU_TEST_CODEX"), ("dsh", "MATOU_TEST_DSH")] {
        for level in ["none", "low", "high", "max"] {
            stock_level(agent, bin, Some(level))
        }
    }
}

#[test]
#[ignore = "requires isolated HOME, loopback-only sandbox and MATOU_TEST_CODEX"]
fn stock_codex() {
    stock("codex", "MATOU_TEST_CODEX");
}
#[test]
#[ignore = "requires isolated HOME, loopback-only sandbox and MATOU_TEST_AGY"]
fn stock_agy() {
    stock("antigravity", "MATOU_TEST_AGY");
}
#[test]
#[ignore = "requires isolated HOME, loopback-only sandbox and MATOU_TEST_CLAUDE"]
fn stock_claude() {
    stock("claude-code", "MATOU_TEST_CLAUDE");
}

#[test]
fn chat_only_agy_launch_keeps_identity_after_search_overlay() {
    use crate::antigravity_launch as agy;
    let tmp = tempfile::tempdir().unwrap();
    let (route, _upstream) = fixture();
    let hash = route.endpoint_hash();
    let mut env = BTreeMap::new();
    env.insert(
        "AGY_BIN".into(),
        std::env::current_exe().unwrap().into_os_string(),
    );
    let mut plan = agy::prepare_routed(
        agy::LaunchInput {
            cwd: tmp.path(),
            settings_path: None,
            model: None,
            permission: agy::PermissionMode::Default,
            mode: agy::LaunchMode::Fresh,
            inherited_environment: env,
            run_environment: Default::default(),
        },
        Some(route),
    )
    .unwrap();
    assert_eq!(plan.preferences["agentEndpointHash"], hash);
    assert!(
        !plan
            .environment
            .values()
            .any(|v| v == "synthetic-provider-key")
    );
    let mut previous = String::new();
    for round in 0..2 {
        if round == 1 {
            let (mut search, _listener) = fixture();
            search.via_chat = false;
            crate::agent_search::antigravity(&search, &mut plan).unwrap();
        }
        let actual = agy::endpoint_hash(
            agy::env_value(&plan.environment, "AGY_LLM_GATEWAY_URL")
                .unwrap()
                .to_str()
                .unwrap(),
        );
        let proxy = plan.search.as_ref().unwrap();
        assert_ne!(actual, hash);
        assert_eq!(proxy.upstream_hash(&actual), Some(hash.as_str()));
        assert_eq!(proxy.upstream_hash(&previous), None);
        previous = actual;
    }
}

#[test]
fn chat_preserves_agent_effort_and_rejects_unknown_settings() {
    for (kind, mut data) in [
        (
            Protocol::Messages,
            json!({"messages":[{"role":"user","content":"text"}],"output_config":{"effort":"high"}}),
        ),
        (
            Protocol::Responses,
            json!({"input":"text","reasoning":{"effort":"high"}}),
        ),
        (
            Protocol::Gemini,
            json!({"contents":[{"role":"user","parts":[{"text":"text"}]}],"generationConfig":{"thinkingConfig":{"thinkingLevel":"HIGH"}}}),
        ),
    ] {
        assert_eq!(
            request::convert(kind, &data, "model", true).unwrap().body["reasoning_effort"],
            "high"
        );
        match kind {
            Protocol::Messages => data["output_config"]["effort"] = json!("unknown"),
            Protocol::Responses => data["reasoning"]["effort"] = json!("unknown"),
            Protocol::Gemini => {
                data["generationConfig"]["thinkingConfig"]["thinkingLevel"] = json!("unknown")
            }
        }
        assert!(request::convert(kind, &data, "model", true).is_err());
    }
}

#[test]
fn custom_roundtrip_and_aliases() {
    let ns = "files".repeat(25);
    let raw = "patch\n\"中文\"\\";
    let mut input = json!({"tools":[{"type":"namespace","name":ns,"tools":[{"type":"custom","name":"write","format":{"type":"text"}}]}],"tool_choice":{"type":"custom","name":"write","namespace":ns},"input":[{"type":"custom_tool_call","call_id":"old","namespace":ns,"name":"write","input":raw},{"type":"custom_tool_call_output","call_id":"old","output":"ok"}]});
    let chat = request::convert(Protocol::Responses, &input, "demo", false).unwrap();
    let f = &chat.body["messages"][0]["tool_calls"][0]["function"];
    assert_eq!(f["name"], chat.body["tool_choice"]["function"]["name"]);
    assert_eq!(f["name"], chat.body["tools"][0]["function"]["name"]);
    assert!(f["name"].as_str().unwrap().len() <= 64);
    for (args, ok) in [
        (json!({"input":raw}), true),
        (json!({"input":"bad","extra":1}), false),
    ] {
        let reply=response::Output::new(Protocol::Responses,"demo",chat.names.clone()).complete(json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"new","function":{"name":f["name"],"arguments":args.to_string()}}]}}]}));
        assert_eq!(reply.is_ok(), ok);
        if ok {
            let item = &reply.unwrap()["output"][0];
            assert_eq!(item["type"], "custom_tool_call");
            assert_eq!(item["input"], raw);
            assert_eq!(item["namespace"], ns);
        }
    }
    input["tools"][0]["tools"][0]["format"] = json!({"type":"grammar"});
    assert!(request::convert(Protocol::Responses, &input, "demo", false).is_err());
}
#[test]
fn inline_images_and_unmatched_results() {
    let url = "data:image/png;base64,aGk=";
    for (protocol, data) in [
        (
            Protocol::Responses,
            json!({"input":[{"role":"user","content":[{"type":"input_text","text":"hi"},{"type":"input_image","image_url":url}]}]}),
        ),
        (
            Protocol::Messages,
            json!({"messages":[{"role":"user","content":[{"type":"text","text":"hi"},{"type":"image","source":{"type":"base64","media_type":"image/png","data":"aGk="}}]}]}),
        ),
        (
            Protocol::Gemini,
            json!({"contents":[{"parts":[{"text":"hi"},{"inlineData":{"mimeType":"image/png","data":"aGk="}}]}]}),
        ),
    ] {
        let chat = request::convert(protocol, &data, "demo", false).unwrap();
        assert_eq!(
            chat.body["messages"][0]["content"][1]["image_url"]["url"],
            url
        );
        assert!(
            request::convert(
                protocol,
                &serde_json::from_str(&data.to_string().replace("aGk=", "!bad")).unwrap(),
                "demo",
                false
            )
            .is_err()
        );
    }
    assert!(request::convert(Protocol::Messages,&json!({"messages":[{"role":"user","content":[{"type":"tool_result","tool_use_id":"bad","content":"ok"}]}]}),"demo",false).is_err());
}
#[test]
fn custom_stream_usage_and_safe_error() {
    for error in [true, false] {
        let (route, listener) = fixture();
        let adapter = ChatAdapter::start("codex", &route, &Default::default()).unwrap();
        let end = if error {
            json!({"error":{"message":"private-marker"}})
        } else {
            json!({"usage":{"prompt_tokens":12,"completion_tokens":4,"prompt_tokens_details":{"cached_tokens":3}}})
        };
        let chunk = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"new","function":{"name":"patch","arguments":"{\"input\":\"abc\"}"}}]},"finish_reason":"tool_calls"}]});
        let server = mock(
            listener,
            format!("data: {chunk}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
        );
        let res = send(
            &adapter.base_url,
            "/v1/responses",
            &format!("Authorization: Bearer {}", adapter.token),
            json!({"input":"MARKER","tools":[{"type":"custom","name":"patch"}],"stream":true}),
        );
        assert!(!res.contains("private-marker"));
        assert_eq!(res.contains("response.failed"), error, "{res}");
        assert_eq!(res.contains("response.custom_tool_call_input.done"), !error);
        if !error {
            assert!(res.contains("\"cached_tokens\":3"));
        }
        server.join().unwrap();
    }
}

#[test]
fn handoff_keeps_ids_and_rejects_reordered_or_ambiguous_turns() {
    let mut gemini = json!({"contents":[{"role":"model","parts":[{"functionCall":{"name":"f","id":"a","args":{}}},{"functionCall":{"name":"f","id":"b","args":{}}}]},{"role":"user","parts":[{"functionResponse":{"name":"f","id":"b","response":{"ok":true}}},{"functionResponse":{"name":"f","id":"a","response":{"ok":true}}}]}]});
    let chat = request::convert(Protocol::Gemini, &gemini, "demo", false).unwrap();
    assert_eq!(chat.body["messages"][1]["tool_call_id"], "b");
    for part in gemini["contents"][1]["parts"].as_array_mut().unwrap() {
        part["functionResponse"]
            .as_object_mut()
            .unwrap()
            .remove("id");
    }
    assert!(request::convert(Protocol::Gemini, &gemini, "demo", false).is_err());
    let mut claude = json!({"messages":[{"role":"assistant","content":[{"type":"tool_use","name":"f","id":"a","input":{}}]},{"role":"user","content":[{"type":"tool_result","tool_use_id":"a","content":"done"},{"type":"text","text":"next"}]}]});
    let chat = request::convert(Protocol::Messages, &claude, "demo", false).unwrap();
    assert_eq!(chat.body["messages"][2]["content"], "next");
    claude["messages"][1]["content"]
        .as_array_mut()
        .unwrap()
        .reverse();
    assert!(request::convert(Protocol::Messages, &claude, "demo", false).is_err());
}
#[test]
fn rejects_mismatched_custom_result() {
    let data = json!({"input":[{"type":"custom_tool_call","name":"f","input":"data","call_id":"a"},{"type":"function_call_output","call_id":"a","output":"done"}]});
    assert!(request::convert(Protocol::Responses, &data, "demo", false).is_err());
}

#[test]
#[ignore = "requires real third-party Chat Completions endpoint via MATOU_REAL_CHAT_ENDPOINT, MATOU_REAL_CHAT_KEY and MATOU_REAL_CHAT_MODEL"]
fn real_third_party_interop_across_client_protocols() {
    let endpoint = std::env::var("MATOU_REAL_CHAT_ENDPOINT").unwrap();
    let key = std::env::var("MATOU_REAL_CHAT_KEY").unwrap();
    let model = std::env::var("MATOU_REAL_CHAT_MODEL").unwrap();
    let route = AgentRoute {
        thinking_switch: false,
        via_chat: true,
        upstream_protocol: None,
        target: AgentTarget {
            source: "codex".into(),
            provider_id: "real-provider".into(),
            model: model.clone(),
        },
        endpoint,
        api_key: key,
        capacity: 128000,
        compaction: None,
        effort: None,
        context_window: None,
    };
    let env: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    for (agent, path, body) in [
        (
            "codex",
            "/v1/responses".to_owned(),
            json!({
                "model": model,
                "input": [{"role": "user", "content": "Reply with exactly: OK"}],
                "max_output_tokens": 32,
                "stream": true
            }),
        ),
        (
            "antigravity",
            format!("/v1beta/models/{model}:streamGenerateContent?alt=sse"),
            json!({
                "contents": [{"role": "user", "parts": [{"text": "Reply with exactly: OK"}]}],
                "generationConfig": {"maxOutputTokens": 32},
                "stream": true
            }),
        ),
        (
            "claude-code",
            "/v1/messages?beta=true".to_owned(),
            json!({
                "model": model,
                "max_tokens": 32,
                "messages": [{"role": "user", "content": "Reply with exactly: OK"}],
                "stream": true
            }),
        ),
    ] {
        let adapter = ChatAdapter::start(agent, &route, &env).unwrap();
        let res = send(
            &adapter.base_url,
            &path,
            &format!("Authorization: Bearer {}", adapter.token),
            body,
        );
        assert!(
            res.starts_with("HTTP/1.1 200") && res.contains("OK"),
            "{agent}: {res}"
        );
    }
    let adapter = ChatAdapter::start("claude-code", &route, &env).unwrap();
    let res = send(
        &adapter.base_url,
        "/v1/messages?beta=true",
        &format!("Authorization: Bearer {}", adapter.token),
        json!({
            "model": model,
            "max_tokens": 128,
            "tools": [{"name": "lookup_code", "description": "Look up a code",
                "input_schema": {"type": "object", "properties": {"value": {"type": "string"}}, "required": ["value"]}}],
            "messages": [{"role": "user", "content": "Call lookup_code with value 42. Do not answer in text."}],
            "stream": true
        }),
    );
    assert!(
        res.starts_with("HTTP/1.1 200") && res.contains("tool_use") && res.contains("lookup_code"),
        "real tool call: {res}"
    );
}

#[test]
fn agy_session_effort_reaches_chat_even_if_cli_omits_thinking() {
    let (mut route, listener) = fixture();
    route.effort = Some("max".into());
    let adapter = ChatAdapter::start("antigravity", &route, &Default::default()).unwrap();
    let server = mock(
        listener,
        json!({"choices":[{"message":{"content":"hello"},"finish_reason":"stop"}]}).to_string(),
    );
    let res = send(
        &adapter.base_url,
        "/v1beta/models/deepseek-chat:generateContent",
        &format!("Authorization: Bearer {}", adapter.token),
        json!({"contents":[{"role":"user","parts":[{"text":"MARKER"}]}]}),
    );
    assert!(res.contains("hello"), "{res}");
    assert_eq!(server.join().unwrap()["reasoning_effort"], "max");
}

#[test]
fn hot_target_rewrites_model_and_effort_without_restarting_adapter() {
    let (mut route, listener) = fixture();
    route.effort = Some("high".into());
    route.thinking_switch = true;
    let adapter = ChatAdapter::start("antigravity", &route, &Default::default()).unwrap();
    assert_eq!(adapter.current_target().model, "deepseek-chat");
    assert_eq!(adapter.current_target().effort.as_deref(), Some("high"));

    // Hot-swap model AND effort without restarting the adapter; child CLI still sends launch_model!
    adapter.update_target(HotTarget {
        model: "deepseek-v4-pro".into(),
        capacity: 1_048_576,
        effort: Some("low".into()),
        thinking_switch: true,
    });
    assert_eq!(adapter.current_target().model, "deepseek-v4-pro");
    assert_eq!(adapter.current_target().effort.as_deref(), Some("low"));

    let server = mock_model(
        listener,
        json!({"choices":[{"message":{"content":"hot-ok"},"finish_reason":"stop"}]}).to_string(),
        "deepseek-v4-pro".into(),
    );
    let res = send(
        &adapter.base_url,
        "/v1beta/models/deepseek-chat:generateContent",
        &format!("Authorization: Bearer {}", adapter.token),
        json!({"contents":[{"role":"user","parts":[{"text":"MARKER"}]}]}),
    );
    assert!(res.contains("hot-ok"), "{res}");
    let upstream_req = server.join().unwrap();
    assert_eq!(upstream_req["model"], "deepseek-v4-pro");
    assert_eq!(upstream_req["reasoning_effort"], "low");
    assert_eq!(upstream_req["thinking"]["type"], "enabled");

    // Also verify DSH passthrough mode hot-swaps model + effort when child still sends launch_model.
    let (mut dsh_route, dsh_listener) = fixture();
    dsh_route.via_chat = false;
    dsh_route.effort = Some("high".into());
    dsh_route.thinking_switch = true;
    let dsh = ChatAdapter::start("dsh", &dsh_route, &Default::default()).unwrap();
    dsh.update_target(HotTarget {
        model: "deepseek-v4-pro".into(),
        capacity: 1_048_576,
        effort: Some("none".into()),
        thinking_switch: true,
    });
    let dsh_server = mock_model(
        dsh_listener,
        json!({"choices":[{"message":{"content":"dsh-hot"},"finish_reason":"stop"}]}).to_string(),
        "deepseek-v4-pro".into(),
    );
    let dsh_res = send(
        &dsh.base_url,
        "/v1/chat/completions",
        &format!("Authorization: Bearer {}", dsh.token),
        json!({"model":"deepseek-chat","messages":[{"role":"user","content":"MARKER"}]}),
    );
    assert!(dsh_res.contains("dsh-hot"), "{dsh_res}");
    let dsh_req = dsh_server.join().unwrap();
    assert_eq!(dsh_req["model"], "deepseek-v4-pro");
    assert_eq!(dsh_req["thinking"]["type"], "disabled");
    assert!(dsh_req.get("reasoning_effort").is_none());
}

#[test]
fn agy_1_6_gemini_protobuf_tool_schema_normalizes_for_strict_chat_providers() {
    let (route, listener) = fixture();
    let adapter = ChatAdapter::start("antigravity", &route, &Default::default()).unwrap();
    let server = mock(
        listener,
        json!({"choices":[{"message":{"content":"schema-ok"},"finish_reason":"stop"}]}).to_string(),
    );
    let body = json!({
        "contents": [{"role": "user", "parts": [{"text": "MARKER"}]}],
        "tools": [{
            "functionDeclarations": [{
                "name": "update_steps",
                "description": "Update task checklist",
                "parameters": {
                    "type": "OBJECT",
                    "propertyOrdering": ["steps", "ByteOffset", "type"],
                    "properties": {
                        "ByteOffset": {
                            "type": "INTEGER",
                            "nullable": true,
                            "minimum": "0"
                        },
                        "type": {
                            "type": "STRING",
                            "minLength": "1"
                        },
                        "steps": {
                            "type": "ARRAY",
                            "minItems": "1",
                            "maxItems": "12",
                            "items": {
                                "type": "OBJECT",
                                "properties": {
                                    "done": {"type": "BOOLEAN"}
                                }
                            }
                        }
                    },
                    "required": ["steps"]
                }
            }]
        }]
    });
    let res = send(
        &adapter.base_url,
        "/v1beta/models/deepseek-chat:generateContent",
        &format!("Authorization: Bearer {}", adapter.token),
        body,
    );
    assert!(res.contains("schema-ok"), "{res}");
    let upstream = server.join().unwrap();
    let params = &upstream["tools"][0]["function"]["parameters"];
    assert_eq!(params["type"], "object");
    assert!(params.get("propertyOrdering").is_none());
    assert_eq!(
        params["properties"]["ByteOffset"]["type"],
        json!(["integer", "null"])
    );
    assert!(params["properties"]["ByteOffset"].get("nullable").is_none());
    assert_eq!(params["properties"]["ByteOffset"]["minimum"], json!(0.0));
    // A property literally named "type" must remain an object schema, not get lowercased into a string.
    assert_eq!(params["properties"]["type"]["type"], "string");
    assert_eq!(params["properties"]["type"]["minLength"], json!(1));
    assert_eq!(params["properties"]["steps"]["type"], "array");
    assert_eq!(params["properties"]["steps"]["minItems"], json!(1));
    assert_eq!(params["properties"]["steps"]["maxItems"], json!(12));
    assert_eq!(params["properties"]["steps"]["items"]["type"], "object");
    assert_eq!(
        params["properties"]["steps"]["items"]["properties"]["done"]["type"],
        "boolean"
    );
}

#[test]
fn single_protocol_upstreams_serve_all_four_clients_without_exposing_keys() {
    for upstream in ["anthropic-messages", "gemini", "openai-responses"] {
        for agent in ["antigravity", "codex", "dsh", "claude-code"] {
            let (mut route, listener) = fixture();
            route.via_chat = false;
            route.upstream_protocol = Some(upstream.into());
            if upstream != "openai-responses" {
                route.endpoint = route.endpoint.trim_end_matches("/v1").to_owned();
            }
            let (path, auth, response) = match upstream {
                "anthropic-messages" => (
                    "/v1/messages",
                    "x-api-key: synthetic-provider-key",
                    json!({"content":[{"type":"text","text":"native-ok"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}),
                ),
                "gemini" => (
                    "/v1beta/models/deepseek-chat:generateContent",
                    "x-goog-api-key: synthetic-provider-key",
                    json!({"candidates":[{"content":{"parts":[{"text":"native-ok"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}}),
                ),
                _ => (
                    "/v1/responses",
                    "Bearer synthetic-provider-key",
                    json!({"status":"completed","output":[{"type":"message","content":[{"type":"output_text","text":"native-ok"}]}],"usage":{"input_tokens":3,"output_tokens":1}}),
                ),
            };
            let server = mock_wire(
                listener,
                response.to_string(),
                "deepseek-chat".into(),
                path.into(),
                auth.into(),
            );
            let adapter = ChatAdapter::start(agent, &route, &Default::default()).unwrap();
            let (path, body) = match agent {
                "antigravity" => (
                    "/v1beta/models/deepseek-chat:generateContent",
                    json!({"contents":[{"role":"user","parts":[{"text":"MARKER"}]}]}),
                ),
                "codex" => (
                    "/v1/responses",
                    json!({"model":"deepseek-chat","input":"MARKER"}),
                ),
                "dsh" => (
                    "/v1/chat/completions",
                    json!({"model":"deepseek-chat","messages":[{"role":"user","content":"MARKER"}]}),
                ),
                _ => (
                    "/v1/messages",
                    json!({"model":"deepseek-chat","messages":[{"role":"user","content":"MARKER"}],"max_tokens":4096}),
                ),
            };
            let reply = send(
                &adapter.base_url,
                path,
                &format!("Authorization: Bearer {}", adapter.token),
                body,
            );
            assert!(
                reply.starts_with("HTTP/1.1 200"),
                "{agent} {upstream} {reply}"
            );
            assert!(reply.contains("native-ok"), "{reply}");
            assert!(!reply.contains("synthetic-provider-key"));
            server.join().unwrap();
        }
    }
}

#[test]
fn single_protocol_streams_translate_text_and_finish_for_every_client() {
    for upstream in ["anthropic-messages", "gemini", "openai-responses"] {
        for agent in ["antigravity", "codex", "dsh", "claude-code"] {
            let (mut route, listener) = fixture();
            route.via_chat = false;
            route.upstream_protocol = Some(upstream.into());
            if upstream != "openai-responses" {
                route.endpoint = route.endpoint.trim_end_matches("/v1").to_owned();
            }
            let (path, auth, response) = match upstream {
                "anthropic-messages" => (
                    "/v1/messages",
                    "x-api-key: synthetic-provider-key",
                    vec![
                        json!({"type":"message_start","message":{"usage":{"input_tokens":3,"cache_read_input_tokens":7,"cache_creation_input_tokens":5}}}),
                        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"stream-ok"}}),
                        json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call_fixture","name":"read","input":{}}}),
                        json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"file\":\"a\"}"}}),
                        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":2}}),
                        json!({"type":"message_stop"}),
                    ],
                ),
                "gemini" => (
                    "/v1beta/models/deepseek-chat:streamGenerateContent?alt=sse",
                    "x-goog-api-key: synthetic-provider-key",
                    vec![
                        json!({"candidates":[{"content":{"parts":[{"text":"stream-ok"}]}}]}),
                        json!({"candidates":[{"content":{"parts":[{"functionCall":{"name":"read","args":{"file":"a"}}}]}}]}),
                        json!({"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":2,"thoughtsTokenCount":5}}),
                    ],
                ),
                _ => (
                    "/v1/responses",
                    "Bearer synthetic-provider-key",
                    vec![
                        json!({"type":"response.output_text.delta","delta":"stream-ok"}),
                        json!({"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call_fixture","name":"read"}}),
                        json!({"type":"response.function_call_arguments.delta","output_index":1,"delta":"{\"file\":\"a\"}"}),
                        json!({"type":"response.completed","response":{"usage":{"input_tokens":13,"output_tokens":12,"input_tokens_details":{"cached_tokens":8},"output_tokens_details":{"reasoning_tokens":5}}}}),
                    ],
                ),
            };
            let wire = response
                .into_iter()
                .map(|v| format!("data: {v}\n\n"))
                .collect::<String>();
            let server = mock_wire(
                listener,
                wire,
                "deepseek-chat".into(),
                path.into(),
                auth.into(),
            );
            let adapter = ChatAdapter::start(agent, &route, &Default::default()).unwrap();
            let (path, mut body) = match agent {
                "antigravity" => (
                    "/v1beta/models/deepseek-chat:streamGenerateContent",
                    json!({"contents":[{"role":"user","parts":[{"text":"MARKER"}]}]}),
                ),
                "codex" => (
                    "/v1/responses",
                    json!({"model":"deepseek-chat","input":"MARKER","stream":true}),
                ),
                "dsh" => (
                    "/v1/chat/completions",
                    json!({"model":"deepseek-chat","messages":[{"role":"user","content":"MARKER"}],"stream":true}),
                ),
                _ => (
                    "/v1/messages",
                    json!({"model":"deepseek-chat","messages":[{"role":"user","content":"MARKER"}],"max_tokens":4096,"stream":true}),
                ),
            };
            body["tools"] = match agent {
                "antigravity" => {
                    json!([{"functionDeclarations":[{"name":"read","parameters":{"type":"OBJECT"}}]}])
                }
                "claude-code" => json!([{"name":"read","input_schema":{"type":"object"}}]),
                "codex" => {
                    json!([{"type":"function","name":"read","parameters":{"type":"object"}}])
                }
                _ => {
                    json!([{"type":"function","function":{"name":"read","parameters":{"type":"object"}}}])
                }
            };
            let reply = send(
                &adapter.base_url,
                path,
                &format!("Authorization: Bearer {}", adapter.token),
                body,
            );
            assert!(
                reply.starts_with("HTTP/1.1 200"),
                "{agent} {upstream} {reply}"
            );
            if agent == "codex" && upstream == "anthropic-messages" {
                assert!(reply.contains(r#""input_tokens":15"#) && reply.contains(r#""cached_tokens":7"#));
            }
            if agent == "codex" && upstream == "gemini" {
                assert!(reply.contains(r#""output_tokens":7"#) && reply.contains(r#""reasoning_tokens":5"#));
            }
            if agent == "codex" && upstream == "openai-responses" {
                assert!(reply.contains(r#""input_tokens":13"#) && reply.contains(r#""output_tokens":12"#));
                assert!(reply.contains(r#""cached_tokens":8"#) && reply.contains(r#""reasoning_tokens":5"#));
            }
            assert!(reply.contains("stream-ok"), "{agent} {upstream} {reply}");
            assert!(
                !reply.contains("stream failed"),
                "{agent} {upstream} {reply}"
            );
            assert!(reply.contains("read"), "{agent} {upstream} {reply}");
            server.join().unwrap();
        }
    }
}

#[test]
fn parallel_tool_results_reach_messages_and_gemini_as_one_user_turn() {
    for upstream in ["anthropic-messages", "gemini"] {
        let (mut route, listener) = fixture();
        route.via_chat = false;
        route.upstream_protocol = Some(upstream.into());
        route.endpoint = route.endpoint.trim_end_matches("/v1").to_owned();
        let gemini = upstream == "gemini";
        let path = if gemini {
            "/v1beta/models/deepseek-chat:generateContent"
        } else {
            "/v1/messages"
        };
        let auth = if gemini {
            "x-goog-api-key: synthetic-provider-key"
        } else {
            "x-api-key: synthetic-provider-key"
        };
        let response = if gemini {
            json!({"candidates":[{"content":{"parts":[{"text":"parallel-ok"}]},"finishReason":"STOP"}]})
        } else {
            json!({"content":[{"type":"text","text":"parallel-ok"}],"stop_reason":"end_turn"})
        };
        let server = mock_wire(
            listener,
            response.to_string(),
            "deepseek-chat".into(),
            path.into(),
            auth.into(),
        );
        let adapter = ChatAdapter::start("dsh", &route, &Default::default()).unwrap();
        let body = upstream::parallel_regression_tests::conversation();
        let result = send(
            &adapter.base_url,
            "/v1/chat/completions",
            &format!("Authorization: Bearer {}", adapter.token),
            body,
        );
        assert!(result.starts_with("HTTP/1.1 200"), "{result}");
        assert!(result.contains("parallel-ok"));
        let wire = server.join().unwrap();
        let rows = wire[if gemini { "contents" } else { "messages" }]
            .as_array()
            .unwrap();
        assert_eq!(rows.len(), 3);
        assert!(
            rows.windows(2)
                .all(|pair| pair[0]["role"] != pair[1]["role"])
        );
        let parts = rows[2][if gemini { "parts" } else { "content" }]
            .as_array()
            .unwrap();
        assert_eq!(parts.len(), 4);
        if gemini {
            assert_eq!(parts[0]["functionResponse"]["name"], "read_first");
            assert_eq!(parts[1]["functionResponse"]["name"], "read_second");
            assert_eq!(
                parts[0]["functionResponse"]["response"]["result"],
                r#"{"value":42}"#
            );
        } else {
            assert_eq!(parts[0]["tool_use_id"], "a");
            assert_eq!(parts[1]["tool_use_id"], "b");
            assert_eq!(parts[0]["content"], r#"{"value":42}"#);
        }
    }
}
