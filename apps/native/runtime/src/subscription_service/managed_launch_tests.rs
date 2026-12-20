//! Run the production transport and status checks with a local router and fake CLI.
use super::*;
use crate::{
    antigravity_launch as agy, codex_launch::compaction::SubscriptionAccess, dsh_bridges::Bridges,
    dsh_launch, host::agent_switch,
};
use matou_native_core::provider_config::AgentTarget;
use std::ffi::OsStr;

fn exchange(base: &str, key: &str, path: &str, body: Option<&Value>) -> Result<String> {
    let host = base
        .strip_prefix("http://127.0.0.1:")
        .context("Expected loopback")?;
    let host = format!("127.0.0.1:{host}");
    let mut socket = TcpStream::connect(&host)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let method = if body.is_some() { "POST" } else { "GET" };
    let body = body.map(Value::to_string).unwrap_or_default();
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {key}\r\nCookie: child-private\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut response = String::new();
    socket.read_to_string(&mut response)?;
    assert!(!response.contains("matou-chatgpt/") && !response.contains("matou-antigravity/"));
    Ok(response)
}

#[test]
fn chatgpt_on_agy_and_dsh_launch_resume_and_switch_back() -> Result<()> {
    exercise(
        SubscriptionProvider::ChatGpt,
        "codex-subscription",
        "gpt-6-astra",
    )
}
#[test]
fn antigravity_on_agy_and_dsh_launch_resume_and_switch_back() -> Result<()> {
    exercise(
        SubscriptionProvider::Antigravity,
        "antigravity-subscription",
        "gemini-flash",
    )
}

fn exercise(kind: SubscriptionProvider, source: &str, model: &str) -> Result<()> {
    let fixture = Fixture::new("", LOGIN_TIMEOUT)?;
    let service = &fixture.service;
    let store = &service.store;
    let root = fixture.root.path();
    if kind == SubscriptionProvider::Antigravity {
        store.confirm_antigravity_risk()?;
    }
    service.begin_settings(1)?;
    let view = fixture.authorize(1, kind, "first")?;
    let saved = service.commit_draft(
        1,
        &view.attempt_id,
        &input(&view),
        false,
        &mut preferences()?,
        1,
    )?;
    let access = SubscriptionAccess {
        service: service.clone(),
        blocked: Arc::default(),
    };
    let target: AgentTarget =
        serde_json::from_value(json!({"source":source,"providerId":saved["id"],"model":model}))?;
    let api = store.upsert(&json!({"cli":"codex","name":"Chat","endpoint":"http://127.0.0.1:1/v1","apiKey":"fake-upstream","model":"other",
        "agentCatalogs":{"dsh":{"protocol":"openai-completions","models":[{"id":"other","contextWindow":256000}]}}}))?;
    let other = AgentTarget {
        source: "codex".into(),
        provider_id: api["id"].as_str().unwrap().into(),
        model: "other".into(),
    };
    let cli = root.join("test-cli");
    fs::write(
        &cli,
        r#"#!/bin/sh
case "$3" in
  --version) echo '1.6.1';;
  login) if [ -n "$AGY_LLM_GATEWAY_URL" ]; then
    echo "Signed in via Enterprise LLM Gateway ($AGY_LLM_GATEWAY_URL)."
  else echo 'Signed in as fixture (Google OAuth).'; fi;;
  *) exit 1;;
esac
"#,
    )?;
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
    let env = BTreeMap::from([
        ("HOME".into(), root.into()),
        ("AGY_BIN".into(), cli.clone().into()),
        ("DSH_BIN".into(), cli.into()),
    ]);
    let key = &service.manager.current_connection().unwrap().client_key;
    let check = |text: String| {
        for secret in [
            key.as_str(),
            "matou-antigravity/",
            "matou-chatgpt/",
            "matou-subscription://",
        ] {
            assert!(!text.contains(secret), "Private router identity exposed");
        }
    };
    for agent in ["antigravity", "dsh"] {
        store.edit_agent_allocation(agent,false,store.snapshot()?["revision"].as_u64().unwrap(),
            Some(&json!({"rows":[{"target":target,"effort":"high"},{"target":other}],"defaultIndex":0})))?;
        let initial = store.agent_launch(agent, None)?.unwrap();
        let metadata = initial.binding();
        let menu = store.agent_model_menu(agent, &metadata)?;
        check(menu.to_string());
        assert!(
            menu["groups"]
                .as_array()
                .unwrap()
                .iter()
                .any(|g| g["source"] == source && g["endpoint"] == "")
        );
        let revision = menu["revision"].as_u64().unwrap();
        let (before, api) = store.switch_routes(agent, revision, &target, &other)?;
        let (_, back) = store.switch_routes(agent, revision, &other, &target)?;
        assert_eq!(before.endpoint_hash(), back.endpoint_hash());
        let mut restored = metadata.clone();
        agent_switch::apply_main(&mut restored, &api.binding());
        assert_eq!(
            store.agent_launch(agent, Some(&restored))?.unwrap().target,
            other
        );
        agent_switch::apply_main(&mut restored, &metadata);
        let resumed = store.agent_launch(agent, Some(&restored))?.unwrap();
        assert_eq!(resumed.target, target);
        let mut last = String::new();
        for (index, route) in [initial, resumed].into_iter().enumerate() {
            let mut meta = route.binding();
            if agent == "antigravity" {
                let mode = if index == 0 {
                    agy::LaunchMode::Fresh
                } else {
                    agy::LaunchMode::Resume("same-thread".into())
                };
                let windows = store.agy_catalog_for(root, &target, true)?;
                let mut plan = agy::prepare_with_access(
                    agy::LaunchInput {
                        cwd: root,
                        settings_path: None,
                        model: None,
                        permission: agy::PermissionMode::Default,
                        mode,
                        inherited_environment: env.clone(),
                        run_environment: Default::default(),
                    },
                    Some(route),
                    Some(access.clone()),
                )?;
                plan.use_shared_models(root, &windows, &meta)?;
                assert!(plan.verify_source);
                check(format!(
                    "{:?}{:?}{}",
                    plan.argv, plan.environment, plan.preferences
                ));
                let get = |k: &str| plan.environment[OsStr::new(k)].to_str().unwrap();
                assert_eq!(get("AGY_LLM_GATEWAY_WIRE_PROTOCOL"), "genai");
                let url = get("AGY_LLM_GATEWAY_URL");
                let token = get("AGY_LLM_GATEWAY_API_KEY");
                assert_ne!(last, token);
                assert!(exchange(url, &last, "/v1beta/models", None)?.starts_with("HTTP/1.1 403"));
                last = token.into();
                let models = exchange(url, token, "/v1beta/models", None)?;
                assert!(models.contains(&format!("models/{model}")));
                let request = json!({"contents":[],"tools":[{"functionDeclarations":[{"name":"lookup","parameters":{"type":"OBJECT","minProperties":"1"}}]}]});
                for op in ["generateContent", "streamGenerateContent"] {
                    let response = exchange(
                        url,
                        token,
                        &format!("/v1beta/models/{model}:{op}"),
                        Some(&request),
                    )?;
                    assert!(response.contains("gemini-answer"));
                }
                if index == 1 {
                    let mode = agy::LaunchMode::Resume("same-thread".into());
                    let mut official =
                        json!({"agentOfficial":{"model":"native-flash","contextWindow":256000}});
                    let local = agy::official_target("native-flash");
                    let native = agent_switch::route_for_launch(
                        store,
                        &meta,
                        &mode,
                        Some((local, agy::endpoint_hash(agy::OFFICIAL), official.clone())),
                        false,
                    )?
                    .unwrap();
                    agent_switch::apply_main(&mut official, &native.binding());
                    let mut google = agy::prepare_with_access(
                        agy::LaunchInput {
                            cwd: root,
                            settings_path: None,
                            model: None,
                            permission: agy::PermissionMode::Default,
                            mode: mode.clone(),
                            inherited_environment: plan.environment.clone(),
                            run_environment: Default::default(),
                        },
                        Some(native),
                        None,
                    )?;
                    google.use_shared_models(root, &windows, &official)?;
                    assert!(agy::env_value(&google.environment, "AGY_LLM_GATEWAY_URL").is_none());
                    let to_api = agent_switch::route_for_launch(
                        store,
                        &official,
                        &mode,
                        Some((other.clone(), api.endpoint_hash(), api.binding())),
                        false,
                    )?
                    .unwrap();
                    assert!(to_api.needs_adapter());
                    let to_sub = agent_switch::route_for_launch(
                        store,
                        &to_api.binding(),
                        &mode,
                        Some((target.clone(), back.endpoint_hash(), meta.clone())),
                        false,
                    )?
                    .unwrap();
                    assert_eq!(to_sub.target, target);
                }
            } else {
                let mut dsh = dsh_launch::prepare(dsh_launch::DshLaunchInput {
                    cwd: root,
                    patch_path: None,
                    resume_session_id: (index > 0).then_some("same-thread"),
                    inherited_environment: env.clone(),
                    run_environment: Default::default(),
                })?;
                let bridges = Bridges::prepare(Some(&route), &dsh.environment, Some(&access))?;
                let patch = bridges.apply(
                    &route,
                    "- id: llm-pi-ai\n- id: agent-default-model\n",
                    &mut dsh.environment,
                    &mut meta,
                    &mut vec![],
                    &[],
                )?;
                check(format!("{patch}{meta}{:?}{:?}", dsh.environment, dsh.argv));
                let token = dsh.environment[OsStr::new("MATOU_DSH_ROUTE_KEY")]
                    .to_str()
                    .unwrap();
                assert_ne!(last, token);
                last = token.into();
                let providers: Value = serde_json::from_str(
                    patch
                        .lines()
                        .find_map(|line| line.strip_prefix("    providers: "))
                        .unwrap(),
                )?;
                let provider = format!("matou-{}", &route.endpoint_hash()[..16]);
                let url = providers[&provider]["baseURL"]
                    .as_str()
                    .unwrap()
                    .strip_suffix("/v1")
                    .unwrap();
                for stream in [true, false] {
                    let data = json!({"model":model,"messages":[{"role":"user","content":"test"}],"stream":stream});
                    let response = exchange(url, token, "/v1/chat/completions", Some(&data))?;
                    assert!(response.contains("chat-answer"));
                }
                // Exercise Codex Responses via Chat as a compatibility path independently
                // of the production router's direct Responses implementation.
                let mut chat = store.resolve_agent("codex", &other)?;
                chat.endpoint = format!("{url}/v1");
                chat.api_key = token.into();
                chat.target.model = model.into();
                let adapter =
                    crate::chat_adapter::ChatAdapter::start("codex", &chat, &dsh.environment)?;
                let response = exchange(
                    &adapter.base_url,
                    &adapter.token,
                    "/v1/responses",
                    Some(&json!({"model":model,"input":"test","stream":false})),
                )?;
                assert!(response.contains("chat-answer"));
            }
        }
    }
    let events = fs::read_to_string(root.join("model-router/fixture-events.jsonl"))?;
    assert!(events.contains("gemini-request") && events.contains("chat-request"));
    assert!(!events.contains("wrong-inference-bearer"));
    Ok(())
}

#[test]
fn managed_subscriptions_power_web_search_compaction_and_custom_window_across_agents() -> Result<()> {
    for (kind, source, model, expected_answer, expected_url) in [
        (
            SubscriptionProvider::ChatGpt,
            "codex-subscription",
            "gpt-6-astra",
            "chatgpt_search_answer",
            "https://example.invalid/chatgpt-search",
        ),
        (
            SubscriptionProvider::Antigravity,
            "antigravity-subscription",
            "gemini-flash",
            "agy_search_answer",
            "https://example.invalid/agy-search",
        ),
    ] {
        let fixture = Fixture::new("", LOGIN_TIMEOUT)?;
        let service = &fixture.service;
        let store = &service.store;
        let root = fixture.root.path();
        if kind == SubscriptionProvider::Antigravity {
            store.confirm_antigravity_risk()?;
        }
        service.begin_settings(1)?;
        let view = fixture.authorize(1, kind, "first")?;
        let saved = service.commit_draft(
            1,
            &view.attempt_id,
            &input(&view),
            false,
            &mut preferences()?,
            1,
        )?;
        let access = SubscriptionAccess {
            service: service.clone(),
            blocked: Arc::default(),
        };
        let target: AgentTarget = serde_json::from_value(
            json!({"source": source, "providerId": saved["id"], "model": model}),
        )?;
        let key = service.manager.current_connection().unwrap().client_key;

        // 1. ManagedBridge /v1beta/models honors route.context_window override.
        let mut sized = store.resolve_agent("antigravity", &target)?;
        sized.context_window = Some(128_000);
        let bridge = crate::managed_bridge::ManagedBridge::start("antigravity", &sized, access.clone())?;
        let models_reply = exchange(&bridge.base_url, &bridge.token, "/v1beta/models", None)?;
        assert!(models_reply.contains("\"inputTokenLimit\":128000"), "{models_reply}");
        assert!(!models_reply.contains(&key));
        drop(bridge);

        // 2. Managed subscription web search works for Antigravity, Codex, and DSH.
        let mut agy_plan_route = store.resolve_agent("antigravity", &target)?;
        agy_plan_route.effort = Some("high".into());
        let rev = store.snapshot()?["revision"].as_u64().unwrap();
        store.edit_agent_allocation(
            "antigravity",
            false,
            rev,
            Some(&json!({"defaultIndex": 0, "rows": [{"target": target}], "webSearch": target, "webSearchEffort": "high"})),
        )?;
        let search_route = store.agent_search("antigravity", None)?.unwrap();
        let cli = root.join("test-cli");
        fs::write(&cli, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700))?;
        let env = BTreeMap::from([("HOME".into(), root.into()), ("AGY_BIN".into(), cli.into())]);
        let mut agy_plan = agy::prepare_with_access(
            agy::LaunchInput {
                cwd: root,
                settings_path: None,
                model: None,
                permission: agy::PermissionMode::Default,
                mode: agy::LaunchMode::Fresh,
                inherited_environment: env.clone(),
                run_environment: Default::default(),
            },
            Some(agy_plan_route),
            Some(access.clone()),
        )?;
        crate::agent_search::antigravity_with_access(&search_route, &mut agy_plan, Some(access.clone()))?;
        let agy_url = agy_plan.environment[OsStr::new("AGY_LLM_GATEWAY_URL")].to_str().unwrap().to_owned();
        let agy_tok = agy_plan.environment[OsStr::new("AGY_LLM_GATEWAY_API_KEY")].to_str().unwrap().to_owned();
        let agy_res = exchange(
            &agy_url,
            &agy_tok,
            &format!("/v1beta/models/{model}:generateContent"),
            Some(&json!({"contents": [{"role": "user", "parts": [{"text": "rust lang"}]}], "tools": [{"googleSearch": {}}]})),
        )?;
        assert!(
            agy_res.starts_with("HTTP/1.1 200")
                && agy_res.contains(expected_answer)
                && agy_res.contains(expected_url)
                && !agy_res.contains(&key),
            "agy search failed for {source}: {agy_res}"
        );

        // Codex MCP search
        let rev = store.snapshot()?["revision"].as_u64().unwrap();
        store.edit_agent_allocation(
            "codex",
            false,
            rev,
            Some(&json!({"defaultIndex": 0, "rows": [{"target": target}], "webSearch": target, "webSearchEffort": "high"})),
        )?;
        let codex_search = store.agent_search("codex", None)?.unwrap();
        let mut argv = Vec::new();
        let mut codex_env = env.clone();
        let mut codex_meta = json!({});
        let codex_router = crate::agent_search::codex_with_access(
            &codex_search,
            &mut codex_meta,
            &mut argv,
            &mut codex_env,
            Some(access.clone()),
        )?;
        let mcp_url = argv
            .iter()
            .find_map(|arg| arg.split_once(".url=\"").map(|(_, rest)| rest.trim_end_matches("/mcp\"")))
            .unwrap()
            .to_owned();
        let mcp_tok = codex_router.token();
        let mcp_res = exchange(
            &mcp_url,
            &mcp_tok,
            "/mcp",
            Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "search_web", "arguments": {"query": "rust lang"}}})),
        )?;
        assert!(
            mcp_res.starts_with("HTTP/1.1 200")
                && mcp_res.contains("\"isError\":false")
                && mcp_res.contains(expected_answer)
                && mcp_res.contains(expected_url)
                && !mcp_res.contains(&key),
            "codex search failed for {source}: {mcp_res}"
        );

        // DSH Messages search
        let rev = store.snapshot()?["revision"].as_u64().unwrap();
        store.edit_agent_allocation(
            "dsh",
            false,
            rev,
            Some(&json!({"defaultIndex": 0, "rows": [{"target": target}], "webSearch": target})),
        )?;
        let dsh_search = store.agent_search("dsh", None)?.unwrap();
        let dsh_dump = "- id: web\n  name: '@deepseek-ai/dsh-web'\n  config:\n    searchProvider: deepseek-official\n    fetchProvider: http\n- id: web-search-deepseek\n  name: '@deepseek-ai/dsh-web-search-deepseek'\n  config:\n    apiKeyEnv: DEEPSEEK_API_KEY\n";
        let dsh_router = crate::agent_search::start_dsh(&dsh_search, dsh_dump, &env, Some(access.clone()))?;
        let mut dsh_patch = String::new();
        let mut dsh_meta = json!({});
        let mut dsh_env = env.clone();
        crate::agent_search::apply_dsh(&dsh_search, &dsh_router, &mut dsh_meta, &mut dsh_patch, &mut dsh_env);
        let dsh_url = dsh_patch
            .lines()
            .find_map(|line| line.strip_prefix("  config: "))
            .map(|raw| serde_json::from_str::<Value>(raw).unwrap()["baseURL"].as_str().unwrap().to_owned())
            .unwrap();
        let dsh_res = exchange(
            &dsh_url,
            &dsh_router.token(),
            "/messages",
            Some(&json!({
                "model": model,
                "max_tokens": 1024,
                "messages": [{"role": "user", "content": [{"type": "text", "text": "rust lang"}]}],
                "thinking": {"type": "disabled"},
                "tools": [{"type": "web_search_20250305", "name": "web_search", "max_uses": 1}]
            })),
        )?;
        assert!(
            dsh_res.starts_with("HTTP/1.1 200")
                && dsh_res.contains("web_search_tool_result")
                && dsh_res.contains(expected_answer)
                && dsh_res.contains(expected_url)
                && !dsh_res.contains(&key),
            "dsh search failed for {source}: {dsh_res}"
        );

        // 3. Codex compaction with managed subscription summary sanitizes SSE and validates checkpoint.
        let mut primary = store.resolve_agent("codex", &target)?;
        primary.compaction = Some(Box::new(store.resolve_agent("codex", &target)?));
        let compact_router = crate::codex_launch::compaction::Router::start_with_access(
            &primary,
            &env,
            Some(&access),
        )?
        .unwrap();
        let host = compact_router
            .base_url
            .strip_prefix("http://")
            .unwrap()
            .strip_suffix("/v1")
            .unwrap();
        let mut socket = TcpStream::connect(host)?;
        socket.set_read_timeout(Some(Duration::from_secs(5)))?;
        let body = json!({"model": model, "input": "summarize", "stream": true}).to_string();
        write!(
            socket,
            "POST /v1/responses HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {}\r\nx-codex-turn-metadata: {{\"request_kind\":\"compaction\"}}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            compact_router.token,
            body.len()
        )?;
        let mut compact_res = String::new();
        socket.read_to_string(&mut compact_res)?;
        assert!(
            compact_res.starts_with("HTTP/1.1 200")
                && compact_res.contains("subscription_answer")
                && !compact_res.contains("matou-chatgpt/")
                && !compact_res.contains("matou-antigravity/")
                && !compact_res.contains(&key),
            "codex subscription compaction failed for {source}: {compact_res}"
        );
    }
    Ok(())
}
