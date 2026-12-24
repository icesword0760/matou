use std::{collections::HashSet, time::Duration};

use http_body_util::{BodyExt, Empty};
use hyper::{Request, StatusCode, body::Bytes};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use matou_native_core::provider_config::ProviderConfigStore;
use serde_json::{Value, json};
use url::Url;

const BODY_LIMIT: usize = 512_000;
const FETCH_DEADLINE: Duration = Duration::from_secs(10);
const ENRICH_DEADLINE: Duration = Duration::from_secs(3);

pub(super) fn fetch(store: &ProviderConfigStore, input: &Value) -> Value {
    fetch_models(store, input, FETCH_DEADLINE).unwrap_or_else(|error| json!({ "error": error }))
}

fn fetch_models(
    store: &ProviderConfigStore,
    input: &Value,
    budget: Duration,
) -> Result<Value, &'static str> {
    let cli = input["cli"].as_str().ok_or("invalid")?;
    if !matches!(cli, "claude-code" | "codex" | "antigravity" | "dsh") {
        return Err("invalid");
    }
    let endpoint = input["endpoint"].as_str().ok_or("invalid")?.trim();
    let urls = models_urls(endpoint)?;
    let key = store
        .model_discovery_key(
            cli,
            input["providerId"]
                .as_str()
                .or_else(|| input["id"].as_str()),
            endpoint,
            input["apiKey"].as_str().unwrap_or_default().trim(),
        )
        .map_err(|_| "network")?
        .filter(|key| !key.is_empty() && key.bytes().all(|byte| (0x21..=0x7e).contains(&byte)))
        .ok_or("key-required")?;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "network")?;
    runtime.block_on(async { discover_protocols(endpoint, &urls, cli, &key, budget).await })
}

fn models_urls(endpoint: &str) -> Result<Vec<Url>, &'static str> {
    let mut url = Url::parse(endpoint).map_err(|_| "invalid")?;
    if !(url.scheme() == "https"
        || url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "[::1]")))
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("invalid");
    }
    match (url.host_str(), url.path().trim_end_matches('/')) {
        (Some("opencode.ai"), "/inference/go/anthropic") => {
            url.set_path("/inference/go/v1/models");
        }
        (Some("api.minimax.cn" | "api.minimax.io" | "api.minimaxi.com"), "/anthropic") => {
            url.set_path("/anthropic/v1/models");
        }
        (Some("api.moonshot.cn" | "api.moonshot.ai"), "/anthropic") => {
            url.set_path("/v1/models");
        }
        (Some("open.bigmodel.cn"), "/api/anthropic") => {
            let mut fallback = url.clone();
            fallback.set_path("/api/paas/v4/models");
            url.set_path("/api/anthropic/v1/models");
            return Ok(vec![url, fallback]);
        }
        (Some("api.deepseek.com"), "/anthropic") => {
            url.set_path("/models");
        }
        _ => {
            let path = url.path().strip_suffix('/').unwrap_or(url.path());
            url.set_path(&format!("{path}/models"));
        }
    }
    Ok(vec![url])
}

async fn discover_candidates(urls: &[Url], cli: &str, key: &str) -> Result<Value, &'static str> {
    for url in urls {
        let mut request = Request::get(url.as_str())
            .header("accept", "application/json")
            .header("authorization", format!("Bearer {key}"));
        if cli == "claude-code" {
            request = request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        }
        if cli == "antigravity" {
            request = request.header("x-goog-api-key", key);
        }
        let request = request.body(Empty::<Bytes>::new()).map_err(|_| "invalid")?;
        match discover(request).await {
            Err("unsupported") => continue,
            Ok(data) if data.to_string().contains(key) && key.len() >= 8 => return Err("unsupported"),
            result => return result,
        }
    }
    Err("unsupported")
}

/// Probe only fixed sibling paths on the configured origin. Redirects remain disabled.
fn protocol_candidates(
    endpoint: &str,
) -> Result<Vec<(Url, &'static str, &'static str)>, &'static str> {
    let original = models_urls(endpoint)?;
    let mut base = Url::parse(endpoint).map_err(|_| "invalid")?;
    let path = base.path().trim_end_matches('/');
    let root = path
        .strip_suffix("/anthropic")
        .or_else(|| path.strip_suffix("/v1beta"))
        .or_else(|| path.strip_suffix("/v1"))
        .unwrap_or(path)
        .to_owned();
    let mut candidates = vec![];
    for (suffix, agent, protocol) in [
        ("/v1/models", "dsh", "openai-completions"),
        ("/anthropic/v1/models", "claude-code", "anthropic-messages"),
        ("/v1beta/models", "antigravity", "gemini"),
    ] {
        base.set_path(&format!("{root}{suffix}"));
        candidates.push((base.clone(), agent, protocol));
    }
    if endpoint.trim_end_matches('/').ends_with("/anthropic") {
        for mut url in original {
            // Known providers may publish their catalog at a Chat sibling.
            if url.path().contains("/anthropic/") {
                let entry = (url.clone(), "claude-code", "anthropic-messages");
                if !candidates.contains(&entry) {
                    candidates.push(entry);
                }
            }
            url.set_path(&format!("{root}/anthropic/models"));
            let entry = (url, "claude-code", "anthropic-messages");
            if !candidates.contains(&entry) {
                candidates.push(entry);
            }
        }
    }
    Ok(candidates)
}

async fn discover_protocols(
    endpoint: &str,
    urls: &[Url],
    cli: &str,
    key: &str,
    budget: Duration,
) -> Result<Value, &'static str> {
    let mut configured = Url::parse(endpoint).map_err(|_| "invalid")?;
    let configured_path = configured.path().trim_end_matches('/').to_owned();
    configured.set_path(&configured_path);

    let mut candidates: Vec<(Url, Option<Url>, &'static str, &'static str)> =
        protocol_candidates(endpoint)?
            .into_iter()
            .map(|(url, agent, protocol)| (url, None, agent, protocol))
            .collect();
    for url in urls {
        if !candidates.iter().any(|candidate| &candidate.0 == url) {
            let protocol = match cli {
                "claude-code" => "anthropic-messages",
                "antigravity" => "gemini",
                "codex" => "openai-responses",
                _ => "openai-completions",
            };
            let agent = match cli {
                "claude-code" => "claude-code",
                "antigravity" => "antigravity",
                "codex" => "codex",
                _ => "dsh",
            };
            candidates.push((url.clone(), Some(configured.clone()), agent, protocol));
        }
    }
    let mut tasks = tokio::task::JoinSet::new();
    let deadline = tokio::time::Instant::now() + budget;
    for (url, runtime_endpoint, agent, protocol) in candidates {
        let key = key.to_owned();
        let agent = agent.to_owned();
        tasks.spawn(async move {
            let result = tokio::time::timeout_at(
                deadline,
                discover_candidates(std::slice::from_ref(&url), &agent, &key),
            )
            .await;
            (url, runtime_endpoint, agent, protocol, result)
        });
    }
    let mut found = vec![];
    let mut error = "unsupported";
    while let Some(entry) = tasks.join_next().await {
        match entry {
            Ok((url, runtime_endpoint, agent, protocol, Ok(Ok(result)))) => {
                found.push((url, runtime_endpoint, agent, protocol, result))
            }
            Ok((_, _, _, _, Ok(Err("auth")))) => error = "auth",
            Ok((url, _, _, _, Ok(Err(code)))) if urls.contains(&url) && error != "auth" => {
                error = code
            }
            Ok((url, _, _, _, Err(_))) if urls.contains(&url) && error != "auth" => {
                error = "timeout"
            }
            _ => {}
        }
    }
    found.sort_by(|a, b| {
        let rank = |url: &Url| {
            urls.iter()
                .position(|primary| primary == url)
                .unwrap_or(usize::MAX)
        };
        rank(&a.0)
            .cmp(&rank(&b.0))
            .then_with(|| a.0.as_str().cmp(b.0.as_str()))
    });
    let mut result = found.first().map(|entry| entry.4.clone()).ok_or(error)?;
    let mut catalogs = serde_json::Map::new();
    let mut capabilities = vec![];
    for (mut url, runtime_endpoint, agent, protocol, models) in found {
        if let Some(configured_url) = runtime_endpoint {
            url = configured_url;
        } else {
            let path = url.path().trim_end_matches("/models");
            let path = match protocol {
                "gemini" => path.strip_suffix("/v1beta").unwrap_or(path),
                "anthropic-messages" => path.strip_suffix("/v1").unwrap_or(path),
                _ => path,
            }
            .to_owned();
            url.set_path(&path);
        }
        let metadata: Vec<_> = models["modelMetadata"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|m| m["contextWindow"].as_u64().is_some_and(|n| n > 0))
            .map(|m| {
                let mut item = json!({"id":m["id"],"contextWindow":m["contextWindow"]});
                if m["supportedEfforts"].is_array() {
                    item["supportedEfforts"] = m["supportedEfforts"].clone();
                }
                item
            })
            .collect();
        capabilities
            .push(json!({"protocol":protocol,"endpoint":url.as_str(),"models":models["models"]}));
        if !metadata.is_empty() {
            catalogs.entry(agent).or_insert_with(
                || json!({"protocol":protocol,"endpoint":url.as_str(),"models":metadata}),
            );
        }
    }
    if !catalogs.is_empty() {
        result["agentCatalogs"] = Value::Object(catalogs);
    }
    result["protocolCapabilities"] = json!(capabilities);
    Ok(result)
}

/// Save can enrich older rows without requiring provider recreation. Failure to
/// discover an optional sibling never prevents saving a valid provider.
pub(super) fn enrich_input(store: &ProviderConfigStore, input: &Value) -> Value {
    let mut enriched = input.clone();
    if input["builtIn"] == true
        || input["kind"] == "subscription"
        || input.get("subscription").is_some()
        || input["endpoint"].as_str().is_none_or(str::is_empty)
        || (input["agentCatalogs"].is_object() && input["modelMetadata"].is_array())
    {
        return enriched;
    }
    let discovery = fetch_models(store, input, ENRICH_DEADLINE)
        .unwrap_or_else(|error| json!({"error":error}));
    let Some(mut catalogs) = discovery["agentCatalogs"].as_object().cloned() else {
        return enriched;
    };
    if let (Some(cli), Some(id), Ok(snapshot)) = (
        input["cli"].as_str(),
        input["id"].as_str(),
        store.snapshot(),
    ) {
        if let Some(saved) = snapshot["providers"][cli]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| row["id"] == id && row["endpoint"] == input["endpoint"])
            .and_then(|row| row["agentCatalogs"].as_object())
        {
            // Existing declarations stay on disk. Only add newly found siblings.
            for agent in saved.keys() {
                catalogs.remove(agent);
            }
        }
    }
    if let Some(manual) = input["agentCatalogs"].as_object() {
        catalogs.extend(manual.clone());
    }
    if !catalogs.is_empty() {
        enriched["agentCatalogs"] = json!(catalogs);
    }
    enriched
}

fn authentication_error(body: &Value) -> bool {
    let auth_status = |value: &Value| {
        matches!(value.as_u64(), Some(401 | 403))
            || matches!(value.as_str(), Some("401" | "403"))
    };
    let auth_error = |value: &Value| {
        auth_status(value)
            || matches!(
                value.as_str(),
                Some("authentication_error" | "invalid_authentication_error" | "authorized_error")
            )
    };
    body.is_object()
        && (auth_status(&body["code"])
            || auth_error(&body["error"]["code"])
            || auth_error(&body["error"]["type"]))
}

fn model_created_at(row: &Value) -> Option<i64> {
    ["created_at", "created", "createdAt"]
        .into_iter()
        .filter_map(|field| row[field].as_str())
        .find_map(creation_time_ms)
}

fn creation_time_ms(text: &str) -> Option<i64> {
    let date = text.get(..10)?;
    let year = date.get(..4)?.parse::<u16>().ok()?;
    let month = date.get(5..7)?.parse::<usize>().ok()?;
    let day = date.get(8..10)?.parse::<u8>().ok()?;
    let leap_year = year.is_multiple_of(4)
        && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let month_days = [31, 28 + u8::from(leap_year), 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    if day == 0 || day > *month_days.get(month.checked_sub(1)?)? {
        return None;
    }
    let timestamp = if text == date {
        json!(format!("{date}T00:00:00Z"))
    } else {
        json!(text)
    };
    crate::agent_hud_projection::timestamp_ms(&timestamp).map(|millis| millis as i64)
}

#[cfg(test)]
mod tests {
    use super::{authentication_error, discover_candidates, discovery_result, models_urls};
    use serde_json::json;

    #[test]
    fn sibling_probe_finds_chat_aggregator_and_keeps_only_chat_catalog() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint = format!("http://{}/anthropic", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut requests = 0;
            while requests < 8 && std::time::Instant::now() < deadline {
                let (stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("loopback accept failed: {error}"),
                };
                requests += 1;
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let chat = line.contains(" /v1/models ");
                let mut headers = String::new();
                loop {
                    let mut h = String::new();
                    assert!(reader.read_line(&mut h).unwrap() > 0);
                    if h == "\r\n" {
                        break;
                    }
                    headers.push_str(&h);
                }
                assert!(headers.contains("Bearer fixture-key"));
                let (status, body) = if chat {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"chat","type":"chat","contextWindow":128000},{"id":"judge","type":"decision"},{"id":"embed","type":"embedding"}]}"#,
                    )
                } else {
                    ("404 Not Found", "{}")
                };
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt
            .block_on(super::discover_protocols(
                &endpoint,
                &models_urls(&endpoint).unwrap(),
                "claude-code",
                "fixture-key",
                super::FETCH_DEADLINE,
            ))
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let store = super::ProviderConfigStore::new(
            temp.path(), matou_native_core::provider_config::ProviderConfigLocale::En,
        );
        let enriched = super::enrich_input(&store, &json!({
            "cli":"claude-code","endpoint":endpoint,"name":"Aggregator",
            "model":"chat","apiKey":"fixture-key"
        }));
        let saved = store.upsert(&enriched).unwrap();
        assert_eq!(saved["agentCatalogs"]["dsh"], result["agentCatalogs"]["dsh"]);
        for agent in ["antigravity", "codex", "dsh"] {
            let menu = store.agent_model_menu(agent, &serde_json::Value::Null).unwrap();
            assert_eq!(menu["groups"][0]["viaChat"], agent != "dsh");
            assert_eq!(menu["groups"][0]["models"][0]["contextWindow"], 128000);
            assert!(!menu.to_string().contains("fixture-key"));
        }
        server.join().unwrap();
        assert_eq!(result["models"], json!(["chat"]));
        assert_eq!(
            result["agentCatalogs"]["dsh"]["models"],
            json!([{"id":"chat","contextWindow":128000}])
        );
        assert_eq!(
            result["agentCatalogs"]["dsh"]["endpoint"],
            endpoint.replace("/anthropic", "/v1")
        );
        assert!(result["agentCatalogs"]["claude-code"].is_null());
    }

    #[test]
    fn manual_refresh_waits_for_slow_catalog_while_save_enrichment_returns_early() {
        use std::{
            io::{BufRead, BufReader, Write},
            sync::{
                Arc,
                atomic::{AtomicBool, Ordering},
                mpsc,
            },
            time::{Duration, Instant},
        };
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}/anthropic", listener.local_addr().unwrap());
        let released = Arc::new(AtomicBool::new(false));
        let release_server = released.clone();
        let (started, request_started) = mpsc::sync_channel(1);
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(12);
            let mut workers = Vec::new();
            while workers.len() < 8 && Instant::now() < deadline {
                let (mut socket, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(error) => panic!("loopback accept failed: {error}"),
                };
                let released = release_server.clone();
                let started = started.clone();
                workers.push(std::thread::spawn(move || {
                    socket.set_nonblocking(false).unwrap();
                    socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut reader = BufReader::new(&mut socket);
                    let mut request = String::new();
                    reader.read_line(&mut request).unwrap();
                    loop {
                        let mut line = String::new();
                        assert!(reader.read_line(&mut line).unwrap() > 0);
                        if line == "\r\n" { break; }
                    }
                    let _ = started.try_send(());
                    while !released.load(Ordering::Acquire) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let (status, body) = if request.contains(" /v1/models ") {
                        ("200 OK", r#"{"data":[{"id":"slow-chat","type":"chat","contextWindow":128000}]}"#)
                    } else {
                        ("404 Not Found", "{}")
                    };
                    // Save probes already timed out, so their socket may be closed.
                    let _ = write!(socket, "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                }));
            }
            for worker in workers {
                worker.join().unwrap();
            }
        });
        let temp = tempfile::tempdir().unwrap();
        let store = Arc::new(super::ProviderConfigStore::new(
            temp.path(),
            matou_native_core::provider_config::ProviderConfigLocale::En,
        ));
        let input = json!({"cli":"claude-code","endpoint":endpoint,"name":"Slow",
            "model":"slow-chat","apiKey":"fixture-key"});
        let manual_store = store.clone();
        let manual_input = input.clone();
        let manual = std::thread::spawn(move || super::fetch(&manual_store, &manual_input));
        request_started
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let at = Instant::now();
        let enriched = super::enrich_input(&store, &input);
        let save_elapsed = at.elapsed();
        released.store(true, Ordering::Release);
        let refreshed = manual.join().unwrap();
        server.join().unwrap();
        assert_eq!(
            enriched, input,
            "opportunistic discovery should leave the draft usable"
        );
        assert!(save_elapsed >= Duration::from_secs(3), "{save_elapsed:?}");
        assert!(save_elapsed < Duration::from_secs(6), "{save_elapsed:?}");
        assert_eq!(refreshed["models"], json!(["slow-chat"]), "{refreshed}");
        assert_eq!(
            refreshed["agentCatalogs"]["dsh"]["models"][0]["contextWindow"],
            128000
        );
    }

    #[test]
    fn generic_siblings_keep_origin_and_path_prefix() {
        for endpoint in [
            "https://example.com/inference/go/anthropic",
            "https://example.com/inference/go/v1",
        ] {
            let candidates = super::protocol_candidates(endpoint).unwrap();
            let base = url::Url::parse(endpoint).unwrap();
            assert!(
                candidates
                    .iter()
                    .all(|(url, _, _)| url.origin() == base.origin())
            );
            assert!(
                candidates
                    .iter()
                    .any(|(url, _, _)| url.path() == "/inference/go/v1/models")
            );
            assert!(
                candidates
                    .iter()
                    .any(|(url, _, _)| url.path() == "/inference/go/v1beta/models")
            );
        }
        for endpoint in [
            "https://user:secret@example.com/v1",
            "http://example.com/v1",
            "https://example.com/v1?key=secret",
        ] {
            assert!(super::protocol_candidates(endpoint).is_err());
        }
    }

    #[test]
    fn filters_non_chat_types_and_ids_and_reads_camel_case_limits() {
        let result = discovery_result(&json!({"data":[
            {"id":"chat-model","type":"chat","contextWindow":123456},
            {"id":"judge","type":"decision","contextWindow":123456},
            {"id":"vector","type":"embedding","contextWindow":123456},
            {"id":"text-embedding-3","contextWindow":123456}
        ]}))
        .unwrap();
        assert_eq!(result["models"], json!(["chat-model"]));
        assert_eq!(result["modelMetadata"][0]["contextWindow"], 123456);
        let gemini = discovery_result(
            &json!({"models":[{"name":"models/gemini-model","inputTokenLimit":200000}]}),
        )
        .unwrap();
        assert_eq!(gemini["modelMetadata"][0]["id"], "gemini-model");
        assert_eq!(gemini["modelMetadata"][0]["contextWindow"], 200000);
    }

    #[test]
    fn effort_discovery_preserves_empty_and_unknown_levels() {
        let data=discovery_result(&json!({"data":[
            {"id":"a","supportedEfforts":[],"effort":{"supported_levels":["high"]}},
            {"id":"b","capabilities":{"effort":{"supported_levels":["none","minimal","future"]}}},
            {"id":"c","supported_reasoning_levels":[{"effort":"high"}]},
            {"id":"d","capabilities":{"reasoning":true}}
        ]})).unwrap();
        let rows=&data["modelMetadata"];
        assert_eq!(rows[0]["supportedEfforts"],json!([]));
        assert_eq!(rows[1]["supportedEfforts"],json!(["none","minimal","future"]));
        assert_eq!(rows[2]["supportedEfforts"],json!(["high"]));
        assert!(rows[3].get("supportedEfforts").is_none());
    }

    #[test]
    fn reads_nested_catalog_limits_and_preserves_explicit_windows() {
        let result = discovery_result(&json!({"data": [
            {"id": "nested", "limit": {"context": 1_000_000, "output": 384_000}},
            {"id": "explicit", "context_window": 128_000, "limit": {"context": 1_000_000}}
        ]})).unwrap();
        assert_eq!(result["modelMetadata"][0]["contextWindow"], 128_000);
        assert_eq!(result["modelMetadata"][1]["contextWindow"], 1_000_000);
        assert_eq!(result["modelMetadata"][1]["maxOutputTokens"], 384_000);
    }

    #[test]
    fn mapped_catalog_redirect_preserves_configured_anthropic_runtime_endpoint() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let configured = format!("http://{addr}/anthropic/");
        let redirected_models = url::Url::parse(&format!("http://{addr}/models")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut requests = 0;
            while requests < 5 && std::time::Instant::now() < deadline {
                let (stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    Err(e) => panic!("accept failed: {e}"),
                };
                requests += 1;
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(stream);
                let mut req = String::new();
                reader.read_line(&mut req).unwrap();
                loop {
                    let mut h = String::new();
                    assert!(reader.read_line(&mut h).unwrap() > 0);
                    if h == "\r\n" {
                        break;
                    }
                }
                let ok = req.contains(" /models ") || req.contains(" /v1/models ");
                let (status, body) = if ok {
                    (
                        "200 OK",
                        r#"{"data":[{"id":"deepseek-flash","context_window":1048576,"effort":{"supported_levels":["low","high","max"]}}]}"#,
                    )
                } else {
                    ("404 Not Found", "{}")
                };
                let _ = write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let result = rt
            .block_on(super::discover_protocols(
                &configured,
                &[redirected_models],
                "claude-code",
                "fixture-key",
                super::FETCH_DEADLINE,
            ))
            .unwrap();
        server.join().unwrap();
        assert_eq!(
            result["agentCatalogs"]["claude-code"]["endpoint"],
            format!("http://{addr}/anthropic")
        );
        assert_eq!(
            result["agentCatalogs"]["dsh"]["endpoint"],
            format!("http://{addr}/v1")
        );
    }

    #[test]
    fn maps_only_the_known_anthropic_endpoints() {
        for (endpoint, path) in [
            (
                "https://opencode.ai/inference/go/anthropic",
                "/inference/go/v1/models",
            ),
            ("https://api.minimax.cn/anthropic", "/anthropic/v1/models"),
            ("https://api.minimax.io/anthropic/", "/anthropic/v1/models"),
            ("https://api.minimaxi.com/anthropic", "/anthropic/v1/models"),
            ("https://api.moonshot.cn/anthropic", "/v1/models"),
            ("https://api.moonshot.ai/anthropic/", "/v1/models"),
            ("https://api.deepseek.com/anthropic/", "/models"),
            (
                "https://api.minimax.cn/anthropic-proxy",
                "/anthropic-proxy/models",
            ),
            ("https://open.bigmodel.cn/api/v1", "/api/v1/models"),
            (
                "https://open.bigmodel.cn.example/api/anthropic",
                "/api/anthropic/models",
            ),
            ("http://127.0.0.1:8080/anthropic/", "/anthropic/models"),
        ] {
            let urls = models_urls(endpoint).unwrap();
            let base = url::Url::parse(endpoint).unwrap();
            assert_eq!(urls.len(), 1, "{endpoint}");
            assert_eq!(urls[0].path(), path, "{endpoint}");
            assert_eq!(urls[0].origin(), base.origin(), "{endpoint}");
        }
    }

    #[test]
    fn glm_candidates_preserve_the_origin_and_try_anthropic_first() {
        let endpoint = "https://open.bigmodel.cn:8443/api/anthropic/";
        let base = url::Url::parse(endpoint).unwrap();
        let urls = models_urls(endpoint).unwrap();
        assert_eq!(
            urls.iter().map(url::Url::path).collect::<Vec<_>>(),
            ["/api/anthropic/v1/models", "/api/paas/v4/models"],
        );
        assert!(urls.iter().all(|url| url.origin() == base.origin()));
    }

    #[test]
    fn recognizes_only_the_supported_auth_error_fields_in_success_bodies() {
        for body in [
            json!({"code": 401}), json!({"code": "403"}),
            json!({"error": {"code": "401"}}), json!({"error": {"type": 403}}),
            json!({"error": {"type": "authentication_error"}}),
            json!({"error": {"code": "invalid_authentication_error"}}),
            json!({"error": {"type": "authorized_error"}}),
        ] {
            assert!(authentication_error(&body), "{body}");
        }
        for body in [
            json!({"code": 500, "msg": "404 NOT_FOUND"}),
            json!({"code": "authentication_error"}),
            json!({"error": "401"}),
            json!([{"code": 401}]),
        ] {
            assert!(!authentication_error(&body), "{body}");
        }
    }

    #[test]
    fn retries_unsupported_candidates_with_the_same_discovery_credentials() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        for (first, second, expected) in [
            (r#"{"code":500}"#, Some(r#"{"data":[{"id":"glm-5.4"}]}"#),
             Ok(json!({"models": ["glm-5.4"], "modelCandidates": [{"id":"glm-5.4"}]}))),
            (r#"{"code":500}"#, Some(r#"{"code":500}"#), Err("unsupported")),
            (r#"{"code":401}"#, None, Err("auth")),
            (r#"{"data":[]}"#, None, Err("empty")),
        ] {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let mut urls = models_urls("https://open.bigmodel.cn/api/anthropic").unwrap();
            for url in &mut urls {
                *url = url::Url::parse(&format!("{base}{}", url.path())).unwrap();
            }
            let server = std::thread::spawn(move || {
                let mut headers = None;
                for (path, body) in [
                    ("/api/anthropic/v1/models", Some(first)),
                    ("/api/paas/v4/models", second),
                ] {
                    let Some(body) = body else { continue };
                    let deadline = Instant::now() + Duration::from_secs(2);
                    let stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(error)
                                if error.kind() == std::io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(error) => panic!("missing request for {path}: {error}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                    let mut stream = BufReader::new(stream);
                    let mut line = String::new();
                    stream.read_line(&mut line).unwrap();
                    assert_eq!(line.trim_end(), format!("GET {path} HTTP/1.1"));
                    let received: std::collections::BTreeMap<_, _> = (&mut stream)
                        .lines()
                        .map(Result::unwrap)
                        .take_while(|line| !line.is_empty())
                        .map(|line| {
                            let (name, value) = line.split_once(':').unwrap();
                            (name.to_owned(), value.trim().to_owned())
                        })
                        .collect();
                    assert_eq!(received["authorization"], "Bearer fixture-key");
                    assert_eq!(received["x-api-key"], "fixture-key");
                    if let Some(headers) = &headers {
                        assert_eq!(&received, headers);
                    }
                    headers = Some(received);
                    write!(
                        stream.get_mut(),
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
                listener
            });
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let actual = runtime.block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(2),
                    discover_candidates(&urls, "claude-code", "fixture-key"),
                )
                .await
                .expect("model discovery should finish")
            });
            let listener = server.join().unwrap();
            assert_eq!(listener.accept().unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn search_declarations_are_not_verification() {
        let result=discovery_result(&json!({"data":[{"id":"search-chat","capabilities":{"tools":true}},{"id":"b","capabilities":{"web_search":true}},{"id":"c","capabilities":{"web_search":false}}]})).unwrap();
        assert!(result["modelCandidates"][0].get("webSearchHint").is_none());
        assert_eq!(result["modelMetadata"][0]["webSearch"], true);
        assert_eq!(result["modelMetadata"][1]["webSearch"], false);
        assert_eq!(result["modelCandidates"][1]["webSearchHint"], "declared");
        assert_eq!(result["modelCandidates"][2]["webSearchHint"], "unsupported");
    }
    #[test]
    fn preserves_response_order_for_candidates_without_reordering_the_catalog() {
        let discovery = discovery_result(&json!({
            "data": [{"id":"z-first"}, {"id":false}, {"id":"a-last"}]
        }))
        .unwrap();
        assert_eq!(discovery["models"], json!(["a-last", "z-first"]));
        assert_eq!(
            discovery["modelCandidates"],
            json!([{"id":"z-first"}, {"id":"a-last"}])
        );
    }

    #[test]
    fn carries_zoned_creation_times_from_each_supported_field() {
        let discovery = discovery_result(&json!({
            "data": [
                {"id":"utc", "created_at":"2026-12-04T01:00:00Z"},
                {"id":"offset", "created":"2026-12-04T03:00:00+02:00"},
                {"id":"early", "createdAt":"2026-12-04T00:59:59Z"},
                {"id":"undated", "createdAt":null}
            ]
        }))
        .unwrap();
        let candidates = discovery["modelCandidates"].as_array().unwrap();
        assert_eq!(candidates[0]["createdAt"], candidates[1]["createdAt"]);
        assert_eq!(
            candidates[0]["createdAt"].as_i64().unwrap() - candidates[2]["createdAt"].as_i64().unwrap(),
            1000
        );
        assert!(candidates[3].get("createdAt").is_none());
    }

    #[test]
    fn carries_valid_date_only_times_at_utc_midnight() {
        let discovery = discovery_result(&json!({
            "data": [
                {"id":"date", "created_at":"2026-12-04"},
                {"id":"midnight", "createdAt":"2026-12-04T00:00:00Z"},
                {"id":"previous-day", "created":"2026-12-03"},
                {"id":"invalid", "created_at":"2026-02-29"},
                {"id":"leap-day", "created_at":"2024-02-29"}
            ]
        }))
        .unwrap();
        let candidates = discovery["modelCandidates"].as_array().unwrap();
        let date = candidates[0]["createdAt"].as_i64().unwrap();
        assert_eq!(candidates[1]["createdAt"], date);
        assert_eq!(candidates[2]["createdAt"], date - 86_400_000);
        assert!(candidates[3].get("createdAt").is_none());
        assert!(candidates[4]["createdAt"].is_i64());
    }
}

async fn discover(request: Request<Empty<Bytes>>) -> Result<Value, &'static str> {
    discovery_result(&read_json(request).await?)
}

pub(crate) async fn read_json(request: Request<Empty<Bytes>>) -> Result<Value, &'static str> {
    Ok(fetch_body(request).await?.1)
}

async fn fetch_body(request: Request<Empty<Bytes>>) -> Result<(StatusCode, Value), &'static str> {
    // No redirect handler, so credentials are never sent to another URL.
    let response = if request.uri().scheme_str() == Some("http") {
        Client::builder(TokioExecutor::new())
            .build_http()
            .request(request)
            .await
    } else {
        let connector = HttpsConnectorBuilder::new()
            .with_native_roots()
            .map_err(|_| "network")?
            .https_only()
            .enable_http1()
            .build();
        Client::builder(TokioExecutor::new())
            .build(connector)
            .request(request)
            .await
    }
    .map_err(|_| "network")?;
    match response.status() {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Err("auth"),
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => return Err("unsupported"),
        status if !status.is_success() => return Err("network"),
        _ => {}
    }
    let status = response.status();
    let mut body = response.into_body();
    let mut bytes = Vec::new();
    while let Some(frame) = body.frame().await {
        if let Ok(data) = frame.map_err(|_| "network")?.into_data() {
            if data.len() > BODY_LIMIT - bytes.len() {
                return Err("too-large");
            }
            bytes.extend_from_slice(&data);
        }
    }
    let body: Value =
        serde_json::from_str(&String::from_utf8_lossy(&bytes)).map_err(|_| "unsupported")?;
    Ok((status, body))
}

pub(crate) const DIRECT_ENDPOINT: &str = "https://api.deepseek.com/anthropic";
pub(crate) const FLASH: &str = "deepseek-flash";

// Dedicated background thread. No candidate fallback, proxy or redirect, and
// neither the token nor a provider-supplied error crosses the result channel.
pub(crate) fn direct_flash_images(token: &str) -> Option<bool> {
    let urls = models_urls(DIRECT_ENDPOINT).ok()?;
    let [url] = urls.as_slice() else { return None };
    if url.as_str() != "https://api.deepseek.com/models" { return None; }
    let mut auth = hyper::header::HeaderValue::from_str(&format!("Bearer {token}")).ok()?;
    auth.set_sensitive(true);
    let request = Request::get(url.as_str()).header("authorization", auth)
        .header("accept", "application/json").body(Empty::<Bytes>::new()).ok()?;
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    let (status, body) = rt.block_on(async {
        tokio::time::timeout(FETCH_DEADLINE, fetch_body(request)).await
    }).ok()?.ok()?;
    Some(status == StatusCode::OK && declares_flash_images(&body))
}

fn declares_flash_images(body: &Value) -> bool {
    if authentication_error(body) || body.get("error").is_some() { return false; }
    let Some(rows) = body["data"].as_array() else { return false };
    let mut matches = rows.iter().filter(|row| row["id"] == FLASH);
    matches.next().is_some_and(|row| row["input_modalities"] == json!(["text", "image"]))
        && matches.next().is_none()
}

#[test]
fn direct_flash_requires_unique_explicit_modalities() {
    let row = json!({"id":FLASH,"input_modalities":["text","image"]});
    assert!(declares_flash_images(&json!({"data":[row,{"id":"deepseek-v4-pro","input_modalities":["text"]}]})));
    for body in [json!({"data":[row,row]}), json!({"data":[row],"error":"unauthorized"}),
        json!({"data":[{"id":FLASH,"input_modalities":["text"]}]}),
        json!({"data":[{"id":FLASH,"supportsImages":true}]}),
        json!({"data":[{"id":"other","input_modalities":["text","image"]}]})] {
        assert!(!declares_flash_images(&body));
    }
}

fn discovery_result(body: &Value) -> Result<Value, &'static str> {
    if authentication_error(body) {
        return Err("auth");
    }
    let gemini;
    let upstream = if let Some(rows) = body["data"].as_array() {
        rows
    } else {
        gemini = body["models"]
            .as_array()
            .ok_or("unsupported")?
            .iter()
            .filter(|row| row.is_object())
            .map(|row| {
                let mut item = row.clone();
                item["id"] = json!(
                    row["name"]
                        .as_str()
                        .unwrap_or("")
                        .trim_start_matches("models/")
                );
                item["contextWindow"] = row["inputTokenLimit"].clone();
                item
            })
            .collect::<Vec<_>>();
        &gemini
    };
    let metadata_input: Vec<_> = upstream
        .iter()
        .filter(|row| matou_native_core::provider_config::is_chat_model(row))
        .map(|row| {
            let name = row["name"].as_str().filter(|name| {
                !name.trim().is_empty()
                    && name.encode_utf16().count() <= 240
                    && !name.chars().any(char::is_control)
            });
            let context_window = if !row["contextWindow"].is_null() {
                &row["contextWindow"]
            } else if row["context_window"].is_null() && row["max_context_window"].is_null() {
                &row["limit"]["context"]
            } else {
                &row["context_window"]
            };
            let max_output_tokens = row["max_output_tokens"]
                .as_u64()
                .or_else(|| row["limit"]["output"].as_u64());
            json!({
                "id": row["id"],
                "displayName": name.map_or_else(|| row["display_name"].clone(), |name| json!(name)),
                "webSearch": row["capabilities"]["web_search"].as_bool(),
                "contextWindow": context_window,
                "maxContextWindow": row["max_context_window"],
                "maxOutputTokens": max_output_tokens,
                "thinkingTypes": matou_native_core::provider_config::thinking_types(row),
                "supportedEfforts": matou_native_core::provider_config::declared_efforts(row),
            })
        })
        .collect();
    let metadata = ProviderConfigStore::normalize_model_metadata(&Value::Array(metadata_input))
        .expect("upstream models are an array");
    let rows = metadata.as_array().expect("normalized models are an array");
    if rows.is_empty() {
        return Err("empty");
    }
    let models: Vec<_> = rows.iter().map(|row| &row["id"]).collect();
    // The catalog is sorted by ID. Keep response order alongside it for
    // choosing a default without changing the order of the displayed catalog.
    let valid_ids: HashSet<_> = models.iter().filter_map(|id| id.as_str()).collect();
    let model_candidates: Vec<_> = upstream
        .iter()
        .filter_map(|row| {
            let id = row["id"].as_str().filter(|id| valid_ids.contains(id))?;
            let mut candidate = json!({"id": id});
            // Discovery only reads the model catalog. A claim is not a verified
            // search, nor does ordinary function calling imply web access.
            if let Some(declared) = row["capabilities"]["web_search"].as_bool() {
                candidate["webSearchHint"] =
                    json!(if declared { "declared" } else { "unsupported" });
            }
            if let Some(created_at) = model_created_at(row) {
                candidate["createdAt"] = json!(created_at);
            }
            Some(candidate)
        })
        .collect();
    let mut result = json!({"models": models, "modelCandidates": model_candidates});
    if rows
        .iter()
        .any(|row| row.as_object().is_some_and(|row| row.len() > 1))
    {
        result["modelMetadata"] = metadata;
    }
    Ok(result)
}
