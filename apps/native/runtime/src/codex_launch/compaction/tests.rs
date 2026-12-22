pub(crate) mod stock;
use super::*;
use matou_native_core::provider_config::AgentTarget;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::TcpStream,
};

fn fixture(model: &str, endpoint: String) -> AgentRoute {
    AgentRoute {
        thinking_switch: false,
        via_chat: false,
        upstream_protocol: None,
        target: AgentTarget {
            source: "codex".into(),
            provider_id: format!("test-{model}"),
            model: model.into(),
        },
        endpoint,
        api_key: format!("fixture-{model}"),
        capacity: 100_000,
        compaction: None,
        effort: Some("low".into()),
        context_window: None,
    }
}

fn upstream() -> (AgentRoute, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let route = fixture(
        "primary",
        format!("http://{}/api/v1/", listener.local_addr().unwrap()),
    );
    (route, listener)
}

pub(crate) fn send(router: &Router, key: &str, metadata: &str, model: &str) -> String {
    let addr = router
        .base_url
        .strip_prefix("http://")
        .unwrap()
        .strip_suffix("/v1")
        .unwrap();
    let mut socket = TcpStream::connect(addr).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let body = json!({"model":model,"input":"request_kind=compaction","reasoning":{"effort":"high"},"stream":true});
    let request = format!(
        "POST /v1/responses HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {key}\r\nCookie: private\r\nX-Api-Key: private\r\n{metadata}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.to_string().len()
    );
    socket.write_all(request.as_bytes()).unwrap();
    let mut result = String::new();
    match socket.read_to_string(&mut result) {
        Ok(_) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::ConnectionReset && result.is_empty() => {}
        Err(error) => panic!("unexpected socket read error: {error:?}"),
    }
    result
}

pub(crate) fn exchange(
    listener: &TcpListener,
    status: &str,
) -> thread::JoinHandle<(String, Value)> {
    exchange_body(
        listener,
        status,
        "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"summary\"}]}}\n\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_api\",\"status\":\"completed\"}}\n\ndata: [DONE]\n\n",
    )
}

pub(crate) fn exchange_body(
    listener: &TcpListener,
    status: &str,
    data: &'static str,
) -> thread::JoinHandle<(String, Value)> {
    let listener = listener.try_clone().unwrap();
    let status = status.to_owned();
    thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut bytes = Vec::new();
        while !bytes.ends_with(b"\r\n\r\n") {
            let mut b = [0];
            socket.read_exact(&mut b).unwrap();
            bytes.push(b[0]);
        }
        let headers = String::from_utf8(bytes).unwrap().to_ascii_lowercase();
        let size = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut body = vec![0; size];
        socket.read_exact(&mut body).unwrap();
        write!(socket,"HTTP/1.1 {status}\r\nLocation: /other\r\nSet-Cookie: private\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n{data}",data.len()).unwrap();
        (headers, serde_json::from_slice(&body).unwrap())
    })
}

pub(crate) const COMPACT: &str = "x-codex-turn-metadata: {\"request_kind\":\"compaction\"}\r\n";

#[test]
fn native_opencode_responses_uses_a_private_router_even_without_a_compactor() {
    use std::ffi::OsStr;
    let mut route = fixture("primary", "https://opencode.ai/inference/go/v1".into());
    let mut args = Vec::new();
    let mut env = BTreeMap::new();
    let router = crate::codex_launch::managed_provider(&route, &mut args, &mut env)
        .unwrap()
        .expect("the native CLI cannot supply the session header");
    assert!(args.iter().any(|arg| arg.contains(&router.base_url)));
    assert!(
        args.iter()
            .any(|arg| arg.ends_with(".wire_api=\"responses\""))
    );
    assert!(!args.join(" ").contains("opencode.ai"));
    assert_eq!(
        env[OsStr::new("MATOU_CODEX_ROUTE_KEY")],
        OsStr::new(&router.token)
    );
    assert_ne!(router.token, route.api_key);
    assert!(router._bridges.is_empty());
    route.endpoint = "https://notopencode.ai/v1".into();
    assert!(
        Router::start(&route, &Default::default())
            .unwrap()
            .is_none()
    );
}

#[test]
fn opencode_header_follows_the_selected_responses_receiver() {
    let open = "https://api.opencode.ai/inference/go/v1";
    let other = "https://notopencode.ai/v1";
    for (primary, summary) in [(open, None), (open, Some(other)), (other, Some(open))] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut route = fixture("primary", primary.into());
        route.compaction = summary.map(|url| Box::new(fixture("summary", url.into())));
        let router = Router::start_with_proxy(
            &route,
            ProxyEnvironment::loopback(listener.local_addr().unwrap()),
            None,
        )
        .unwrap()
        .unwrap();
        let mut session = None;
        for (metadata, endpoint) in [
            ("", primary),
            (COMPACT, summary.unwrap_or(primary)),
            ("", primary),
        ] {
            let server = exchange(&listener, "200 OK");
            let incoming = format!("{metadata}x-opencode-session: child-controlled\r\n");
            let reply = send(&router, &router.token, &incoming, "primary");
            assert!(reply.contains("[DONE]"), "{reply}");
            let (headers, _) = server.join().unwrap();
            assert!(!headers.contains("child-controlled"));
            let mut ids = headers
                .lines()
                .filter_map(|line| line.strip_prefix("x-opencode-session: "));
            if endpoint == open {
                assert!(headers.starts_with("post /inference/go/v1/responses "));
                let id =
                    uuid::Uuid::parse_str(ids.next().expect("missing session header")).unwrap();
                assert_eq!(id.get_version_num(), 4);
                assert_eq!(id, *session.get_or_insert(id));
            }
            assert!(ids.next().is_none());
        }
    }
}

#[test]
fn only_native_compaction_uses_secondary_and_no_redirect_or_fallback() {
    let (mut route, main) = upstream();
    let (summary, secondary) = upstream();
    route.compaction = Some(Box::new(fixture("summary", summary.endpoint)));
    let router = Router::start(&route, &Default::default()).unwrap().unwrap();
    let other = Router::start(&route, &Default::default()).unwrap().unwrap();
    assert!(send(&router, &other.token, COMPACT, "primary").contains("403 Forbidden"));
    for (metadata, model) in [
        (COMPACT, "wrong"),
        (&COMPACT.repeat(2), "primary"),
        ("x-codex-turn-metadata: broken\r\n", "primary"),
    ] {
        assert!(send(&router, &router.token, metadata, model).contains("400 Bad Request"));
    }
    for (metadata, source, compact) in [
        ("", "primary", false),
        (
            "x-codex-turn-metadata: {\"request_kind\":\"title\"}\r\n",
            "title-helper",
            false,
        ),
        (COMPACT, "primary", true),
    ] {
        let worker = exchange(if compact { &secondary } else { &main }, "200 OK");
        let reply = send(&router, &router.token, metadata, source);
        assert!(reply.contains("data: [DONE]"));
        assert!(!reply.contains("private"));
        let (headers, body) = worker.join().unwrap();
        let model = if compact { "summary" } else { "primary" };
        assert!(headers.starts_with("post /api/v1/responses http/1.1"));
        assert!(headers.contains(&format!("authorization: bearer fixture-{model}\r\n")));
        assert!(!headers.contains("private") && !headers.contains(&router.token));
        assert_eq!(body["model"], model);
        assert_eq!(
            body["reasoning"]["effort"],
            if compact { "low" } else { "high" }
        );
        assert_eq!(body["input"], "request_kind=compaction");
    }
    for status in ["307 Temporary Redirect", "503 Unavailable"] {
        let worker = exchange(&secondary, status);
        let reply = send(&router, &router.token, COMPACT, "primary");
        assert!(reply.starts_with("HTTP/1.1 5"));
        assert!(!reply.contains("/other") && !reply.contains("[DONE]"));
        worker.join().unwrap();
    }
    for listener in [main, secondary] {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    let address = router.base_url.parse::<Uri>().unwrap();
    drop(router);
    assert!(TcpStream::connect(address.authority().unwrap().as_str()).is_err());
}

#[test]
fn automatic_and_manual_share_the_route_without_inheriting_primary_effort() {
    let (mut route, _) = upstream();
    let (mut summary, secondary) = upstream();
    summary.target.model = "summary".into();
    summary.effort = None;
    route.compaction = Some(Box::new(summary));
    let router = Router::start(&route, &Default::default()).unwrap().unwrap();
    for trigger in ["manual", "automatic"] {
        let metadata = format!(
            "x-codex-turn-metadata: {{\"request_kind\":\"compaction\",\"trigger\":\"{trigger}\"}}\r\n"
        );
        let worker = exchange(&secondary, "200 OK");
        let reply = send(&router, &router.token, &metadata, "primary");
        assert!(reply.contains("data: [DONE]"));
        let (_, body) = worker.join().unwrap();
        assert_eq!(body["model"], "summary");
        assert!(body.get("reasoning").is_none());
    }
}

#[test]
fn disabled_is_native_and_both_destinations_must_be_third_party() {
    let (mut route, _) = upstream();
    assert!(
        Router::start(&route, &Default::default())
            .unwrap()
            .is_none()
    );
    for invalid in [
        "https://api.openai.com/v1",
        "https://chatgpt.com./backend-api",
        "http://example.invalid",
        "https://u:p@example.invalid/",
        "https://example.invalid/?k=v",
    ] {
        route.compaction = Some(Box::new(fixture("summary", invalid.into())));
        assert!(Router::start(&route, &Default::default()).is_err());
        let mut main = fixture("main", invalid.into());
        main.compaction = Some(Box::new(fixture("summary", route.endpoint.clone())));
        assert!(Router::start(&main, &Default::default()).is_err());
    }
}

#[test]
fn launch_keeps_original_identity_and_only_exports_a_run_token() {
    use crate::codex_launch::managed_provider;
    use std::ffi::OsStr;
    let mut route = fixture("primary", "https://primary.invalid/v1".into());
    let name = format!("model_provider=\"matou_{}\"", &route.endpoint_hash()[..16]);
    let mut argv = vec![];
    let mut env = BTreeMap::new();
    assert!(
        managed_provider(&route, &mut argv, &mut env)
            .unwrap()
            .is_none()
    );
    assert!(argv.contains(&name));
    assert!(
        argv.iter()
            .any(|arg| arg.contains("https://primary.invalid/v1"))
    );
    assert_eq!(env[OsStr::new("MATOU_CODEX_ROUTE_KEY")], "fixture-primary");
    let mut summary = fixture("summary", "https://summary.invalid/v1".into());
    summary.effort = None;
    route.compaction = Some(Box::new(summary));
    let binding = route.binding();
    argv.clear();
    env.insert("OPENAI_API_KEY".into(), "private".into());
    env.insert("NO_PROXY".into(), "example.invalid".into());
    let router = managed_provider(&route, &mut argv, &mut env)
        .unwrap()
        .unwrap();
    assert_eq!(route.binding(), binding);
    assert!(argv.contains(&name));
    assert!(argv.iter().any(|arg| arg.contains(&router.base_url)));
    assert!(
        argv.iter()
            .any(|arg| arg.ends_with(".capabilities.remote_compaction=\"unsupported\""))
    );
    assert!(!argv.iter().any(|arg| arg.contains(&router.token)
        || arg.contains(".invalid")
        || arg.contains("fixture-")));
    assert_eq!(
        env[OsStr::new("MATOU_CODEX_ROUTE_KEY")],
        OsStr::new(&router.token)
    );
    assert_eq!(env[OsStr::new("NO_PROXY")], "example.invalid,127.0.0.1");
    assert!(
        !env.values()
            .any(|value| value.to_string_lossy().contains("fixture-") || value == "private")
    );
}

#[test]
fn empty_or_incomplete_summary_never_reaches_the_cli_as_success() {
    let (mut route, _main) = upstream();
    let (summary, secondary) = upstream();
    route.compaction = Some(Box::new(fixture("summary", summary.endpoint)));
    let router = Router::start(&route, &Default::default()).unwrap().unwrap();
    for data in [
        "data: [DONE]\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n",
    ] {
        let worker = exchange_body(&secondary, "200 OK", data);
        let reply = send(&router, &router.token, COMPACT, "primary");
        worker.join().unwrap();
        assert!(reply.starts_with("HTTP/1.1 502"));
    }
}

#[test]
fn chat_only_codex_uses_temporary_local_credentials_and_never_passes_a_chat_url() {
    let mut route = fixture("example-model", "https://demo.invalid/v1".into());
    route.via_chat = true;
    let mut args = vec![];
    let mut env = BTreeMap::new();
    let local = crate::codex_launch::managed_provider(&route, &mut args, &mut env).unwrap();
    assert!(local.is_some());
    assert!(!args.join(" ").contains("demo.invalid"));
    assert!(args.contains(&"web_search=\"disabled\"".into()));
    assert!(!env.values().any(|v| v == "fixture-example-model"));
    assert_eq!(route.binding()["agentEndpointHash"], route.endpoint_hash());
}

#[test]
fn codex_subscription_never_uses_an_api_endpoint_or_unbound_engine() {
    let (mut route, _) = upstream();
    route.target.source = "codex-subscription".into();
    assert!(Router::start(&route, &Default::default()).is_err());
    route.endpoint = "matou-subscription://codex/invalid".into();
    route.api_key.clear();
    assert!(Router::start(&route, &Default::default()).is_err());
    let (mut main, _) = upstream();
    main.compaction = Some(Box::new(route));
    assert!(Router::start(&main, &Default::default()).is_err());
}
