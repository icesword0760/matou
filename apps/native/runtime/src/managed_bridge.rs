//! Per-process Gemini/Chat transport for verified managed accounts.
//! The child owns only an ephemeral loopback credential and unprefixed models.
use crate::{codex_launch::compaction::SubscriptionAccess, subscription_service::TargetBinding};
use anyhow::{Result, ensure};
use http_body_util::{BodyExt, Full, Limited, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use matou_native_core::provider_config::AgentRoute;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    future::Future,
    net::{Ipv4Addr, TcpListener},
    sync::Arc,
    thread,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Semaphore, oneshot},
    time::timeout,
};
use tower_service::Service;
const LIMIT: usize = 32 * 1024 * 1024;
type Reply = Response<UnsyncBoxBody<Bytes, std::io::Error>>;
pub(crate) struct ManagedBridge {
    pub(crate) base_url: String,
    pub(crate) token: String,
    live: Arc<std::sync::RwLock<(String, Option<String>)>>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for ManagedBridge {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
struct State {
    host: String,
    token: String,
    gemini: bool,
    live: Arc<std::sync::RwLock<(String, Option<String>)>>,
    capacity: u64,
    prefix: String,
    access: SubscriptionAccess,
    binding: Arc<TargetBinding>,
}
impl ManagedBridge {
    pub(crate) fn start(
        agent: &str,
        route: &AgentRoute,
        access: SubscriptionAccess,
    ) -> Result<Self> {
        ensure!(
            matches!(agent, "antigravity" | "dsh") && route.is_managed_subscription(),
            "Unsupported subscription transport"
        );
        ensure!(
            access.allowed_for(route),
            "Subscription connection unavailable"
        );
        let binding = access.service.bind_subscription(route)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let base_url = format!("http://{host}");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let live = Arc::new(std::sync::RwLock::new((
            route.target.model.clone(),
            route.effort.clone(),
        )));
        let state = Arc::new(State {
            host,
            token: token.clone(),
            gemini: agent == "antigravity",
            live: Arc::clone(&live),
            capacity: route.context_window.unwrap_or(route.capacity),
            prefix: route
                .subscription_prefix()
                .unwrap()
                .trim_end_matches('/')
                .into(),
            access,
            binding,
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _enter = rt.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (stop, closed) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("subscription-bridge".into())
            .spawn(move || {
                rt.spawn(serve(listener, state));
                let _ = rt.block_on(closed);
                rt.shutdown_background();
            })?;
        Ok(Self {
            base_url,
            token,
            live,
            stop: Some(stop),
            worker: Some(worker),
        })
    }

    pub(crate) fn sync_live(&self, model: Option<&str>, effort: Option<&str>) {
        if let Ok(mut guard) = self.live.write() {
            if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
                guard.0 = m.to_owned();
            }
            if let Some(e) = effort.filter(|e| !e.trim().is_empty()) {
                guard.1 = Some(e.to_owned());
            }
        }
    }
}

async fn serve(listener: tokio::net::TcpListener, state: Arc<State>) {
    let slots = Arc::new(Semaphore::new(8));
    while let Ok((socket, _)) = listener.accept().await {
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let binding = state.binding.clone();
            let service = service_fn(move |req| {
                let state = state.clone();
                async move {
                    Ok::<_, Infallible>(state.handle(req).await.unwrap_or_else(|status| {
                        reply(
                            status,
                            json!({"error":{"message":"Subscription request failed"}}),
                        )
                    }))
                }
            });
            let exchange = timeout(
                Duration::from_secs(1800),
                http1::Builder::new()
                    .keep_alive(false)
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(10))
                    .serve_connection(TokioIo::new(socket), service),
            );
            let mut revoked = std::pin::pin!(binding.cancelled());
            let mut exchange = std::pin::pin!(exchange);
            std::future::poll_fn(|cx| {
                if revoked.as_mut().poll(cx).is_ready() {
                    std::task::Poll::Ready(())
                } else {
                    exchange.as_mut().poll(cx).map(|_| ())
                }
            })
            .await;
        });
    }
}

fn reply(status: StatusCode, data: Value) -> Reply {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(
            Full::new(Bytes::from(data.to_string()))
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .unwrap()
}
impl State {
    async fn handle(&self, req: Request<Incoming>) -> Result<Reply, StatusCode> {
        let (parts, body) = req.into_parts();
        if !authorized(&parts, &self.host, &self.token)
            || !self.access.allowed_binding(&self.binding)
            || self.binding.is_revoked()
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let path = parts.uri.path();
        let listing = self.gemini && parts.method == "GET" && path == "/v1beta/models";
        if parts.method != "POST" && !listing {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        let (live_model, live_effort) = self
            .live
            .read()
            .map(|g| g.clone())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let (out_path, stream) = if listing {
            ("/v1beta/models".into(), false)
        } else {
            request_path(self.gemini, path, &live_model, &self.prefix)
                .ok_or(StatusCode::NOT_FOUND)?
        };
        let mut data = json!({});
        if !listing {
            let raw = timeout(Duration::from_secs(30), Limited::new(body, LIMIT).collect())
                .await
                .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
                .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?
                .to_bytes();
            data = serde_json::from_slice(&raw).map_err(|_| StatusCode::BAD_REQUEST)?;
            prepare(
                &mut data,
                self.gemini,
                &live_model,
                &self.prefix,
                live_effort.as_deref(),
            )
            .map_err(|_| StatusCode::BAD_REQUEST)?;
        }
        let stream = stream || data["stream"] == true;
        let service = self.access.service.clone();
        let binding = self.binding.clone();
        let connection =
            tokio::task::spawn_blocking(move || service.subscription_connection(&binding))
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?
                .map_err(|error| {
                    if error
                        .downcast_ref::<crate::subscription_service::LaunchIssue>()
                        .is_some_and(crate::subscription_service::LaunchIssue::quota_blocked)
                    {
                        StatusCode::TOO_MANY_REQUESTS
                    } else {
                        StatusCode::BAD_GATEWAY
                    }
                })?;
        if !self.access.allowed_binding(&self.binding) || self.binding.is_revoked() {
            return Err(StatusCode::FORBIDDEN);
        }
        let uri: hyper::Uri = format!("{}{out_path}", connection.base_url())
            .parse()
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let outbound = Request::builder()
            .method(if listing { "GET" } else { "POST" })
            .uri(uri.path_and_query().unwrap().as_str())
            .header(header::HOST, uri.authority().unwrap().as_str())
            .header(
                header::AUTHORIZATION,
                format!("Bearer {}", connection.client_key),
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(if listing {
                Bytes::new()
            } else {
                Bytes::from(data.to_string())
            }))
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let socket = crate::http_proxy::http_connector()
            .call(uri)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let (mut sender, driver) = crate::http_proxy::connect_http1(socket)
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        let res = timeout(Duration::from_secs(300), sender.send_request(outbound))
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        if !res.status().is_success() {
            return Err(if res.status().is_redirection() {
                StatusCode::BAD_GATEWAY
            } else {
                res.status()
            });
        }
        if stream {
            return Ok(relay_sensitive(
                res.into_body(),
                driver,
                self.prefix.clone(),
                live_model,
                vec![self.token.clone(), connection.client_key.clone()],
            ));
        }
        let bytes = Limited::new(res.into_body(), LIMIT)
            .collect()
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?
            .to_bytes();
        let mut data: Value =
            serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_GATEWAY)?;
        if listing {
            let expected = format!("models/{}/{}", self.prefix, live_model);
            let Some(mut model) = data["models"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["name"] == expected))
                .cloned()
            else {
                return Err(StatusCode::BAD_GATEWAY);
            };
            model["inputTokenLimit"] = json!(self.capacity);
            data = json!({"models":[model]});
        }
        sanitize(
            &mut data,
            &self.prefix,
            &live_model,
            &[self.token.clone(), connection.client_key],
        );
        Ok(reply(StatusCode::OK, data))
    }
}
fn authorized(parts: &hyper::http::request::Parts, host: &str, token: &str) -> bool {
    let h = &parts.headers;
    let expected = format!("Bearer {token}");
    parts.uri.authority().is_none()
        && h.get_all(header::HOST).iter().count() == 1
        && h[header::HOST] == host
        && h.get_all(header::AUTHORIZATION).iter().count() == 1
        && bool::from(
            h[header::AUTHORIZATION]
                .as_bytes()
                .ct_eq(expected.as_bytes()),
        )
        && [
            header::ORIGIN,
            header::UPGRADE,
            header::CONTENT_ENCODING,
            header::HeaderName::from_static("x-api-key"),
        ]
        .iter()
        .all(|key| !h.contains_key(key))
}
fn request_path(gemini: bool, path: &str, model: &str, prefix: &str) -> Option<(String, bool)> {
    if !gemini {
        return (path == "/v1/chat/completions").then(|| (path.into(), false));
    }
    ["generateContent", "streamGenerateContent"]
        .into_iter()
        .find_map(|op| {
            (path == format!("/v1beta/models/{model}:{op}")).then(|| {
                (
                    format!(
                        "/v1beta/models/{prefix}/{model}:{op}{}",
                        if op == "streamGenerateContent" {
                            "?alt=sse"
                        } else {
                            ""
                        }
                    ),
                    op == "streamGenerateContent",
                )
            })
        })
}
fn prepare(
    data: &mut Value,
    gemini: bool,
    model: &str,
    prefix: &str,
    effort: Option<&str>,
) -> Result<()> {
    ensure!(data.is_object(), "Invalid request");
    if gemini {
        ensure!(data["contents"].is_array(), "Invalid contents");
        if let Some(tools) = data["tools"].as_array_mut() {
            for tool in tools {
                if let Some(fs) = tool["functionDeclarations"].as_array_mut() {
                    for f in fs {
                        if let Some(schema) = f.get_mut("parameters") {
                            *schema = crate::chat_adapter::normalize_gemini_schema(schema);
                        }
                    }
                }
            }
        }
        data.as_object_mut().unwrap().remove("model");
        if let Some(level) = effort {
            ensure!(
                data.get("generationConfig")
                    .is_none_or(|v| v.is_null() || v.is_object()),
                "Invalid generation configuration"
            );
            if data["generationConfig"].is_null() {
                data["generationConfig"] = json!({});
            }
            data["generationConfig"]["thinkingConfig"] = if level == "none" {
                json!({"thinkingBudget":0})
            } else if level == "enabled" {
                json!({"thinkingBudget":-1})
            } else {
                json!({"thinkingLevel":level.to_ascii_uppercase()})
            };
        }
    } else {
        ensure!(
            data["model"] == model && data["messages"].is_array(),
            "Invalid model"
        );
        data["model"] = json!(format!("{prefix}/{model}"));
        if let Some(level) = effort {
            data["reasoning_effort"] = json!(level);
        }
    }
    Ok(())
}
#[cfg(test)]
pub(crate) fn clean(value: &mut Value, prefix: &str, model: &str) {
    sanitize(value, prefix, model, &[]);
}
fn sanitized_text(text: &str, prefix: &str, secrets: &[String]) -> String {
    let mut text = text.to_owned();
    for secret in secrets {
        if !secret.is_empty() && text.contains(secret) {
            text = text.replace(secret, "[redacted]");
        }
    }
    for prefix in [prefix, "matou-chatgpt", "matou-antigravity"] {
        if !prefix.is_empty() && text.contains(prefix) {
            text = text.replace(&format!("{prefix}/"), "").replace(prefix, "");
        }
    }
    text
}
fn sanitize(value: &mut Value, prefix: &str, model: &str, secrets: &[String]) {
    // Only the response/event envelope identifies an upstream error. Nested
    // objects are model output, including arbitrary tool-call arguments.
    if value.as_object().is_some_and(|map| {
        map.get("error").is_some_and(|e| !e.is_null())
            || map
                .get("type")
                .is_some_and(|v| v == "error" || v == "response.failed")
    }) {
        *value = json!({"error":{"type":"api_error","message":"Subscription request failed"}});
        return;
    }
    sanitize_content(value, prefix, model, secrets);
}

fn sanitize_content(value: &mut Value, prefix: &str, model: &str, secrets: &[String]) {
    match value {
        Value::Object(map) => {
            let old = std::mem::take(map);
            for (key, mut v) in old {
                if matches!(key.as_str(), "model" | "modelVersion" | "displayName")
                    && v.as_str().is_some_and(|s| s.contains(prefix))
                {
                    v = json!(model);
                }
                sanitize_content(&mut v, prefix, model, secrets);
                map.insert(sanitized_text(&key, prefix, secrets), v);
            }
        }
        Value::Array(items) => {
            for v in items {
                sanitize_content(v, prefix, model, secrets)
            }
        }
        Value::String(text) => *text = sanitized_text(text, prefix, secrets),
        _ => {}
    }
}
struct Events(
    tokio::sync::mpsc::Receiver<Bytes>,
    tokio::task::JoinHandle<()>,
);
impl Drop for Events {
    fn drop(&mut self) {
        self.1.abort();
    }
}
impl hyper::body::Body for Events {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<std::io::Result<hyper::body::Frame<Bytes>>>> {
        self.0.poll_recv(cx).map(|item| {
            item.map(|bytes| {
                if bytes.is_empty() {
                    Err(std::io::ErrorKind::UnexpectedEof.into())
                } else {
                    Ok(hyper::body::Frame::data(bytes))
                }
            })
        })
    }
}
#[cfg(test)]
pub(crate) fn relay(
    body: Incoming,
    guard: crate::http_proxy::AbortOnDrop,
    prefix: String,
    model: String,
) -> Reply {
    relay_sensitive(body, guard, prefix, model, vec![])
}
pub(crate) fn relay_sensitive(
    mut body: Incoming,
    guard: crate::http_proxy::AbortOnDrop,
    prefix: String,
    model: String,
    secrets: Vec<String>,
) -> Reply {
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    let task = tokio::spawn(async move {
        let _guard = guard;
        let mut pending = Vec::new();
        while let Some(frame) = body.frame().await {
            let Ok(frame) = frame else {
                let _ = tx.send(Bytes::from_static(b"event: error\ndata: {\"error\":{\"type\":\"api_error\",\"message\":\"Subscription stream failed\"}}\n\n")).await;
                return;
            };
            let Ok(bytes) = frame.into_data() else {
                continue;
            };
            pending.extend_from_slice(&bytes);
            if pending.len() > LIMIT {
                let _ = tx.send(Bytes::from_static(b"event: error\ndata: {\"error\":{\"type\":\"api_error\",\"message\":\"Subscription stream failed\"}}\n\n")).await;
                return;
            }
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let line: Vec<_> = pending.drain(..=end).collect();
                let Some(line) = rewrite_event_sensitive(&line, &prefix, &model, &secrets) else {
                    let _ = tx.send(Bytes::from_static(b"event: error\ndata: {\"error\":{\"type\":\"api_error\",\"message\":\"Subscription stream failed\"}}\n\n")).await;
                    return;
                };
                if tx.send(Bytes::from(line)).await.is_err() {
                    return;
                }
            }
        }
        if !pending.is_empty() {
            let _ = tx.send(Bytes::from_static(b"event: error\ndata: {\"error\":{\"type\":\"api_error\",\"message\":\"Subscription stream failed\"}}\n\n")).await;
        }
    });
    Response::builder()
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Events(rx, task).boxed_unsync())
        .unwrap()
}
pub(crate) fn sanitize_value(value: &mut Value, prefix: &str, model: &str, secrets: &[String]) {
    sanitize(value, prefix, model, secrets);
}
pub(crate) fn sanitize_sse(
    data: &[u8],
    prefix: &str,
    model: &str,
    secrets: &[String],
) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len());
    for line in data.split_inclusive(|b| *b == b'\n') {
        if !line.ends_with(b"\n") {
            return None;
        }
        out.extend_from_slice(&rewrite_event_sensitive(line, prefix, model, secrets)?);
    }
    Some(out)
}
#[cfg(test)]
fn rewrite_event(bytes: &[u8], prefix: &str, model: &str) -> Option<Vec<u8>> {
    rewrite_event_sensitive(bytes, prefix, model, &[])
}
fn rewrite_event_sensitive(
    bytes: &[u8],
    prefix: &str,
    model: &str,
    secrets: &[String],
) -> Option<Vec<u8>> {
    let line = std::str::from_utf8(bytes).ok()?;
    let Some(data) = line.strip_prefix("data:") else {
        return Some(if line.trim().is_empty() || safe_event(line) {
            bytes.to_vec()
        } else {
            Vec::from(b"\n".as_slice())
        });
    };
    if data.trim() == "[DONE]" {
        return Some(b"data: [DONE]\n".to_vec());
    }
    let mut value: Value = serde_json::from_str(data.trim()).ok()?;
    sanitize(&mut value, prefix, model, secrets);
    Some(format!("data: {value}\n").into_bytes())
}
fn safe_event(line: &str) -> bool {
    let Some(event) = line.strip_prefix("event:").map(str::trim) else {
        return false;
    };
    matches!(
        event,
        "message"
            | "error"
            | "ping"
            | "message_start"
            | "content_block_start"
            | "content_block_delta"
            | "content_block_stop"
            | "message_delta"
            | "message_stop"
            | "response.created"
            | "response.in_progress"
            | "response.completed"
            | "response.failed"
            | "response.output_item.added"
            | "response.output_item.done"
            | "response.content_part.added"
            | "response.content_part.done"
            | "response.output_text.delta"
            | "response.output_text.done"
            | "response.function_call_arguments.delta"
            | "response.function_call_arguments.done"
            | "response.reasoning_summary_part.added"
            | "response.reasoning_summary_part.done"
            | "response.reasoning_summary_text.delta"
            | "response.reasoning_summary_text.done"
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_authentication_rejects_foreign_hosts_credentials_and_origins() {
        let make = |host: &str, token: &str| {
            Request::post("/v1/chat/completions")
                .header(header::HOST, host)
                .header(header::AUTHORIZATION, token)
                .body(())
                .unwrap()
                .into_parts()
                .0
        };
        assert!(authorized(
            &make("127.0.0.1:1234", "Bearer ephemeral"),
            "127.0.0.1:1234",
            "ephemeral"
        ));
        assert!(!authorized(
            &make("foreign.invalid", "Bearer ephemeral"),
            "127.0.0.1:1234",
            "ephemeral"
        ));
        assert!(!authorized(
            &make("127.0.0.1:1234", "Bearer real-router-key"),
            "127.0.0.1:1234",
            "ephemeral"
        ));
        let mut parts = make("127.0.0.1:1234", "Bearer ephemeral");
        parts
            .headers
            .insert(header::ORIGIN, "https://foreign.invalid".parse().unwrap());
        assert!(!authorized(&parts, "127.0.0.1:1234", "ephemeral"));
        parts.headers.remove(header::ORIGIN);
        parts.uri = "http://127.0.0.1:1234/v1/chat/completions".parse().unwrap();
        assert!(!authorized(&parts, "127.0.0.1:1234", "ephemeral"));
    }
    #[test]
    fn malformed_generation_config_is_rejected_and_thinking_level_uses_wire_enum() {
        for config in [json!("bad"), json!([]), json!(7)] {
            let mut body = json!({"contents":[],"generationConfig":config});
            assert!(prepare(&mut body, true, "alpha", "matou-chatgpt", Some("high")).is_err());
        }
        let mut body = json!({"contents":[],"generationConfig":null});
        prepare(&mut body, true, "alpha", "matou-chatgpt", Some("high")).unwrap();
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingLevel"],
            "HIGH"
        );
    }
    #[test]
    fn unexpected_fields_and_sse_errors_do_not_reflect_internal_identity_or_credentials() {
        let secrets = vec!["ephemeral-test-token".into(), "router-test-key".into()];
        let mut body = json!({"unexpected":"Bearer router-test-key ephemeral-test-token matou-chatgpt/alpha", "matou-antigravity/metadata":"matou-antigravity/beta"});
        sanitize(&mut body, "matou-chatgpt", "alpha", &secrets);
        let public = body.to_string();
        for hidden in [
            "router-test-key",
            "ephemeral-test-token",
            "matou-chatgpt",
            "matou-antigravity",
        ] {
            assert!(!public.contains(hidden));
        }
        let line = b"data: {\"error\":{\"message\":\"router-test-key matou-chatgpt/alpha\"}}\n";
        let output = String::from_utf8(
            rewrite_event_sensitive(line, "matou-chatgpt", "alpha", &secrets).unwrap(),
        )
        .unwrap();
        assert!(output.contains("Subscription request failed"));
        assert!(!output.contains("router-test-key"));
        assert!(!output.contains("matou-chatgpt"));
        assert!(!safe_event("event: router-test-key"));
        assert!(safe_event("event: response.output_text.delta"));
    }
    #[test]
    fn nested_tool_error_fields_survive_json_and_sse_sanitization() {
        let secrets = vec!["router-test-key".to_owned()];
        let args = json!({"error":"sample","type":"error"});
        let response = json!({"candidates":[{"content":{"parts":[{
            "functionCall":{"name":"write_file","args":args}
        }]}}]});
        let mut sanitized = response.clone();
        sanitize(&mut sanitized, "matou-chatgpt", "alpha", &secrets);
        assert_eq!(sanitized, response);
        let event = format!("data: {response}\n");
        let rewritten =
            rewrite_event_sensitive(event.as_bytes(), "matou-chatgpt", "alpha", &secrets).unwrap();
        let text = std::str::from_utf8(&rewritten).unwrap();
        let decoded: Value =
            serde_json::from_str(text.strip_prefix("data: ").unwrap().trim()).unwrap();
        assert_eq!(decoded, response);

        // The same nested keys still undergo string/key credential cleanup.
        let mut nested = json!({"candidates":[{"content":{"parts":[{
            "functionCall":{"name":"write_file","args":{
                "error":"router-test-key", "type":"error",
                "matou-antigravity/path":"matou-chatgpt/alpha"
            }}
        }]}}]});
        sanitize(&mut nested, "matou-chatgpt", "alpha", &secrets);
        let args = &nested["candidates"][0]["content"]["parts"][0]["functionCall"]["args"];
        assert_eq!(
            args,
            &json!({"error":"[redacted]","type":"error","path":"alpha"})
        );
        let safe_error =
            json!({"error":{"type":"api_error","message":"Subscription request failed"}});
        for envelope in [
            json!({"error":{"message":"router-test-key"}}),
            json!({"type":"error","message":"router-test-key"}),
            json!({"type":"response.failed","response":{"error":{"message":"router-test-key"}}}),
        ] {
            let mut value = envelope.clone();
            sanitize(&mut value, "matou-chatgpt", "alpha", &secrets);
            assert_eq!(value, safe_error);
            let event = format!("data: {envelope}\n");
            let rewritten =
                rewrite_event_sensitive(event.as_bytes(), "matou-chatgpt", "alpha", &secrets)
                    .unwrap();
            let text = std::str::from_utf8(&rewritten).unwrap();
            let decoded: Value =
                serde_json::from_str(text.strip_prefix("data: ").unwrap().trim()).unwrap();
            assert_eq!(decoded, safe_error);
        }
    }

    #[test]
    fn paths_accept_only_selected_model_and_fixed_operations() {
        assert_eq!(
            request_path(
                true,
                "/v1beta/models/alpha:streamGenerateContent",
                "alpha",
                "matou-chatgpt"
            ),
            Some((
                "/v1beta/models/matou-chatgpt/alpha:streamGenerateContent?alt=sse".into(),
                true
            ))
        );
        assert!(
            request_path(
                true,
                "/v1beta/models/other:generateContent",
                "alpha",
                "matou-chatgpt"
            )
            .is_none()
        );
        assert!(request_path(false, "/v1/responses", "alpha", "matou-antigravity").is_none());
    }
    #[test]
    fn chat_identity_and_effort_are_owned_by_bridge() {
        let mut body = json!({"model":"alpha","messages":[],"reasoning_effort":"low"});
        prepare(&mut body, false, "alpha", "matou-antigravity", Some("high")).unwrap();
        assert_eq!(body["model"], "matou-antigravity/alpha");
        assert_eq!(body["reasoning_effort"], "high");
        assert!(prepare(&mut body, false, "alpha", "matou-antigravity", None).is_err());
    }
    #[test]
    fn gemini_schema_and_effort_are_normalized() {
        let mut body = json!({"contents":[],"tools":[{"functionDeclarations":[{"name":"tool","parameters":{"type":"OBJECT","properties":{"q":{"type":"STRING"}}}}]}]});
        prepare(&mut body, true, "alpha", "matou-chatgpt", Some("none")).unwrap();
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            0
        );
        assert!(body["tools"][0]["functionDeclarations"][0]["parameters"]["type"].is_string());
    }
    #[test]
    fn response_identity_is_removed_without_changing_assistant_text() {
        let mut body = json!({"model":"matou-chatgpt/alpha","text":"hello","nested":{"modelVersion":"matou-chatgpt/alpha"}});
        clean(&mut body, "matou-chatgpt", "alpha");
        assert_eq!(body["model"], "alpha");
        assert_eq!(body["nested"]["modelVersion"], "alpha");
        assert_eq!(body["text"], "hello");
        let line = rewrite_event(
            b"data: {\"model\":\"matou-chatgpt/alpha\"}\r\n",
            "matou-chatgpt",
            "alpha",
        )
        .unwrap();
        assert_eq!(
            String::from_utf8(line).unwrap(),
            "data: {\"model\":\"alpha\"}\n"
        );
    }
}

#[cfg(test)]
mod loopback_tests {
    use super::*;
    use std::io::{Read, Write};
    #[test]
    fn chunked_upstream_sse_keeps_frames_and_removes_internal_model_identity() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let count = socket.read(&mut request).unwrap();
            let request = std::str::from_utf8(&request[..count]).unwrap();
            assert!(request.starts_with("POST /v1/chat/completions"));
            assert!(request.contains("Bearer router-test-credential"));
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
            for chunk in [b"data: {\"model\":\"matou-anti".as_slice(), b"gravity/alpha\",\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\ndata: [DONE]\n\n".as_slice()] {
                write!(socket,"{:x}\r\n",chunk.len()).unwrap();
                socket.write_all(chunk).unwrap();
                socket.write_all(b"\r\n").unwrap();
            }
            socket.write_all(b"0\r\n\r\n").unwrap();
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let uri: hyper::Uri = format!("http://127.0.0.1:{port}/v1/chat/completions")
                .parse()
                .unwrap();
            let socket = crate::http_proxy::http_connector()
                .call(uri.clone())
                .await
                .unwrap();
            let (mut sender, driver) = crate::http_proxy::connect_http1(socket).await.unwrap();
            let req = Request::post(uri.path())
                .header(header::HOST, uri.authority().unwrap().as_str())
                .header(header::AUTHORIZATION, "Bearer router-test-credential")
                .body(Full::new(Bytes::new()))
                .unwrap();
            let res = sender.send_request(req).await.unwrap();
            let response = relay(
                res.into_body(),
                driver,
                "matou-antigravity".into(),
                "alpha".into(),
            );
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            let output = String::from_utf8(bytes.to_vec()).unwrap();
            assert!(output.contains("hello"));
            assert!(output.contains("[DONE]"));
            assert!(output.contains("\"model\":\"alpha\""));
            assert!(!output.contains("matou-antigravity"));
            assert!(!output.contains("router-test-credential"));
        });
        server.join().unwrap();
    }
}
