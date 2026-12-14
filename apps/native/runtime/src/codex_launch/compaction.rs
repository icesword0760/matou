//! One short-lived Responses listener per managed Codex process. Only the native
//! request kind is authoritative; prompts and transcript contents are not signals.
use crate::http_proxy::{self, ProxyEnvironment};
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

const MAX_BODY: usize = 32 * 1024 * 1024;
const METADATA: &str = "x-codex-turn-metadata";
type Reply = Response<UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>>;

pub(crate) struct Router {
    pub(super) base_url: String,
    pub(super) token: String,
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

struct Destination {
    uri: Uri,
    authorization: HeaderValue,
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
            uri,
            authorization,
            model: route.target.model.clone(),
            effort: route.effort.clone(),
        })
    }
}

struct State {
    host: String,
    bearer: String,
    primary: Destination,
    summary: Destination,
    proxy: ProxyEnvironment,
}

impl Router {
    pub(super) fn start(
        route: &AgentRoute,
        env: &BTreeMap<OsString, OsString>,
    ) -> Result<Option<Self>> {
        let Some(summary) = route.compaction.as_deref() else {
            return Ok(None);
        };
        let primary = Destination::new(route)?;
        let summary = Destination::new(summary)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let base_url = format!("http://{host}/v1");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let state = Arc::new(State {
            host,
            bearer: format!("Bearer {token}"),
            primary,
            summary,
            proxy: ProxyEnvironment::capture(env, &Default::default()),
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
            base_url,
            token,
            stop: Some(stop),
            worker: Some(worker),
        }))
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
            let service = service_fn(move |req| {
                let state = state.clone();
                async move { Ok::<_, Infallible>(state.forward(req).await.unwrap_or_else(failure)) }
            });
            let connection = http1::Builder::new()
                .keep_alive(false)
                .timer(TokioTimer::new())
                .header_read_timeout(Duration::from_secs(10))
                .serve_connection(TokioIo::new(socket), service);
            let _ = timeout(Duration::from_secs(1800), connection).await;
        });
    }
}

fn failure(status: StatusCode) -> Reply {
    let body = Full::new(Bytes::from_static(b"Codex Responses request failed"))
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
        let uri = &target.uri;
        let mut outbound = Request::post(uri.path())
            .header(header::HOST, uri.authority().ok_or(bad)?.as_str())
            .header(header::AUTHORIZATION, target.authorization.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "text/event-stream")
            .body(Full::new(body))
            .map_err(|_| bad)?;
        // No cookies, provider credentials, signed metadata or arbitrary client
        // headers cross the boundary. Keep main-turn affinity on its own host.
        if !compact {
            for name in ["session_id", "conversation_id", "x-codex-turn-state"] {
                if let Some(value) = h.get(name) {
                    outbound.headers_mut().insert(name, value.clone());
                }
            }
        }
        let failed = StatusCode::BAD_GATEWAY;
        let exchange = async {
            let (mut sender, driver) = if let Some(proxy) = self.proxy.resolve(uri, || None).ok()? {
                http_proxy::connect_proxy(&proxy, uri, &mut outbound)
                    .await
                    .ok()?
            } else if uri.scheme_str() == Some("https") {
                http_proxy::connect_http1(http_proxy::direct_https(uri.clone()).await.ok()?)
                    .await
                    .ok()?
            } else {
                http_proxy::connect_http1(
                    http_proxy::http_connector().call(uri.clone()).await.ok()?,
                )
                .await
                .ok()?
            };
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
        if !compact && source.model == self.primary.model {
            return Some((&self.primary, raw));
        }
        let mut body: BTreeMap<String, &RawValue> = serde_json::from_slice(&raw).ok()?;
        let reasoning;
        let target = if compact {
            if source.model != self.primary.model
                || body
                    .get("previous_response_id")
                    .is_some_and(|v| v.get() != "null")
            {
                return None;
            }
            body.remove("reasoning");
            body.remove("service_tier");
            if let Some(level) = &self.summary.effort {
                reasoning = to_raw_value(&serde_json::json!({"effort":level})).ok()?;
                body.insert("reasoning".into(), &reasoning);
            }
            &self.summary
        } else {
            &self.primary
        };
        let model = to_raw_value(&target.model).ok()?;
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
mod tests;
