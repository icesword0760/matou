//! Per-run search transports. Only opaque, short-lived loopback credentials enter
//! the CLI. No search API key, conversation or account headers cross providers.
use crate::{
    antigravity_launch as agy,
    http_proxy::{self, ProxyEnvironment},
};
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
    ffi::{OsStr, OsString},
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

mod protocols;
pub(crate) mod services;
use matou_native_core::provider_config::SearchService;
#[cfg(test)]
use protocols::{citations, gemini_query};
#[cfg(test)]
mod tests;

type Env = BTreeMap<OsString, OsString>;
type Reply = Response<UnsyncBoxBody<Bytes, Box<dyn std::error::Error + Send + Sync>>>;
const LIMIT: usize = 32 * 1024 * 1024;
const SEARCH_LIMIT: usize = 2 * 1024 * 1024;
const SEARCH_KEY: &str = "MATOU_SEARCH_TOKEN";

enum Protocol {
    Codex,
    Dsh,
    Gemini { main: Destination },
}
struct Destination {
    base: String,
    key: String,
    model: String,
}
impl Destination {
    fn new(base: &str, key: &str, model: &str) -> Result<Self> {
        let url = url::Url::parse(base)
            .ok()
            .context("Invalid search endpoint")?;
        ensure!(
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && (url.scheme() == "https"
                    || url.scheme() == "http"
                        && matches!(url.host_str(), Some("127.0.0.1" | "[::1]")))
                && !key.is_empty()
                && !model.trim().is_empty(),
            "Invalid managed connection"
        );
        Ok(Self {
            base: url.as_str().trim_end_matches('/').into(),
            key: key.into(),
            model: model.into(),
        })
    }
    fn gemini_path(&self, operation: &str) -> Option<String> {
        if !self
            .model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:".contains(&b))
            || self.model.split('/').any(|v| matches!(v, "" | "." | ".."))
        {
            return None;
        }
        Some(format!("/v1beta/models/{}:{operation}", self.model))
    }
}
struct State {
    host: String,
    bearer: String,
    protocol: Protocol,
    search: Destination,
    effort: Option<String>,
    proxy: ProxyEnvironment,
}
pub(crate) struct Router {
    // Gemini requests may need a Chat transport below the search splitter.
    chat: Option<crate::chat_adapter::ChatAdapter>,
    managed: Option<crate::managed_bridge::ManagedBridge>,
    url: String,
    token: String,
    identity: Option<(String, String)>,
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
impl Router {
    fn start(protocol: Protocol, route: &AgentRoute, env: &Env) -> Result<Self> {
        ensure!(
            !route.needs_adapter() && !route.is_managed_subscription(),
            "独立搜索需要原生搜索接口，不能通过聊天转换器调用"
        );
        let search = Destination::new(&route.endpoint, &route.api_key, &route.target.model)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let host = listener.local_addr()?.to_string();
        let url = format!("http://{host}");
        let token = uuid::Uuid::new_v4().simple().to_string();
        let state = Arc::new(State {
            host,
            bearer: format!("Bearer {token}"),
            protocol,
            search,
            effort: route.effort.clone(),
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
            .name("agent-search".into())
            .spawn(move || {
                runtime.spawn(serve(listener, state));
                let _ = runtime.block_on(closed);
                runtime.shutdown_background();
            })?;
        Ok(Self {
            url,
            token,
            identity: None,
            chat: None,
            managed: None,
            stop: Some(stop),
            worker: Some(worker),
        })
    }
    pub(crate) fn token(&self) -> String {
        self.token.clone()
    }
    // Never trust an upstream digest supplied by the child. Only map this run's
    // actual loopback URL to the verified pre-proxy destination.
    pub(crate) fn upstream_hash<'a>(&'a self, reported: &'a str) -> Option<&'a str> {
        let (local, real) = self.identity.as_ref()?;
        (reported == local).then_some(real)
    }
    pub(crate) fn has_hot_chat(&self) -> bool {
        self.chat.is_some()
    }
    pub(crate) fn update_chat_target(&self, next: crate::chat_adapter::HotTarget) -> bool {
        let Some(chat) = &self.chat else {
            return false;
        };
        chat.update_target(next);
        true
    }
}
pub(crate) fn agy_chat(route: &AgentRoute, env: &mut Env) -> Result<Router> {
    let chat = crate::chat_adapter::ChatAdapter::start("antigravity", route, env)?;
    let identity = Some((agy::endpoint_hash(&chat.base_url), route.endpoint_hash()));
    bypass_loopback(env);
    env.insert("AGY_LLM_GATEWAY_URL".into(), chat.base_url.clone().into());
    env.insert("AGY_LLM_GATEWAY_API_KEY".into(), chat.token.clone().into());
    Ok(Router {
        url: chat.base_url.clone(),
        token: chat.token.clone(),
        identity,
        chat: Some(chat),
        managed: None,
        stop: None,
        worker: None,
    })
}
pub(crate) fn agy_subscription(
    bridge: crate::managed_bridge::ManagedBridge,
    hash: &str,
    env: &mut Env,
) -> Router {
    bypass_loopback(env);
    Router {
        identity: Some((agy::endpoint_hash(&bridge.base_url), hash.to_owned())),
        url: bridge.base_url.clone(),
        token: bridge.token.clone(),
        chat: None,
        managed: Some(bridge),
        stop: None,
        worker: None,
    }
}

pub(crate) fn bypass_loopback(env: &mut Env) {
    for key in ["NO_PROXY", "no_proxy"] {
        let mut value = env
            .get(OsStr::new(key))
            .or_else(|| {
                env.get(OsStr::new(if key == "NO_PROXY" {
                    "no_proxy"
                } else {
                    "NO_PROXY"
                }))
            })
            .cloned()
            .unwrap_or_default();
        if !value.is_empty() {
            value.push(",");
        }
        value.push("127.0.0.1");
        env.insert(key.into(), value);
        if cfg!(windows) {
            break;
        }
    }
}
fn bind(metadata: &mut Value, search: &AgentRoute) {
    metadata["agentWebSearch"] = json!(search.target);
    metadata["agentWebSearchHash"] = json!(search.endpoint_hash());
    if let Some(level) = &search.effort {
        metadata["agentWebSearchEffort"] = json!(level);
    }
}
pub(crate) fn codex(
    search: &AgentRoute,
    metadata: &mut Value,
    argv: &mut Vec<String>,
    env: &mut Env,
) -> Result<Router> {
    let router = Router::start(Protocol::Codex, search, env)?;
    let server = format!(
        "mcp_servers.matou_web_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    for option in [
        "web_search=\"disabled\"".to_owned(),
        format!("{server}.url=\"{}/mcp\"", router.url),
        format!("{server}.bearer_token_env_var=\"{SEARCH_KEY}\""),
        format!("{server}.required=true"),
        format!("shell_environment_policy.set.{SEARCH_KEY}=\"\""),
    ] {
        argv.extend(["-c".into(), option]);
    }
    bypass_loopback(env);
    env.insert(SEARCH_KEY.into(), router.token.clone().into());
    bind(metadata, search);
    Ok(router)
}
pub(crate) fn antigravity(search: &AgentRoute, plan: &mut agy::LaunchPlan) -> Result<()> {
    let (target, hash, _) = plan
        .route
        .as_ref()
        .context("Missing managed search primary")?;
    bind(&mut plan.preferences, search);
    // Keep the saved choice across temporary subscription/summary switches,
    // but never route the subscription or consult its credentials.
    if target.source == agy::OAUTH {
        return Ok(());
    }
    let env = &mut plan.environment;
    let get = |k: &str| {
        env.get(OsStr::new(k))
            .and_then(|v| v.to_str())
            .context("Missing Gemini gateway")
    };
    let base = get("AGY_LLM_GATEWAY_URL")?;
    let digest = agy::endpoint_hash(base);
    ensure!(
        match &plan.search {
            Some(r) => (r.chat.is_some() || r.managed.is_some()) && r.upstream_hash(&digest) == Some(hash.as_str()),
            None => digest == *hash,
        },
        "Gemini destination changed"
    );
    let main = Destination::new(base, get("AGY_LLM_GATEWAY_API_KEY")?, &target.model)?;
    ensure!(
        main.gemini_path("generateContent").is_some()
            && Destination::new(&search.endpoint, &search.api_key, &search.target.model)?
                .gemini_path("generateContent")
                .is_some(),
        "Invalid Gemini model"
    );
    let mut router = Router::start(Protocol::Gemini { main }, search, env)?;
    router.identity = Some((agy::endpoint_hash(&router.url), hash.clone()));
    if let Some(mut primary) = plan.search.take() {
        router.chat = primary.chat.take();
        router.managed = primary.managed.take();
    }
    bypass_loopback(env);
    env.insert("AGY_LLM_GATEWAY_URL".into(), router.url.clone().into());
    env.insert(
        "AGY_LLM_GATEWAY_API_KEY".into(),
        router.token.clone().into(),
    );
    plan.search = Some(router);
    Ok(())
}

pub(crate) fn check_dsh(dump: &str) -> Result<()> {
    // Cordis replaces a whole config. Only overlay the standard Messages plugin,
    // never a custom plugin or a different active search provider.
    for (id, expected) in [
        (
            "web",
            vec![
                "  name: '@deepseek-ai/dsh-web'",
                "  config:",
                "    searchProvider: deepseek-official",
                "    fetchProvider: http",
            ],
        ),
        (
            "web-search-deepseek",
            vec![
                "  name: '@deepseek-ai/dsh-web-search-deepseek'",
                "  config:",
                "    apiKeyEnv: DEEPSEEK_API_KEY",
            ],
        ),
    ] {
        let marker = format!("- id: {id}");
        let mut lines = dump.lines();
        ensure!(
            dump.lines().filter(|l| *l == marker).count() == 1
                && lines.any(|l| l == marker)
                && lines
                    .take_while(|l| !l.starts_with("- "))
                    .filter(|l| !l.trim().is_empty())
                    .eq(expected),
            "DSH requires the standard web-search-deepseek profile"
        );
    }
    ensure!(
        !dump
            .lines()
            .any(|l| l.starts_with("- id: web-search-") && l != "- id: web-search-deepseek"),
        "Conflicting DSH search plugin"
    );
    Ok(())
}
pub(crate) fn dsh(
    search: &AgentRoute,
    dump: &str,
    metadata: &mut Value,
    patch: &mut String,
    env: &mut Env,
) -> Result<Router> {
    check_dsh(dump)?;
    ensure!(search.effort.is_none(), "DSH search has no reasoning level");
    let router = Router::start(Protocol::Dsh, search, env)?;
    let config = json!({"apiKeyEnv":SEARCH_KEY,"baseURL":router.url,"model":search.target.model});
    patch.push_str(&format!("- id: web-search-deepseek\n  config: {config}\n"));
    bypass_loopback(env);
    env.insert(SEARCH_KEY.into(), router.token.clone().into());
    bind(metadata, search);
    Ok(router)
}
async fn serve(listener: tokio::net::TcpListener, state: Arc<State>) {
    let slots = Arc::new(Semaphore::new(8));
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
            let service = service_fn(move |request| {
                let state = state.clone();
                async move {
                    Ok::<_, Infallible>(state.handle(request).await.unwrap_or_else(|status| {
                        reply(status, json!({"error":{"message":"Web request failed"}}))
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
fn reply(status: StatusCode, value: Value) -> Reply {
    let mut response = Response::new(
        Full::new(if status == StatusCode::ACCEPTED {
            Bytes::new()
        } else {
            Bytes::from(value.to_string())
        })
        .map_err(|never| match never {})
        .boxed_unsync(),
    );
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    response
}
impl State {
    async fn handle(&self, request: Request<Incoming>) -> Result<Reply, StatusCode> {
        let (parts, body) = request.into_parts();
        let h = &parts.headers;
        if parts.method != "POST"
            || parts.uri.authority().is_some()
            || h.get_all(header::HOST).iter().count() != 1
            || h[header::HOST] != self.host
            || h.get_all(header::AUTHORIZATION).iter().count() != 1
            || !bool::from(
                h[header::AUTHORIZATION]
                    .as_bytes()
                    .ct_eq(self.bearer.as_bytes()),
            )
            || [header::ORIGIN, header::CONTENT_ENCODING, header::UPGRADE]
                .iter()
                .any(|k| h.contains_key(k))
        {
            return Err(StatusCode::FORBIDDEN);
        }
        let limit = if matches!(self.protocol, Protocol::Gemini { .. }) {
            LIMIT
        } else {
            64 * 1024
        };
        let raw = timeout(Duration::from_secs(30), Limited::new(body, limit).collect())
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?
            .to_bytes();
        let data: Value = serde_json::from_slice(&raw).map_err(|_| StatusCode::BAD_REQUEST)?;
        match &self.protocol {
            Protocol::Gemini { main } => self.gemini(main, &parts.uri, data, raw).await,
            Protocol::Dsh if parts.uri == "/messages" => self.messages(data).await,
            Protocol::Codex if parts.uri == "/mcp" => self.mcp(data).await,
            _ => Err(StatusCode::NOT_FOUND),
        }
    }
    async fn query(&self, path: &str, request: Value) -> Result<Value, SearchError> {
        self.search.fetch(&self.proxy, path, request).await
    }
}
impl Destination {
    async fn post(
        &self,
        proxy_env: &ProxyEnvironment,
        path: &str,
        data: Bytes,
    ) -> Option<(Response<Incoming>, http_proxy::AbortOnDrop)> {
        let uri: Uri = format!("{}{path}", self.base).parse().ok()?;
        let mut req = Request::post(uri.path_and_query()?.as_str())
            .header(header::HOST, uri.authority()?.as_str())
            .header(header::AUTHORIZATION, format!("Bearer {}", self.key))
            .header(header::CONTENT_TYPE, "application/json");
        if path.is_empty() && SearchService::at(&self.base) == Some(SearchService::MiniMax) {
            req = req.header("MM-API-Source", "Minimax-MCP");
        }
        if path == "/messages" {
            req = req
                .header("x-api-key", &self.key)
                .header("anthropic-version", "2023-06-01");
        }
        let mut req = req.body(Full::new(data)).ok()?;
        let (mut sender, driver) = if let Some(proxy) = proxy_env.resolve(&uri, || None).ok()? {
            http_proxy::connect_proxy(&proxy, &uri, &mut req)
                .await
                .ok()?
        } else if uri.scheme_str() == Some("https") {
            http_proxy::connect_http1(http_proxy::direct_https(uri.clone()).await.ok()?)
                .await
                .ok()?
        } else {
            http_proxy::connect_http1(http_proxy::http_connector().call(uri.clone()).await.ok()?)
                .await
                .ok()?
        };
        let res = sender.send_request(req).await.ok()?;
        Some((res, driver))
    }
    async fn fetch(
        &self,
        proxy: &ProxyEnvironment,
        path: &str,
        request: Value,
    ) -> Result<Value, SearchError> {
        timeout(Duration::from_secs(50), async {
            let (response, _guard) = self
                .post(proxy, path, request.to_string().into())
                .await
                .ok_or(SearchError::Network)?;
            match response.status().as_u16() {
                200..=299 => (),
                401 | 403 => return Err(SearchError::Auth),
                429 => return Err(SearchError::Limited),
                400..=499 => return Err(SearchError::Rejected),
                _ => return Err(SearchError::Network),
            }
            let data = Limited::new(response.into_body(), SEARCH_LIMIT)
                .collect()
                .await
                .map_err(|_| SearchError::Unverified)?
                .to_bytes();
            let result: Value =
                serde_json::from_slice(&data).map_err(|_| SearchError::Unverified)?;
            if !result["error"].is_null()
                || data
                    .windows(self.key.len())
                    .any(|w| w == self.key.as_bytes())
                || result.to_string().contains(&self.key)
            {
                return Err(SearchError::Unverified);
            }
            Ok(result)
        })
        .await
        .map_err(|_| SearchError::Network)?
    }
}

#[derive(Clone, Copy)]
enum SearchError {
    Network,
    Auth,
    Limited,
    Rejected,
    Unverified,
}
impl SearchError {
    fn detail(self) -> (&'static str, &'static str) {
        match self {
            Self::Network => ("search_network", "搜索服务无响应，请检查地址和网络后重试。"),
            Self::Auth => ("search_auth", "请检查搜索服务的密钥及模型访问权限。"),
            Self::Limited => ("search_limit", "请检查搜索额度或稍后重试。"),
            Self::Rejected => (
                "search_rejected",
                "服务拒绝了搜索请求，请检查搜索接口、模型和思考档位。",
            ),
            Self::Unverified => (
                "search_unverified",
                "没有收到可验证的搜索结果和来源，请换用支持原生联网搜索的模型或调整关键词。",
            ),
        }
    }
    fn reply(self) -> Reply {
        let (code, message) = self.detail();
        reply(
            StatusCode::BAD_GATEWAY,
            json!({"type":"error","error":{"type":code,"message":message}}),
        )
    }
}
