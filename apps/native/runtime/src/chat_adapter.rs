//! Run-scoped Chat Completions translation. Only the resolved third-party route
//! supplies an upstream identity. Never proxy a child URL, body or header wholesale.
use crate::http_proxy::{self, ProxyEnvironment};
use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full, Limited, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response, StatusCode, Uri,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use matou_native_core::provider_config::AgentRoute;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    ffi::OsString,
    net::{Ipv4Addr, TcpListener},
    sync::{Arc, RwLock},
    thread,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Semaphore, oneshot},
    time::timeout,
};
use tower_service::Service;

mod request;
mod response;
mod upstream;
pub(crate) use request::normalize_gemini_schema;
#[cfg(test)]
mod tests;

const LIMIT: usize = 32 * 1024 * 1024;
type Reply = Response<UnsyncBoxBody<Bytes, std::io::Error>>;
#[derive(Clone, Copy, PartialEq)]
enum Protocol {
    Responses,
    Gemini,
    Messages,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HotTarget {
    pub model: String,
    pub capacity: u64,
    pub effort: Option<String>,
    pub thinking_switch: bool,
}

struct State {
    host: String,
    token: String,
    opencode_session: String,
    protocol: Protocol,
    passthrough: bool,
    upstream: Option<String>,
    /// The model identifier the child CLI was launched with and sends on local requests.
    launch_model: String,
    /// Live upstream target rewritten per request on same-provider hot switches.
    hot: Arc<RwLock<HotTarget>>,
    uri: Uri,
    key: String,
    proxy: ProxyEnvironment,
}

pub(crate) struct ChatAdapter {
    pub(crate) base_url: String,
    pub(crate) token: String,
    hot: Arc<RwLock<HotTarget>>,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for ChatAdapter {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
impl ChatAdapter {
    pub(crate) fn sync_live(&self, model: Option<&str>, effort: Option<&str>) {
        if let Ok(mut guard) = self.hot.write() {
            if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
                guard.model = m.to_owned();
            }
            if let Some(e) = effort.filter(|e| !e.trim().is_empty()) {
                guard.effort = Some(e.to_owned());
            }
        }
    }

    pub(crate) fn start(
        agent: &str,
        route: &AgentRoute,
        env: &BTreeMap<OsString, OsString>,
    ) -> Result<Self> {
        Self::start_with_proxy(
            agent,
            route,
            ProxyEnvironment::capture(env, &Default::default()),
            None,
        )
    }
    pub(crate) fn start_with_proxy(
        agent: &str,
        route: &AgentRoute,
        proxy: ProxyEnvironment,
        run_session: Option<&str>,
    ) -> Result<Self> {
        ensure!(
            route.needs_adapter() || agent == "dsh",
            "Only a declared Chat provider can be converted"
        );
        let protocol = match agent {
            "codex" | "dsh" => Protocol::Responses,
            "antigravity" => Protocol::Gemini,
            "claude-code" => Protocol::Messages,
            _ => anyhow::bail!("Unsupported Chat client"),
        };
        let url = url::Url::parse(&route.endpoint)
            .ok()
            .context("Invalid Chat endpoint")?;
        ensure!(
            matches!(
                route.target.source.as_str(),
                "codex" | "claude-code" | "dsh" | "antigravity"
            ) && !route.target.provider_id.is_empty()
                && !route.target.model.trim().is_empty()
                && !route.api_key.trim().is_empty()
                && route.api_key.bytes().all(|b| b.is_ascii_graphic())
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && (url.scheme() == "https"
                    || (url.scheme() == "http"
                        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]")))),
            "Invalid third-party Chat connection"
        );
        let base = url.as_str().trim_end_matches('/');
        let path = match route.upstream_protocol.as_deref() {
            Some("anthropic-messages") if !base.ends_with("/v1") => "v1/messages".to_owned(),
            Some("gemini") if !base.ends_with("/v1beta") => {
                format!("v1beta/models/{}:generateContent", route.target.model)
            }
            Some("anthropic-messages") => "messages".to_owned(),
            Some("gemini") => format!("models/{}:generateContent", route.target.model),
            Some("openai-responses") => "responses".to_owned(),
            Some(_) => anyhow::bail!("Unsupported upstream protocol"),
            None => "chat/completions".to_owned(),
        };
        let uri = format!("{base}/{path}").parse()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let base_url = format!("http://{host}");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let hot = Arc::new(RwLock::new(HotTarget {
            model: route.target.model.clone(),
            capacity: route.capacity,
            effort: route.effort.clone(),
            thinking_switch: route.thinking_switch,
        }));
        let state = Arc::new(State {
            host,
            token: token.clone(),
            opencode_session: run_session
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            protocol,
            passthrough: agent == "dsh",
            upstream: route.upstream_protocol.clone(),
            launch_model: route.target.model.clone(),
            hot: Arc::clone(&hot),
            uri,
            key: route.api_key.clone(),
            proxy,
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
            .name("chat-adapter".into())
            .spawn(move || {
                rt.spawn(serve(listener, state));
                let _ = rt.block_on(closed);
                rt.shutdown_background();
            })?;
        Ok(Self {
            base_url,
            token,
            hot,
            stop: Some(stop),
            worker: Some(worker),
        })
    }

    pub(crate) fn update_target(&self, next: HotTarget) {
        if let Ok(mut guard) = self.hot.write() {
            *guard = next;
        }
    }

    #[cfg(test)]
    pub(crate) fn current_target(&self) -> HotTarget {
        self.hot.read().unwrap().clone()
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
            let service = service_fn(move |request| {
                let state = state.clone();
                async move {
                    Ok::<_, Infallible>(state.handle(request).await.unwrap_or_else(|status| {
                        let message = if status == StatusCode::UNPROCESSABLE_ENTITY {
                            "Unsupported Chat tool, content or request"
                        } else {
                            "Chat request failed"
                        };
                        reply(
                            status,
                            json!({"type":"error","error":{"type":"api_error","message":message}}),
                        )
                    }))
                }
            });
            let conn = http1::Builder::new()
                .keep_alive(false)
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .serve_connection(TokioIo::new(socket), service);
            let _ = timeout(Duration::from_secs(1800), conn).await;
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
        let h = &parts.headers;
        let api_key = h.contains_key("x-api-key");
        let (auth, expected) = if api_key
            && self.protocol == Protocol::Messages
            && !h.contains_key(header::AUTHORIZATION)
        {
            ("x-api-key", self.token.clone())
        } else if !api_key {
            ("authorization", format!("Bearer {}", self.token))
        } else {
            return Err(StatusCode::FORBIDDEN);
        };
        if parts.uri.authority().is_some()
            || h.get_all(header::HOST).iter().count() != 1
            || h[header::HOST] != self.host
            || h.get_all(auth).iter().count() != 1
            || !bool::from(h[auth].as_bytes().ct_eq(expected.as_bytes()))
            || [header::ORIGIN, header::UPGRADE, header::CONTENT_ENCODING]
                .iter()
                .any(|k| h.contains_key(k))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let hot = self.hot.read().unwrap().clone();
        let path = parts.uri.path();
        if self.protocol == Protocol::Gemini && parts.method == "GET" && path == "/v1beta/models" {
            return Ok(reply(
                StatusCode::OK,
                json!({"models":[{"name":format!("models/{}",self.launch_model),"displayName":self.launch_model,"inputTokenLimit":hot.capacity,"supportedGenerationMethods":["generateContent"]}]}),
            ));
        }
        if parts.method != "POST" {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        let matches_gemini = |op: &str| {
            path == format!("/v1beta/models/{}:{op}", self.launch_model)
                || path == format!("/v1beta/models/{}:{op}", hot.model)
        };
        let stream = match self.protocol {
            Protocol::Responses if self.passthrough && path == "/v1/chat/completions" => None,
            Protocol::Responses if !self.passthrough && path == "/v1/responses" => None,
            Protocol::Messages if path == "/v1/messages" => None,
            Protocol::Gemini if matches_gemini("streamGenerateContent") => Some(true),
            Protocol::Gemini if matches_gemini("generateContent") => Some(false),
            _ => return Err(StatusCode::NOT_FOUND),
        };
        let raw = timeout(Duration::from_secs(30), Limited::new(body, LIMIT).collect())
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?
            .to_bytes();
        let mut data: Value = serde_json::from_slice(&raw).map_err(|_| StatusCode::BAD_REQUEST)?;
        let stream = stream.unwrap_or(data["stream"] == true);
        if self.upstream.is_some() {
            return upstream::handle(self, data, hot, stream).await;
        }
        // DSH already speaks Chat. Rewrite the verified same-provider model and reasoning fields.
        if self.passthrough {
            if (data["model"] != self.launch_model && data["model"] != hot.model)
                || !data["messages"].is_array()
            {
                return Err(StatusCode::BAD_REQUEST);
            }
            data["model"] = json!(hot.model);
            Self::apply_effort(&hot, &mut data, None);
            let (res, guard) =
                timeout(Duration::from_secs(300), self.post(data.to_string().into()))
                    .await
                    .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
                    .ok_or(StatusCode::BAD_GATEWAY)?;
            if !res.status().is_success() {
                return Err(StatusCode::BAD_GATEWAY);
            }
            return Ok(response::relay(res.into_body(), guard, stream));
        }
        let mut chat = request::convert(self.protocol, &data, &hot.model, stream)
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        let thinking = if self.protocol == Protocol::Messages {
            data["thinking"]["type"].as_str()
        } else {
            None
        };
        Self::apply_effort(&hot, &mut chat.body, thinking);
        let (res, guard) = timeout(
            Duration::from_secs(300),
            self.post(chat.body.to_string().into()),
        )
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .ok_or(StatusCode::BAD_GATEWAY)?;
        if !res.status().is_success() {
            return Err(if res.status().is_redirection() {
                StatusCode::BAD_GATEWAY
            } else {
                res.status()
            });
        }
        let output = response::Output::new(self.protocol, &self.launch_model, chat.names);
        if stream {
            Ok(response::stream(res.into_body(), guard, output))
        } else {
            let bytes = Limited::new(res.into_body(), LIMIT)
                .collect()
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?
                .to_bytes();
            let data = serde_json::from_slice(&bytes).map_err(|_| StatusCode::BAD_GATEWAY)?;
            Ok(reply(
                StatusCode::OK,
                output.complete(data).map_err(|_| StatusCode::BAD_GATEWAY)?,
            ))
        }
    }
    fn apply_effort(hot: &HotTarget, body: &mut Value, thinking: Option<&str>) {
        let Some(map) = body.as_object_mut() else {
            return;
        };
        if let Some(level) = &hot.effort {
            map.remove("reasoning_effort");
            if !matches!(level.as_str(), "none" | "enabled")
                || !hot.thinking_switch && level == "none"
            {
                map.insert("reasoning_effort".into(), json!(level));
            }
        }
        let mode = match hot.effort.as_deref() {
            Some("none") if hot.thinking_switch => Some("disabled"),
            Some("enabled") => Some("enabled"),
            Some(_) if hot.thinking_switch => Some("enabled"),
            _ => thinking.filter(|v| matches!(*v, "enabled" | "disabled")),
        };
        if let Some(mode) = mode {
            if mode == "disabled" {
                map.remove("reasoning_effort");
            }
            map.insert("thinking".into(), json!({"type":mode}));
        }
    }
    async fn post(&self, data: Bytes) -> Option<(Response<Incoming>, http_proxy::AbortOnDrop)> {
        self.post_uri(data, &self.uri).await
    }
    async fn post_uri(
        &self,
        data: Bytes,
        uri: &Uri,
    ) -> Option<(Response<Incoming>, http_proxy::AbortOnDrop)> {
        let mut req = Request::post(uri.path_and_query()?.as_str())
            .header(header::HOST, uri.authority()?.as_str())
            .header(header::AUTHORIZATION, format!("Bearer {}", self.key))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Full::new(data))
            .ok()?;
        http_proxy::set_opencode_session(req.headers_mut(), uri.host(), &self.opencode_session)
            .ok()?;
        if self.upstream.as_deref() == Some("anthropic-messages") {
            req.headers_mut()
                .insert("x-api-key", self.key.parse().ok()?);
            req.headers_mut()
                .insert("anthropic-version", "2023-06-01".parse().ok()?);
            req.headers_mut().remove(header::AUTHORIZATION);
        } else if self.upstream.as_deref() == Some("gemini") {
            req.headers_mut()
                .insert("x-goog-api-key", self.key.parse().ok()?);
            req.headers_mut().remove(header::AUTHORIZATION);
        }
        let (mut sender, driver) = if uri.scheme_str() == Some("http") {
            // Only literal loopback is permitted over cleartext. Never proxy it.
            http_proxy::connect_http1(http_proxy::http_connector().call(uri.clone()).await.ok()?)
                .await
                .ok()?
        } else if let Some(proxy) = self.proxy.resolve(uri, || None).ok()? {
            http_proxy::connect_proxy(&proxy, uri, &mut req)
                .await
                .ok()?
        } else {
            http_proxy::connect_http1(self.proxy.connect_https(uri.clone()).await.ok()?)
                .await
                .ok()?
        };
        Some((sender.send_request(req).await.ok()?, driver))
    }
}
