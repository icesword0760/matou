use super::*;
use serde_json::json;
#[test]
fn dsh_requires_unambiguous_plugin() {
    let entry = "- id: web\n  name: '@deepseek-ai/dsh-web'\n  config:\n    searchProvider: deepseek-official\n    fetchProvider: http\n- id: web-search-deepseek\n  name: '@deepseek-ai/dsh-web-search-deepseek'\n  config:\n    apiKeyEnv: DEEPSEEK_API_KEY\n";
    assert!(check_dsh(entry).is_ok());
    let (mut route, _listener) = fixture("search-only");
    let mut env = Env::new();
    let mut metadata = json!({"agentCompactionHash":"preserve"});
    let mut patch = String::from("- id: llm-pi-ai\n");
    let router = dsh(&route, entry, &mut metadata, &mut patch, &mut env).unwrap();
    assert!(patch.contains(&router.url) && patch.contains(SEARCH_KEY));
    assert!(!patch.contains(&router.token) && !patch.contains(&route.api_key));
    assert_eq!(metadata["agentCompactionHash"], "preserve");
    assert_eq!(metadata["agentWebSearchHash"], route.endpoint_hash());
    route.effort = Some("low".into());
    assert!(dsh(&route, entry, &mut metadata, &mut patch, &mut env).is_err());
    for dump in [
        String::new(),
        entry.repeat(2),
        format!("{entry}  disabled: true"),
        format!("{entry}  config:\n    apiKey: custom"),
        format!("{entry}- id: web-search-other"),
    ] {
        assert!(check_dsh(&dump).is_err());
    }
}
#[test]
fn codex_requires_citations() {
    let mut result = json!({"output":[{"type":"message","content":[{"type":"output_text","text":"fact","annotations":[]}]}]});
    assert!(citations(&result).is_none());
    result["output"][0]["content"][0]["annotations"] =
        json!([{"type":"url_citation","url":"https://example.invalid/a"}]);
    assert!(citations(&result).is_none());
    result["output"]
        .as_array_mut()
        .unwrap()
        .insert(0, json!({"type":"web_search_call","status":"completed"}));
    let text = citations(&result).unwrap();
    assert!(text.contains("fact") && text.contains("https://example.invalid/a"));
    for bad in [
        "https://a b",
        "https://localhost/private",
        "https://127.0.0.1",
        "https:relative",
        "https://example.invalid/a b",
    ] {
        let mut invalid = result.clone();
        invalid["output"][1]["content"][0]["annotations"][0]["url"] = json!(bad);
        assert!(citations(&invalid).is_none());
    }
    result["status"] = json!("incomplete");
    assert!(citations(&result).is_none());
}
#[test]
fn gemini_rebuilds_only_query() {
    let mut data = json!({"contents":[{"role":"user","parts":[{"text":"needle"}]}],"systemInstruction":"private","labels":{"id":"private"},"tools":[{"googleSearch":{"nested":{}}}]});
    let request = gemini_query(&data, Some("low")).unwrap();
    assert!(!request.to_string().contains("private"));
    assert_eq!(
        request["generationConfig"]["thinkingConfig"]["thinkingLevel"],
        "LOW"
    );
    data["contents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"model","parts":[{"text":"private"}]}));
    assert!(gemini_query(&data, None).is_none());
}

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
fn fixture(model: &str) -> (AgentRoute, TcpListener) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    (
        AgentRoute {
            thinking_switch: false,
            upstream_protocol: None,
            via_chat: false,
            target: serde_json::from_value(
                json!({"source":"codex","providerId":"demo","model":model}),
            )
            .unwrap(),
            endpoint: format!("http://{}", listener.local_addr().unwrap()),
            api_key: format!("fake-{model}"),
            capacity: 128000,
            compaction: None,
            effort: None,
            context_window: None,
        },
        listener,
    )
}
fn receive(listener: &TcpListener) -> (TcpStream, String, Value) {
    listener.set_nonblocking(true).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut sock = loop {
        match listener.accept() {
            Ok((socket, _)) => break socket,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("missing mock request: {e}"),
        }
    };
    sock.set_nonblocking(false).unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut r = BufReader::new(&mut sock);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(r.read_line(&mut headers).unwrap() > 0);
    }
    let n = headers
        .to_ascii_lowercase()
        .lines()
        .find_map(|l| {
            l.strip_prefix("content-length: ")
                .map(|v| v.parse::<usize>().unwrap())
        })
        .unwrap();
    let mut bytes = vec![0; n];
    r.read_exact(&mut bytes).unwrap();
    (sock, headers, serde_json::from_slice(&bytes).unwrap())
}
fn respond(mut sock: TcpStream, status: u16, typ: &str, data: &str) {
    write!(sock,"HTTP/1.1 {status} test\r\nContent-Type: {typ}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len()).unwrap();
}
fn send(router: &Router, path: &str, body: &Value, token: &str) -> String {
    send_with_timeout(router,path,body,token,5)
}
fn send_with_timeout(router: &Router, path: &str, body: &Value, token: &str, seconds:u64) -> String {
    let host = router.url.strip_prefix("http://").unwrap();
    let mut socket = TcpStream::connect(host).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(seconds)))
        .unwrap();
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    response
}
fn codex_answer() -> Value {
    json!({"output":[{"type":"web_search_call","status":"completed"},{"type":"message","content":[{"type":"output_text","text":"RESULT_MARKER","annotations":[{"type":"url_citation","url":"https://example.invalid/item"}]}]}]})
}
#[test]
fn three_transports_isolate_requests_citations_and_errors() {
    for agent in ["codex", "agy", "dsh"] {
        let (mut route, search) = fixture("lookup");
        let (primary, main) = fixture("primary");
        let (protocol, path, body, answer) = match agent {
            "codex" => {
                route.effort = Some("low".into());
                (
                    Protocol::Codex,
                    "/mcp",
                    json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_web","arguments":{"query":"needle"},"_meta":"private"}}),
                    codex_answer(),
                )
            }
            "agy" => (
                Protocol::Gemini {
                    main: Destination::new(&primary.endpoint, &primary.api_key, "primary").unwrap(),
                },
                "/v1beta/models/primary:generateContent",
                json!({"contents":[{"role":"user","parts":[{"text":"needle"}]}],"systemInstruction":"private","tools":[{"googleSearch":{}}]}),
                json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"RESULT_MARKER"}]},"groundingMetadata":{"webSearchQueries":["needle"],"groundingChunks":[{"web":{"uri":"https://example.invalid/item"}}]}}]}),
            ),
            _ => (
                Protocol::Dsh,
                "/messages",
                json!({"model":"lookup","messages":[{"role":"user","content":[{"type":"text","text":"needle"}]}],"system":"private","tools":[{"type":"web_search_20250305","name":"web_search","max_uses":5}],"max_tokens":1024,"thinking":{"type":"disabled"}}),
                json!({"stop_reason":"end_turn","content":[{"type":"server_tool_use","name":"web_search","id":"s1"},{"type":"web_search_tool_result","tool_use_id":"s1","content":[{"type":"web_search_result","title":"RESULT_MARKER","url":"https://example.invalid/item"}]}]}),
            ),
        };
        let router = Router::start(protocol, &route, &Env::new(), None).unwrap();
        assert!(send(&router, path, &Value::Null, "wrong").starts_with("HTTP/1.1 403"));
        let mock = thread::spawn(move || {
            let mut missing = answer.clone();
            match agent {
                "codex" => missing["output"][0]["status"] = json!("failed"),
                "agy" => {
                    missing["candidates"][0]["groundingMetadata"]["webSearchQueries"] = json!([])
                }
                _ => missing["content"][1]["tool_use_id"] = json!("unrelated"),
            }
            for (status, answer) in [
                (200, answer.clone()),
                (400, answer.clone()),
                (200, missing),
                (401, answer.clone()),
                (429, answer.clone()),
                (503, answer.clone()),
                (
                    200,
                    json!({"error":{"message":"secret"},"output":answer["output"],"candidates":answer["candidates"],"content":answer["content"]}),
                ),
            ] {
                let (socket, headers, data) = receive(&search);
                assert!(
                    headers.contains("Bearer fake-lookup") && !headers.contains("fake-primary")
                );
                assert!(
                    !data.to_string().contains("private") && data.to_string().contains("needle")
                );
                match agent {
                    "codex" => {
                        assert_eq!(data["reasoning"]["effort"], "low");
                        assert_eq!(data["input"], "needle");
                    }
                    "agy" => {
                        assert!(headers.starts_with("POST /v1beta/models/lookup:generateContent "))
                    }
                    _ => {
                        assert_eq!(data["thinking"]["type"], "disabled");
                        assert!(headers.contains("x-api-key: fake-lookup"));
                    }
                }
                respond(socket, status, "application/json", &answer.to_string());
            }
        });
        let response = send(&router, path, &body, &router.token);
        assert!(
            response.contains("RESULT_MARKER") && response.contains("https://example.invalid/item"),
            "{agent}: {response}"
        );
        let failure = send(&router, path, &body, &router.token);
        assert!(
            !failure.contains("RESULT_MARKER")
                && (failure.contains("\"isError\":true") || failure.starts_with("HTTP/1.1 502"))
        );
        assert!(failure.contains("search_rejected"));
        for expected in [
            "search_unverified",
            "search_auth",
            "search_limit",
            "search_network",
        ] {
            let failure = send(&router, path, &body, &router.token);
            assert!(
                failure.contains(expected) && !failure.contains("RESULT_MARKER"),
                "{failure}"
            );
        }
        let invalid = send(&router, path, &body, &router.token);
        assert!(
            invalid.contains("search_unverified")
                && !invalid.contains("secret")
                && !invalid.contains("RESULT_MARKER")
        );
        mock.join().unwrap();
        main.set_nonblocking(true).unwrap();
        assert!(main.accept().is_err());
    }
}
#[test]
fn codex_per_launch_only() {
    let (search, _) = fixture("lookup");
    let mut argv = vec!["--ask-for-approval".into(), "on-request".into()];
    let mut env = Env::new();
    let mut metadata = json!({});
    let router = codex(&search, &mut metadata, &mut argv, &mut env).unwrap();
    assert_eq!(&argv[..2], ["--ask-for-approval", "on-request"]);
    assert!(argv.contains(&"web_search=\"disabled\"".to_string()));
    assert!(!format!("{argv:?}{env:?}{metadata}").contains(&search.api_key));
    assert!(!format!("{argv:?}{metadata}").contains(&router.token));
    assert_eq!(metadata["agentWebSearchHash"], search.endpoint_hash());
    assert!(!argv.iter().any(|s| s.contains("approval_policy")));
}

#[test]
#[ignore = "requires stock Codex, blank HOME and loopback sandbox"]
fn stock_codex_roundtrip() {
    let root = tempfile::tempdir().unwrap();
    let (primary, main) = fixture("gpt-5.4");
    let (route, search) = fixture("lookup");
    let mut env = Env::new();
    let mut argv = vec![];
    let mut metadata = json!({});
    let _router = codex(&route, &mut metadata, &mut argv, &mut env).unwrap();
    let mock = thread::spawn(move || {
        for step in 0..2 {
            let (socket, _, data) = receive(&main);
            let tools = data["tools"].as_array().unwrap();
            assert!(!tools.iter().any(|t| t["type"] == "web_search"));
            let item = if step == 0 {
                let tool = tools
                    .iter()
                    .find(|t| {
                        t["name"]
                            .as_str()
                            .is_some_and(|s| s.starts_with("mcp__matou_web_"))
                    })
                    .expect("search MCP");
                json!({"type":"function_call","namespace":tool["name"],"name":"search_web","arguments":"{\"query\":\"needle\"}","call_id":"call_1","id":"fc_1"})
            } else {
                let raw = data.to_string();
                assert!(
                    raw.contains("RESULT_MARKER") && raw.contains("https://example.invalid/item")
                );
                json!({"type":"message","role":"assistant","id":"msg_1","content":[{"type":"output_text","text":"done"}]})
            };
            let response = json!({"id":"resp_1","status":"completed","output":[item],"usage":{"input_tokens":100,"output_tokens":3,"total_tokens":103}});
            let mut body = String::new();
            for event in [
                json!({"type":"response.created","response":{"id":"resp_1"}}),
                json!({"type":"response.output_item.done","item":item}),
                json!({"type":"response.completed","response":response}),
            ] {
                body += &format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap()
                );
            }
            respond(socket, 200, "text/event-stream", &body);
            if step == 0 {
                let (socket, _, query) = receive(&search);
                assert_eq!(query["input"], "needle");
                assert!(!query.to_string().contains("PRIVATE_A"));
                respond(socket, 200, "application/json", &codex_answer().to_string());
            }
        }
    });
    let output = std::process::Command::new(std::env::var_os("MATOU_TEST_CODEX").unwrap())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.path())
        .env("CODEX_HOME", root.path())
        .env("TMPDIR", root.path())
        .env("DEMO_KEY", "fake")
        .envs(env)
        .current_dir(root.path())
        .args([
            "exec",
            "--skip-git-repo-check",
            "--json",
            "-c",
            "check_for_update_on_startup=false",
            "-c",
            "model_provider=\"fixture\"",
            "-c",
            "model=\"gpt-5.4\"",
            "-c",
            "model_providers.fixture.name=\"fixture\"",
            "-c",
            &format!(
                "model_providers.fixture.base_url=\"{}/v1\"",
                primary.endpoint
            ),
            "-c",
            "model_providers.fixture.wire_api=\"responses\"",
            "-c",
            "model_providers.fixture.env_key=\"DEMO_KEY\"",
            "-c",
            "model_providers.fixture.requires_openai_auth=false",
        ])
        .args(argv)
        .arg("PRIVATE_A")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    mock.join().unwrap();
}

#[test]
fn agy_nonsearch_preserves_primary_and_rejects_ambiguous_history() {
    let (primary, main) = fixture("primary");
    let (route, search) = fixture("lookup");
    let mut router = Router::start(
        Protocol::Gemini {
            main: Destination::new(&primary.endpoint, &primary.api_key, "primary").unwrap(),
        },
        &route,
        &Env::new(),
        None,
    )
    .unwrap();
    let local = agy::endpoint_hash(&router.url);
    let real = primary.endpoint_hash();
    router.identity = Some((local.clone(), real.clone()));
    assert_eq!(router.upstream_hash(&local), Some(real.as_str()));
    assert!(router.upstream_hash(&real).is_none());
    let mock = thread::spawn(move || {
        let (socket, headers, data) = receive(&main);
        assert!(headers.contains("Bearer fake-primary") && !headers.contains("fake-lookup"));
        assert!(data.to_string().contains("PRIVATE_A"));
        respond(socket, 200, "text/event-stream", "data: main-only\n\n");
    });
    let mut data = json!({"contents":[{"role":"user","parts":[{"text":"PRIVATE_A"}]},{"role":"user","parts":[{"text":"needle"}]}],"tools":[{"functionDeclarations":[{"name":"search_web"}]}]});
    let reply = send(
        &router,
        "/v1beta/models/primary:streamGenerateContent?alt=sse",
        &data,
        &router.token,
    );
    assert!(reply.contains("main-only"));
    mock.join().unwrap();
    data["tools"] = json!([{"googleSearch":{}}]);
    assert!(
        send(
            &router,
            "/v1beta/models/primary:generateContent",
            &data,
            &router.token
        )
        .starts_with("HTTP/1.1 400")
    );
    search.set_nonblocking(true).unwrap();
    assert!(search.accept().is_err());
    let host = router.url.trim_start_matches("http://").to_owned();
    drop(router);
    assert!(TcpStream::connect(host).is_err());
}

#[test]
#[ignore = "requires an explicitly authorized DeepSeek key; three billed web queries"]
fn live_deepseek_search_transports() {
    let (mut route,_)=fixture("deepseek-flash");
    route.endpoint=matou_native_core::provider_config::DEEPSEEK_SEARCH.into();
    route.api_key=std::env::var("MATOU_TEST_DEEPSEEK_KEY").unwrap();
    let q="Find the official Python downloads page at python.org using web search. Return one link.";
    for (protocol,path,body,expected) in [
        (Protocol::Gemini{main:Destination::new("http://127.0.0.1:1","unused","primary").unwrap()},"/v1beta/models/primary:generateContent",json!({"contents":[{"role":"user","parts":[{"text":q}]}],"tools":[{"googleSearch":{}}]}),"groundingChunks"),
        (Protocol::Codex,"/mcp",json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_web","arguments":{"query":q}}}),"Sources:"),
        (Protocol::Dsh,"/messages",json!({"model":"deepseek-flash","max_tokens":1024,"messages":[{"role":"user","content":[{"type":"text","text":q}]}],"thinking":{"type":"disabled"},"tools":[{"type":"web_search_20250305","name":"web_search","max_uses":1}]}),"web_search_tool_result"),
    ] {
        let router=Router::start(protocol,&route,&Env::new(),None).unwrap();
        let response=send_with_timeout(&router,path,&body,&router.token,55);
        assert!(response.contains(expected) && response.contains("python.org"),"Missing verified response for {path}: {}",response.lines().next().unwrap_or_default());
        eprintln!("{path}: verified {expected} and python.org");
    }
}

#[test]
#[ignore = "requires authorized MiniMax search access; four billable queries"]
fn live_minimax_search_transports() {
    let (mut route,_)=fixture("web-search");
    route.endpoint=SearchService::MiniMax.url().into();
    route.api_key=std::env::var("MATOU_TEST_MINIMAX_SEARCH_KEY").unwrap();
    let q="python.org downloads";
    let msg=json!({"model":"web-search","max_tokens":1024,"messages":[{"role":"user","content":[{"type":"text","text":q}]}],"thinking":{"type":"disabled"},"tools":[{"type":"web_search_20250305","name":"web_search","max_uses":1}]});
    for (protocol,path,body,expected) in [
        (Protocol::Gemini{main:Destination::new("http://127.0.0.1:1","unused","primary").unwrap()},"/v1beta/models/primary:generateContent",json!({"contents":[{"role":"user","parts":[{"text":q}]}],"tools":[{"googleSearch":{}}]}),"groundingChunks"),
        (Protocol::Codex,"/mcp",json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"search_web","arguments":{"query":q}}}),"\"isError\":false"),
        (Protocol::Dsh,"/messages",msg.clone(),"web_search_tool_result"),
    ] {
        let router=Router::start(protocol,&route,&Env::new(),None).unwrap();
        let response=send_with_timeout(&router,path,&body,&router.token,55);
        assert!(response.contains(expected) && response.contains("https://"),"Missing verified response for {path}");
        eprintln!("{path}: verified {expected} with sources");
    }
    let mut request=msg;
    request["stream"]=json!(true);
    let rt=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let reply=services::claude(SearchService::MiniMax,&route.api_key,&ProxyEnvironment::default(),&request).await;
        assert_eq!(reply.status(),StatusCode::OK);
        let raw=reply.into_body().collect().await.unwrap().to_bytes();
        let text=std::str::from_utf8(&raw).unwrap();
        assert!(text.contains("web_search_tool_result") && text.contains("https://") && text.contains("event: message_stop"));
    });
}

#[test]
fn subscription_search_translation_verifies_citations_for_all_protocols() {
    use super::protocols::{
        extract_gemini_citations, extract_responses_citations, gemini_search_answer,
        messages_search_answer, verified_gemini, verified_messages,
    };
    let responses = json!({
        "status": "completed",
        "error": null,
        "output": [
            {"type": "web_search_call", "status": "completed"},
            {"type": "message", "status": "completed", "role": "assistant", "content": [{
                "type": "output_text",
                "text": "Rust official site",
                "annotations": [
                    {"type": "url_citation", "title": "Rust", "url": "https://www.rust-lang.org/"}
                ]
            }]}
        ]
    });
    let (text, links) = extract_responses_citations(&responses).unwrap();
    assert_eq!(text, "Rust official site");
    assert_eq!(links, vec![("https://www.rust-lang.org/".into(), "Rust".into())]);
    let gemini = gemini_search_answer("rust official", text.clone(), links.clone());
    assert!(verified_gemini(&gemini));
    let (g_text, g_links) = extract_gemini_citations(&gemini).unwrap();
    assert_eq!((g_text, g_links), (text.clone(), links.clone()));
    let messages = messages_search_answer("rust official", text, links);
    assert!(verified_messages(&messages));
}
