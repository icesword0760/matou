use std::{collections::HashSet, time::Duration};

use http_body_util::{BodyExt, Empty};
use hyper::{Request, StatusCode, body::Bytes};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::{client::legacy::Client, rt::TokioExecutor};
use matou_native_core::provider_config::ProviderConfigStore;
use serde_json::{Value, json};
use url::Url;

const BODY_LIMIT: usize = 512_000;
const DEADLINE: Duration = Duration::from_secs(10);

pub(super) fn fetch(store: &ProviderConfigStore, input: &Value) -> Value {
    fetch_models(store, input).unwrap_or_else(|error| json!({ "error": error }))
}

fn fetch_models(store: &ProviderConfigStore, input: &Value) -> Result<Value, &'static str> {
    let cli = input["cli"].as_str().ok_or("invalid")?;
    if !matches!(cli, "claude-code" | "codex") {
        return Err("invalid");
    }
    let endpoint = input["endpoint"].as_str().ok_or("invalid")?.trim();
    let urls = models_urls(endpoint)?;
    let key = store
        .model_discovery_key(
            cli,
            input["providerId"].as_str(),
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
    runtime.block_on(async {
        tokio::time::timeout(DEADLINE, discover_candidates(&urls, cli, &key))
            .await
            .map_err(|_| "timeout")?
    })
}

fn models_urls(endpoint: &str) -> Result<Vec<Url>, &'static str> {
    let mut url = Url::parse(endpoint).map_err(|_| "invalid")?;
    if !matches!(url.scheme(), "http" | "https")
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
        let request = request.body(Empty::<Bytes>::new()).map_err(|_| "invalid")?;
        match discover(request).await {
            Err("unsupported") => continue,
            result => return result,
        }
    }
    Err("unsupported")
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
        tokio::time::timeout(DEADLINE, fetch_body(request)).await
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
    let upstream = body["data"].as_array().ok_or("unsupported")?;
    let metadata_input: Vec<_> = upstream
        .iter()
        .map(|row| {
            let name = row["name"].as_str().filter(|name| {
                !name.trim().is_empty()
                    && name.encode_utf16().count() <= 240
                    && !name.chars().any(char::is_control)
            });
            let context_window =
                if row["context_window"].is_null() && row["max_context_window"].is_null() {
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
                "contextWindow": context_window,
                "maxContextWindow": row["max_context_window"],
                "maxOutputTokens": max_output_tokens,
                "supportedEfforts": row["effort"]["supported_levels"],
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
