//! One short-lived Responses listener per managed Codex process. Only the native
//! request kind is authoritative; prompts and transcript contents are not signals.
use crate::{
    egress_probe::Family,
    http_proxy::{self, ProxyEnvironment},
    subscription_service::{LaunchIssue, SubscriptionService, TargetBinding},
};
use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full, Limited, combinators::UnsyncBoxBody};
use hyper::{
    Request, Response, StatusCode, Uri,
    body::{Bytes, Incoming},
    header::{self, HeaderValue},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use matou_native_core::provider_config::AgentRoute;
use serde::Deserialize;
use serde_json::value::{RawValue, to_raw_value};
use std::{
    collections::BTreeMap,
    convert::Infallible,
    ffi::OsString,
    net::{Ipv4Addr, TcpListener},
    sync::{
        Arc, RwLock,
        atomic::{AtomicU8, Ordering},
    },
    thread,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    sync::{Semaphore, oneshot},
    time::timeout,
};
use tower_service::Service;

const MAX_BODY: usize = 32 * 1024 * 1024;
const METADATA: &str = "x-codex-turn-metadata";
type Reply = Response<UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct HotPrimary {
    model: String,
    effort: Option<String>,
}

pub(crate) struct Router {
    _bridges: Vec<crate::chat_adapter::ChatAdapter>,
    primary_bridge: bool,
    primary_hot: Option<Arc<RwLock<HotPrimary>>>,
    pub(crate) base_url: String,
    pub(crate) token: String,
    stop: Option<oneshot::Sender<()>>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Drop for Router {
    fn drop(&mut self) {
        self.stop.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone)]
pub(crate) struct SubscriptionAccess {
    pub service: Arc<SubscriptionService>,
    pub blocked: Arc<AtomicU8>,
}

impl SubscriptionAccess {
    pub fn allowed_for(&self, route: &AgentRoute) -> bool {
        self.allowed_source(&route.target.source)
    }

    pub fn allowed_source(&self, source: &str) -> bool {
        let family = if source == "antigravity-subscription" { Family::Google } else { Family::ChatgptSubscription };
        self.blocked.load(Ordering::Acquire) & (1 << family as u8) == 0
    }

    pub fn allowed_binding(&self, binding: &TargetBinding) -> bool {
        let family = if binding.is_antigravity() { Family::Google } else { Family::ChatgptSubscription };
        self.blocked.load(Ordering::Acquire) & (1 << family as u8) == 0
    }

}

enum Receiver {
    Api(Uri, HeaderValue),
    Subscription(SubscriptionAccess, Arc<TargetBinding>),
}

struct Destination {
    receiver: Receiver,
    model: String,
    effort: Option<String>,
}

impl Destination {
    // AgentRoute has already passed the catalog, protocol and saved-address
    // checks. Do not accept another address from the downstream HTTP request.
    fn new(route: &AgentRoute) -> Result<Self> {
        let url = url::Url::parse(&route.endpoint)
            .ok()
            .context("Invalid Codex endpoint")?;
        ensure!(
            matou_native_core::provider_config::codex_compaction_endpoint(&route.endpoint)
                && !route.target.model.is_empty()
                && !route.api_key.is_empty(),
            "Expected a managed third-party Codex endpoint"
        );
        let uri = format!("{}/responses", url.as_str().trim_end_matches('/'))
            .parse()
            .ok()
            .context("Invalid Codex URL")?;
        let mut authorization = HeaderValue::from_str(&format!("Bearer {}", route.api_key))
            .ok()
            .context("Invalid Codex key")?;
        authorization.set_sensitive(true);
        Ok(Self {
            receiver: Receiver::Api(uri, authorization),
            model: route.target.model.clone(),
            effort: route.effort.clone(),
        })
    }
}

struct State {
    host: String,
    bearer: String,
    opencode_session: String,
    primary: Destination,
    primary_hot: Option<Arc<RwLock<HotPrimary>>>,
    summary: Option<Destination>,
    proxy: ProxyEnvironment,
}

impl Router {
    #[cfg(test)]
    fn start(route: &AgentRoute, env: &BTreeMap<OsString, OsString>) -> Result<Option<Self>> {
        Self::start_with_access(route, env, None)
    }

    pub(crate) fn start_with_access(
        route: &AgentRoute,
        env: &BTreeMap<OsString, OsString>,
        access: Option<&SubscriptionAccess>,
    ) -> Result<Option<Self>> {
        Self::start_with_proxy(
            route,
            ProxyEnvironment::capture(env, &Default::default()),
            access,
        )
    }

    fn start_with_proxy(
        route: &AgentRoute,
        proxy: ProxyEnvironment,
        access: Option<&SubscriptionAccess>,
    ) -> Result<Option<Self>> {
        let mut bridges = Vec::new();
        let summary = route.compaction.as_deref();
        if summary.is_none() && !route.is_managed_subscription() {
            if route.needs_adapter() {
                let bridge = crate::chat_adapter::ChatAdapter::start_with_proxy(
                    "codex", route, proxy, None,
                )?;
                return Ok(Some(Self {
                    base_url: format!("{}/v1", bridge.base_url),
                    token: bridge.token.clone(),
                    _bridges: vec![bridge],
                    primary_bridge: true,
                    primary_hot: None,
                    stop: None,
                    worker: None,
                }));
            }
            // Native OpenCode Responses needs a header even without a separate summary.
            if !http_proxy::is_opencode_endpoint(&route.endpoint) {
                return Ok(None);
            }
        }
        // Resolve both destinations before launching. A normal model can use
        // Responses while its compactor uses Chat, or the reverse.
        let opencode_session = uuid::Uuid::new_v4().to_string();
        let mut destination = |target: &AgentRoute| -> Result<Destination> {
            if target.is_managed_subscription() {
                let access = access
                    .filter(|a| a.allowed_for(target))
                    .context("Codex subscription unavailable")?;
                let binding = access.service.bind_subscription(target)?;
                return Ok(Destination {
                    receiver: Receiver::Subscription(access.clone(), binding),
                    model: target.target.model.clone(),
                    effort: target.effort.clone(),
                });
            }
            if !target.needs_adapter() {
                return Destination::new(target);
            }
            let bridge = crate::chat_adapter::ChatAdapter::start_with_proxy(
                "codex",
                target,
                proxy.clone(),
                Some(&opencode_session),
            )?;
            let mut auth = HeaderValue::from_str(&format!("Bearer {}", bridge.token))?;
            auth.set_sensitive(true);
            let uri = format!("{}/v1/responses", bridge.base_url).parse()?;
            bridges.push(bridge);
            Ok(Destination {
                receiver: Receiver::Api(uri, auth),
                model: target.target.model.clone(),
                // The Chat bridge owns the summary's actual effort, including
                // toggle-only values that are invalid Responses parameters.
                effort: None,
            })
        };
        let primary_bridge = !route.is_managed_subscription() && route.needs_adapter();
        let primary = destination(route)?;
        let primary_hot = (!route.is_managed_subscription() && !primary_bridge).then(|| {
            Arc::new(RwLock::new(HotPrimary {
                model: primary.model.clone(),
                effort: primary.effort.clone(),
            }))
        });
        let summary = summary.map(destination).transpose()?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let base_url = format!("http://{host}/v1");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let state = Arc::new(State {
            host,
            bearer: format!("Bearer {token}"),
            opencode_session,
            primary,
            primary_hot: primary_hot.clone(),
            summary,
            proxy,
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let listener = {
            let _entered = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let (stop, closed) = oneshot::channel();
        let worker = thread::Builder::new()
            .name("codex-responses".into())
            .spawn(move || {
                runtime.spawn(serve(listener, state));
                let _ = runtime.block_on(closed);
                // Cancel in-flight exchanges without waiting on OS resolver jobs.
                runtime.shutdown_background();
            })?;
        Ok(Some(Self {
            _bridges: bridges,
            primary_bridge,
            primary_hot,
            base_url,
            token,
            stop: Some(stop),
            worker: Some(worker),
        }))
    }

    pub(crate) fn has_hot_primary(&self) -> bool {
        self.primary_bridge || self.primary_hot.is_some()
    }

    pub(crate) fn update_primary(
        &self,
        model: String,
        capacity: u64,
        effort: Option<String>,
        thinking_switch: bool,
    ) -> bool {
        if self.primary_bridge
            && let Some(bridge) = self._bridges.first()
        {
            bridge.update_target(crate::chat_adapter::HotTarget {
                model,
                capacity,
                effort,
                thinking_switch,
            });
            return true;
        }
        if let Some(hot) = &self.primary_hot
            && let Ok(mut guard) = hot.write()
        {
            *guard = HotPrimary { model, effort };
            return true;
        }
        false
    }
}

async fn serve(listener: tokio::net::TcpListener, state: Arc<State>) {
    let slots = Arc::new(Semaphore::new(4));
    loop {
        let Ok((socket, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        if !peer.ip().is_loopback() {
            continue;
        }
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let bindings: Vec<_> = std::iter::once(&state.primary.receiver)
                .chain(state.summary.as_ref().map(|summary| &summary.receiver))
                .filter_map(|receiver| match receiver {
                    Receiver::Subscription(_, binding) => Some(binding.clone()),
                    Receiver::Api(..) => None,
                })
                .collect();
            let service = service_fn(move |req| {
                let state = state.clone();
                async move { Ok::<_, Infallible>(state.forward(req).await.unwrap_or_else(failure)) }
            });
            let connection = http1::Builder::new()
                .keep_alive(false)
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .serve_connection(TokioIo::new(socket), service);
            let exchange = timeout(Duration::from_secs(1800), connection);
            if bindings.is_empty() {
                let _ = exchange.await;
            } else {
                let revoked = async {
                    if bindings.iter().any(|binding| binding.is_revoked()) {
                        return;
                    }
                    let mut futures: Vec<_> = bindings
                        .iter()
                        .map(|binding| Box::pin(binding.cancelled()))
                        .collect();
                    std::future::poll_fn(|cx| {
                        for future in &mut futures {
                            if future.as_mut().poll(cx).is_ready() {
                                return std::task::Poll::Ready(());
                            }
                        }
                        std::task::Poll::Pending
                    })
                    .await;
                };
                let mut revoked = std::pin::pin!(revoked);
                let mut exchange = std::pin::pin!(exchange);
                std::future::poll_fn(|cx| {
                    if revoked.as_mut().poll(cx).is_ready() {
                        std::task::Poll::Ready(())
                    } else {
                        exchange.as_mut().poll(cx).map(|_| ())
                    }
                })
                .await;
            }
        });
    }
}

fn failure(status: StatusCode) -> Reply {
    let message = if status == StatusCode::TOO_MANY_REQUESTS {
        "请求受限，请待额度或冷却恢复后手动重试。 Rate limited; retry manually after recovery."
    } else {
        "Codex Responses request failed"
    };
    let body = Full::new(Bytes::from_static(message.as_bytes()))
        .map_err(|never| match never {})
        .boxed_unsync();
    let mut response = Response::new(body);
    *response.status_mut() = status;
    response
}

#[derive(Deserialize)]
struct Turn {
    request_kind: Option<String>,
}

impl State {
    fn allowed_for(target: &Destination) -> bool {
        match &target.receiver {
            Receiver::Api(..) => true,
            Receiver::Subscription(access, binding) => {
                access.allowed_binding(binding) && !binding.is_revoked()
            }
        }
    }

    async fn forward(&self, request: Request<Incoming>) -> Result<Reply, StatusCode> {
        let (parts, body) = request.into_parts();
        let h = &parts.headers;
        if parts.method != "POST"
            || parts.uri != "/v1/responses"
            || parts.uri.authority().is_some()
            || h.get_all(header::HOST).iter().count() != 1
            || h[header::HOST] != self.host
            || h.get_all(header::AUTHORIZATION).iter().count() != 1
            || !bool::from(
                h[header::AUTHORIZATION]
                    .as_bytes()
                    .ct_eq(self.bearer.as_bytes()),
            )
            || h.contains_key(header::ORIGIN)
            || h.contains_key(header::CONTENT_ENCODING)
            || h.contains_key(header::UPGRADE)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let bad = StatusCode::BAD_REQUEST;
        let mut metadata = h.get_all(METADATA).iter();
        let compact = metadata
            .next()
            .map(|value| serde_json::from_slice::<Turn>(value.as_bytes()))
            .transpose()
            .map_err(|_| bad)?
            .is_some_and(|turn| turn.request_kind.as_deref() == Some("compaction"));
        if metadata.next().is_some() {
            return Err(bad);
        }
        let raw = timeout(
            Duration::from_secs(30),
            Limited::new(body, MAX_BODY).collect(),
        )
        .await
        .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?
        .to_bytes();
        let (target, body) = self.payload(compact, raw).ok_or(bad)?;
        if !Self::allowed_for(target) {
            return Err(StatusCode::FORBIDDEN);
        }
        let failed = StatusCode::BAD_GATEWAY;
        let local_uri;
        let mut secrets = Vec::new();
        let (uri, authorization) = match &target.receiver {
            Receiver::Api(uri, key) => (uri, key.clone()),
            Receiver::Subscription(access, binding) => {
                let service = access.service.clone();
                let active = binding.clone();
                let connection =
                    tokio::task::spawn_blocking(move || service.subscription_connection(&active))
                        .await
                        .map_err(|_| failed)?
                        .map_err(|err| {
                            if err
                                .downcast_ref::<LaunchIssue>()
                                .is_some_and(LaunchIssue::quota_blocked)
                            {
                                StatusCode::TOO_MANY_REQUESTS
                            } else {
                                failed
                            }
                        })?;
                local_uri = format!("{}/v1/responses", connection.base_url())
                    .parse::<Uri>()
                    .map_err(|_| failed)?;
                let mut auth = HeaderValue::from_str(&format!("Bearer {}", connection.client_key))
                    .map_err(|_| failed)?;
                auth.set_sensitive(true);
                secrets.push(connection.client_key);
                secrets.push(self.bearer.trim_start_matches("Bearer ").to_owned());
                (&local_uri, auth)
            }
        };
        let mut outbound = Request::post(uri.path())
            .header(header::HOST, uri.authority().ok_or(bad)?.as_str())
            .header(header::AUTHORIZATION, authorization)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "text/event-stream")
            .body(Full::new(body))
            .map_err(|_| bad)?;
        if matches!(target.receiver, Receiver::Api(..)) {
            http_proxy::set_opencode_session(
                outbound.headers_mut(),
                uri.host(),
                &self.opencode_session,
            )
            .map_err(|_| failed)?;
        }
        // No cookies, provider credentials, signed metadata or arbitrary client
        // headers cross the boundary. Keep main-turn affinity on its own host.
        if !compact {
            for name in ["session_id", "conversation_id", "x-codex-turn-state"] {
                if let Some(value) = h.get(name) {
                    outbound.headers_mut().insert(name, value.clone());
                }
            }
        }
        let exchange = async {
            let (mut sender, driver) = if matches!(target.receiver, Receiver::Subscription(..)) {
                // Never send the engine key via a system or inherited proxy.
                http_proxy::connect_http1(
                    http_proxy::http_connector().call(uri.clone()).await.ok()?,
                )
                .await
                .ok()?
            } else if let Some(proxy) = self.proxy.resolve(uri, || None).ok()? {
                http_proxy::connect_proxy(&proxy, uri, &mut outbound)
                    .await
                    .ok()?
            } else if uri.scheme_str() == Some("https") {
                http_proxy::connect_http1(self.proxy.connect_https(uri.clone()).await.ok()?)
                    .await
                    .ok()?
            } else {
                http_proxy::connect_http1(
                    http_proxy::http_connector().call(uri.clone()).await.ok()?,
                )
                .await
                .ok()?
            };
            if !Self::allowed_for(target) {
                return None;
            }
            Some((sender.send_request(outbound).await.ok()?, driver))
        };
        let (response, driver) = timeout(Duration::from_secs(300), exchange)
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            .ok_or(failed)?;
        if !response.status().is_success() {
            return Err(if response.status().is_redirection() {
                failed
            } else {
                response.status()
            });
        }
        if let Receiver::Subscription(_, binding) = &target.receiver {
            // The engine uses internal model names. Strip those from each SSE
            // event before returning the response to the child process.
            if compact {
                let _driver = driver;
                let data = timeout(
                    Duration::from_secs(300),
                    Limited::new(response.into_body(), MAX_BODY).collect(),
                )
                .await
                .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
                .map_err(|_| failed)?
                .to_bytes();
                let sanitized = crate::managed_bridge::sanitize_sse(
                    &data,
                    binding.model_prefix(),
                    &target.model,
                    &secrets,
                )
                .ok_or(failed)?;
                if !valid_summary(&sanitized) {
                    return Err(failed);
                }
                let mut reply = Response::new(
                    Full::new(Bytes::from(sanitized))
                        .map_err(|never| match never {})
                        .boxed_unsync(),
                );
                reply.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/event-stream"),
                );
                return Ok(reply);
            }
            let turn_state = response.headers().get("x-codex-turn-state").filter(|value| {
                value.to_str().is_ok_and(|text| {
                    !text.contains("matou-chatgpt/") && !text.contains("matou-antigravity/")
                        && !secrets.iter().any(|key| text.contains(key))
                })
            }).cloned();
            let mut reply = crate::managed_bridge::relay_sensitive(
                response.into_body(), driver, binding.model_prefix().to_owned(),
                target.model.clone(), secrets,
            ).map(|body| body.map_err(|err| -> Box<dyn std::error::Error + Send + Sync> {
                Box::new(err)
            }).boxed_unsync());
            if let Some(value) = turn_state {
                reply.headers_mut().insert("x-codex-turn-state", value);
            }
            return Ok(reply);
        }
        let (parts, stream) = response.into_parts();
        if compact {
            // A partial or empty checkpoint must not replace a valid conversation.
            let _driver = driver;
            let data = timeout(
                Duration::from_secs(300),
                Limited::new(stream, MAX_BODY).collect(),
            )
            .await
            .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
            .map_err(|_| failed)?
            .to_bytes();
            if !valid_summary(&data) {
                return Err(failed);
            }
            let mut reply = Response::new(
                Full::new(data)
                    .map_err(|never| match never {})
                    .boxed_unsync(),
            );
            reply.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/event-stream"),
            );
            return Ok(reply);
        }
        // Keep the HTTP/1 driver only as long as the backpressured SSE body.
        let mut reply = Response::new(
            Limited::new(stream, MAX_BODY)
                .map_frame(move |mut frame| {
                    let _keep_alive = &driver;
                    if let Some(trailers) = frame.trailers_mut() {
                        trailers.clear();
                    }
                    frame
                })
                .boxed_unsync(),
        );
        *reply.status_mut() = parts.status;
        if let Some(value) = parts.headers.get(header::CONTENT_TYPE) {
            reply
                .headers_mut()
                .insert(header::CONTENT_TYPE, value.clone());
        }
        if let Some(value) = parts.headers.get("x-codex-turn-state") {
            reply
                .headers_mut()
                .insert("x-codex-turn-state", value.clone());
        }
        Ok(reply)
    }

    fn payload(&self, compact: bool, raw: Bytes) -> Option<(&Destination, Bytes)> {
        // Don't build a JSON object graph for a long history, or re-encode
        // tool arguments. Deserialize only the fields we own. A duplicate
        // model is ambiguous and must not be forwarded verbatim.
        #[derive(Deserialize)]
        struct Source {
            model: String,
        }
        let source: Source = serde_json::from_slice(&raw).ok()?;
        let subscription = matches!(self.primary.receiver, Receiver::Subscription(..));
        if subscription && source.model != self.primary.model {
            return None;
        }
        let hot = (!subscription && !compact)
            .then(|| self.primary_hot.as_ref().and_then(|h| h.read().ok()).map(|g| g.clone()))
            .flatten();
        let hot_changed = hot
            .as_ref()
            .is_some_and(|h| h.model != self.primary.model || h.effort != self.primary.effort);
        if !subscription && !compact && !hot_changed && source.model == self.primary.model {
            return Some((&self.primary, raw));
        }
        let mut body: BTreeMap<String, &RawValue> = serde_json::from_slice(&raw).ok()?;
        let reasoning;
        let target = if let Some(summary) = self.summary.as_ref().filter(|_| compact) {
            if source.model != self.primary.model
                || body
                    .get("previous_response_id")
                    .is_some_and(|v| v.get() != "null")
            {
                return None;
            }
            body.remove("reasoning");
            body.remove("service_tier");
            if let Some(level) = &summary.effort {
                reasoning = to_raw_value(&serde_json::json!({"effort":level})).ok()?;
                body.insert("reasoning".into(), &reasoning);
            }
            summary
        } else {
            if subscription && let Some(level) = &self.primary.effort {
                reasoning = to_raw_value(&serde_json::json!({"effort":level})).ok()?;
                body.insert("reasoning".into(), &reasoning);
            } else if let Some(ref h) = hot
                && hot_changed
            {
                if source.model != self.primary.model && source.model != h.model {
                    return None;
                }
                body.remove("reasoning");
                if let Some(level) = &h.effort {
                    reasoning = to_raw_value(&serde_json::json!({"effort":level})).ok()?;
                    body.insert("reasoning".into(), &reasoning);
                }
            }
            &self.primary
        };
        let target_model = if compact || subscription {
            target.model.as_str()
        } else {
            hot.as_ref().map_or(target.model.as_str(), |h| h.model.as_str())
        };
        let model = if let Receiver::Subscription(_, binding) = &target.receiver {
            to_raw_value(&format!(
                "{}/{}",
                binding.model_prefix(),
                target_model
            ))
        } else {
            to_raw_value(target_model)
        }
        .ok()?;
        body.insert("model".into(), &model);
        Some((target, serde_json::to_vec(&body).ok()?.into()))
    }
}

fn valid_summary(data: &[u8]) -> bool {
    use serde_json::Value;
    let text = |item: &Value| {
        item["type"] == "message"
            && item["role"] == "assistant"
            && item["content"].as_array().is_some_and(|parts| {
                parts.iter().any(|part| {
                    part["type"] == "output_text"
                        && part["text"].as_str().is_some_and(|s| !s.trim().is_empty())
                })
            })
    };
    let Ok(stream) = std::str::from_utf8(data) else {
        return false;
    };
    let mut message = false;
    let mut done = false;
    for data in stream
        .lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .map(str::trim)
    {
        if data == "[DONE]" {
            continue;
        }
        if done {
            return false;
        }
        let Ok(event) = serde_json::from_str::<Value>(data) else {
            return false;
        };
        match event["type"].as_str() {
            Some("response.output_item.done") => message |= text(&event["item"]),
            Some("response.completed") => {
                let response = &event["response"];
                if response["status"] != "completed" || !response["error"].is_null() {
                    return false;
                }
                message |= response["output"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(text));
                done = true;
            }
            Some("error" | "response.failed" | "response.incomplete") => return false,
            _ => {}
        }
    }
    done && message
}

#[cfg(test)]
pub(crate) mod tests;
