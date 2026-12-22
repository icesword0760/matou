use std::{
    fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{Method, Request, StatusCode, body::Bytes, client::conn::http1, header};
use hyper_util::rt::TokioIo;
use regex::Regex;
use serde_json::{Value, json};
use tokio::net::TcpStream;

use super::{
    RouterConnection, VERSION,
    config::{client_arch, compare_semver, parse_semver},
};
use crate::subscription_launch::{ModelAlias, SubscriptionProvider};

const OAUTH_CALLBACK: &str = "/oauth/callback";
const DEFAULT_LIMIT: usize = 1024 * 1024;
const MODEL_LIMIT: usize = 4 * DEFAULT_LIMIT;
const TIMEOUT: Duration = Duration::from_secs(15);
const ANTIGRAVITY_FALLBACK_VERSION: &str = "2.29.0";
const ANTIGRAVITY_FALLBACK_CL: &str = "1013060670";

pub(crate) struct ManagementClient<'a> {
    connection: &'a RouterConnection,
}

impl<'a> ManagementClient<'a> {
    pub fn new(connection: &'a RouterConnection) -> Self {
        Self { connection }
    }

    pub fn ready(&self, timeout: Duration) -> Result<bool> {
        let (status, pinned, _) =
            self.exchange(Method::GET, "/credentials", None, timeout, DEFAULT_LIMIT)?;
        ensure!(status.is_success(), "Model router authentication failed");
        Ok(pinned)
    }

    pub fn credentials(&self) -> Result<Vec<Value>> {
        let body = self.json(Method::GET, "/credentials", None, DEFAULT_LIMIT)?;
        body["files"]
            .as_array()
            .cloned()
            .context("Invalid model router credential list")
    }

    pub fn models(&self, name: &str) -> Result<Vec<Value>> {
        let query: String = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("name", name)
            .finish();
        self.model_list(&format!("/credentials/models?{query}"))
    }

    pub fn model_definitions(&self, provider: SubscriptionProvider) -> Result<Vec<Value>> {
        self.model_list(&format!(
            "/routing/model-definitions/{}",
            provider.router_provider()
        ))
    }

    pub fn start_oauth(&self, provider: SubscriptionProvider) -> Result<Value> {
        self.json(
            Method::GET,
            &query("/oauth/auth-url", "provider", provider.router_provider()),
            None,
            DEFAULT_LIMIT,
        )
    }

    pub fn oauth_status(&self, state: &str) -> Result<Value> {
        self.json(
            Method::GET,
            &query("/oauth/status", "state", state),
            None,
            DEFAULT_LIMIT,
        )
    }

    pub fn cancel_oauth(&self, state: &str) -> Result<bool> {
        let response = self.json(
            Method::DELETE,
            &query("/oauth/session", "state", state),
            None,
            DEFAULT_LIMIT,
        )?;
        Ok(response["cancelled"] == true)
    }

    pub fn oauth_callback(
        &self,
        provider: SubscriptionProvider,
        state: &str,
        parameter: &str,
        value: &str,
    ) -> Result<()> {
        let mut body = json!({"provider": provider.router_provider(), "state": state});
        body[parameter] = json!(value);
        let reply = self.json(Method::POST, OAUTH_CALLBACK, Some(body), DEFAULT_LIMIT)?;
        ensure!(reply["status"] == "ok", "Invalid model router response");
        Ok(())
    }

    pub fn delete_credential(&self, name: &str) -> Result<()> {
        self.json(
            Method::DELETE,
            &query("/credentials", "name", name),
            None,
            DEFAULT_LIMIT,
        )?;
        Ok(())
    }

    pub fn set_headers(&self, name: &str, headers: Value) -> Result<()> {
        self.json(
            Method::PATCH,
            "/credentials/fields",
            Some(json!({"name": name, "headers": headers})),
            DEFAULT_LIMIT,
        )?;
        Ok(())
    }

    pub fn account_probe(
        &self,
        probe: AccountProbe,
        file: &Value,
        project: Option<&str>,
    ) -> Result<Option<Value>> {
        use AccountProbe::*;
        let input = self.account_probe_request(probe, file, project)?;
        let limit = if matches!(probe, CodexModels | AntigravityModels) {
            MODEL_LIMIT
        } else {
            DEFAULT_LIMIT
        };
        self.send_account_probe(input, limit)
    }

    fn account_probe_request(
        &self,
        probe: AccountProbe,
        file: &Value,
        project: Option<&str>,
    ) -> Result<Value> {
        use AccountProbe::*;
        let codex_identity = &self.connection.codex;
        let codex_models_url;
        let (url, data) = match probe {
            CodexUsage => ("https://chatgpt.com/backend-api/wham/usage", None),
            CodexModels => {
                codex_models_url = format!(
                    "https://chatgpt.com/backend-api/codex/models?client_version={}",
                    codex_identity.version
                );
                (codex_models_url.as_str(), None)
            }
            AntigravityAccount => (
                "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
                Some(json!({"metadata": {"ideType": "ANTIGRAVITY"}})),
            ),
            AntigravityQuota => (
                "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary",
                Some(project.map_or_else(|| json!({}), |id| json!({"project": id}))),
            ),
            AntigravityModels => (
                "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
                Some(project.map_or_else(|| json!({}), |id| json!({"project": id}))),
            ),
        };
        let codex = matches!(probe, CodexUsage | CodexModels);
        ensure!(
            file["provider"] == if codex { "codex" } else { "antigravity" },
            "Subscription probe does not match account"
        );
        let index = file["auth_index"]
            .as_str()
            .filter(|id| !id.is_empty())
            .context("Subscription credential is unavailable")?;
        let mut headers = json!({
            "Authorization": "Bearer $TOKEN$",
            "Content-Type": "application/json",
            "User-Agent": if codex { codex_identity.user_agent.as_str() } else { antigravity_user_agent() },
        });
        if codex {
            headers["originator"] = json!("codex-tui");
            if let Some(account) = file["account_id"]
                .as_str()
                .or_else(|| file["id_token"]["chatgpt_account_id"].as_str())
            {
                headers["ChatGPT-Account-Id"] = json!(account);
            }
        }
        let mut input = json!({"url": url, "method": if data.is_some() { "POST" } else { "GET" }, "auth_index": index, "header": headers});
        if let Some(data) = data {
            input["data"] = json!(data.to_string());
        }
        Ok(input)
    }

    fn send_account_probe(&self, input: Value, limit: usize) -> Result<Option<Value>> {
        let envelope = self.json(
            Method::POST,
            "/requests/api-call",
            Some(input),
            limit * 2 + 64 * 1024,
        )?;
        if envelope["status_code"] == 401 {
            return Ok(None);
        }
        ensure!(
            envelope["status_code"]
                .as_u64()
                .is_some_and(|status| (200..300).contains(&status)),
            "Subscription account service is unavailable"
        );
        let body = envelope["body"]
            .as_str()
            .filter(|body| body.len() <= limit)
            .context("Invalid subscription account response")?;
        Ok(Some(serde_json::from_str(body).map_err(|_| {
            anyhow!("Invalid subscription account response")
        })?))
    }

    fn model_list(&self, path: &str) -> Result<Vec<Value>> {
        let body = self.json(Method::GET, path, None, MODEL_LIMIT)?;
        body["models"]
            .as_array()
            .cloned()
            .context("Invalid model router model list")
    }

    pub fn set_disabled(&self, name: &str, disabled: bool) -> Result<()> {
        self.json(
            Method::PATCH,
            "/credentials/status",
            Some(json!({"name": name, "disabled": disabled})),
            DEFAULT_LIMIT,
        )?;
        Ok(())
    }

    pub fn set_prefix(&self, name: &str, prefix: &str) -> Result<()> {
        self.json(
            Method::PATCH,
            "/credentials/fields",
            Some(json!({"name": name, "prefix": prefix})),
            DEFAULT_LIMIT,
        )?;
        Ok(())
    }

    pub fn set_extra_models(&self, name: &str, prefix: &str, models: Vec<Value>) -> Result<()> {
        self.json(
            Method::PATCH,
            "/credentials/fields",
            Some(json!({"name": name, "prefix": prefix, "extra_models": models})),
            DEFAULT_LIMIT,
        )?;
        Ok(())
    }

    pub fn aliases(&self, provider: SubscriptionProvider) -> Result<Vec<ModelAlias>> {
        let (status, pinned, bytes) = self.exchange(
            Method::GET,
            &format!("/config/oauth/model-alias/{}", provider.router_provider()),
            None,
            TIMEOUT,
            DEFAULT_LIMIT,
        )?;
        if status == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        check_status(status, pinned)?;
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("Invalid model router aliases"))
    }

    pub fn set_aliases(
        &self,
        provider: SubscriptionProvider,
        aliases: &[ModelAlias],
    ) -> Result<()> {
        self.json(
            Method::PUT,
            &format!("/config/oauth/model-alias/{}", provider.router_provider()),
            Some(json!(aliases)),
            DEFAULT_LIMIT,
        )?;
        Ok(())
    }

    fn json(&self, method: Method, path: &str, body: Option<Value>, limit: usize) -> Result<Value> {
        let (status, pinned, bytes) = self.exchange(method, path, body, TIMEOUT, limit)?;
        check_status(status, pinned)?;
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("Invalid model router response"))
    }

    fn exchange(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        timeout: Duration,
        limit: usize,
    ) -> Result<(StatusCode, bool, Bytes)> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            tokio::time::timeout(timeout, self.request(method, path, body, limit))
                .await
                .map_err(|_| anyhow!("Model router management request timed out"))?
        });
        runtime.shutdown_background();
        result
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        limit: usize,
    ) -> Result<(StatusCode, bool, Bytes)> {
        let port = self.connection.port;
        let socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .map_err(|_| anyhow!("Model router management connection failed"))?;
        let (mut sender, connection) = http1::handshake(TokioIo::new(socket))
            .await
            .map_err(|_| anyhow!("Model router management connection failed"))?;
        tokio::spawn(connection);
        let mut bearer =
            header::HeaderValue::from_str(&format!("Bearer {}", self.connection.management_key))
                .map_err(|_| anyhow!("Invalid model router management key"))?;
        bearer.set_sensitive(true);
        let data = body.map_or_else(Vec::new, |json| json.to_string().into_bytes());
        // The bundled v8 router registers this POST outside its version middleware.
        // Start and status still require VERSION, as does any explicit version here.
        let callback = method == Method::POST && path == OAUTH_CALLBACK;
        let request = Request::builder()
            .method(method)
            .uri(format!("/v8/management{path}"))
            .header(header::HOST, format!("127.0.0.1:{port}"))
            .header(header::AUTHORIZATION, bearer)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONNECTION, "close")
            .body(Full::new(Bytes::from(data)))?;
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| anyhow!("Model router management connection failed"))?;
        let status = response.status();
        let pinned = response
            .headers()
            .get("x-cpa-version")
            .map_or(callback, |value| value == VERSION);
        if !status.is_success() || !pinned {
            return Ok((status, pinned, Bytes::new()));
        }
        let bytes = Limited::new(response.into_body(), limit)
            .collect()
            .await
            .map_err(|_| anyhow!("Invalid or oversized model router response"))?
            .to_bytes();
        Ok((status, pinned, bytes))
    }
}

#[derive(Clone, Copy)]
pub(crate) enum AccountProbe {
    CodexUsage,
    CodexModels,
    AntigravityAccount,
    AntigravityQuota,
    AntigravityModels,
}

pub(crate) fn antigravity_user_agent() -> &'static str {
    static USER_AGENT: LazyLock<String> = LazyLock::new(|| {
        let mut paths = Vec::new();
        if cfg!(target_os = "macos") {
            let app_plist = Path::new("Applications/Antigravity.app/Contents/Info.plist");
            paths.push(Path::new("/").join(app_plist));
            if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
                paths.push(PathBuf::from(home).join(app_plist));
            }
        }
        antigravity_user_agent_from_plists(&paths)
    });
    &USER_AGENT
}

fn antigravity_user_agent_from_plists(paths: &[PathBuf]) -> String {
    static VERSION_KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"<key>CFBundleShortVersionString</key>\s*<string>([^<]+)</string>").unwrap()
    });
    let os = match std::env::consts::OS {
        "macos" => "darwin",
        value => value,
    };
    let arch = client_arch();
    let detected = paths.iter().find_map(|path| {
        let xml = fs::read_to_string(path).ok()?;
        let version = VERSION_KEY.captures(&xml)?.get(1)?.as_str();
        parse_semver(version).map(str::to_owned)
    });
    if let Some(version) =
        detected.filter(|version| compare_semver(version, ANTIGRAVITY_FALLBACK_VERSION).is_gt())
    {
        format!("antigravity/hub/{version} (aidev_client; os_type={os}; arch={arch})")
    } else {
        format!(
            "antigravity/hub/{ANTIGRAVITY_FALLBACK_VERSION} (aidev_client; os_type={os}; arch={arch}; cl={ANTIGRAVITY_FALLBACK_CL})"
        )
    }
}

fn query(path: &str, key: &str, value: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair(key, value)
        .finish();
    format!("{path}?{query}")
}

fn check_status(status: StatusCode, pinned: bool) -> Result<()> {
    ensure!(pinned, "Model router version does not match {VERSION}");
    if !status.is_success() {
        return Err(
            anyhow!(status).context(format!("Model router management request failed ({status})"))
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use super::*;
    use crate::model_router::config::{self, CodexClientIdentity};

    #[test]
    fn codex_probes_and_inference_use_the_same_identity() -> Result<()> {
        let connection = RouterConnection {
            port: 0,
            generation: 0,
            client_key: "test".into(),
            management_key: "test".into(),
            proxy: None,
            codex: Arc::new(CodexClientIdentity::from_probe(
                &BTreeMap::from([
                    ("TERM_PROGRAM".into(), "FixtureTerminal".into()),
                    ("TERM_PROGRAM_VERSION".into(), "2.0".into()),
                ]),
                Some("codex-cli 0.198.0"),
                Some("15.6"),
            )),
        };
        let client = ManagementClient::new(&connection);
        let file = json!({"provider": "codex", "auth_index": "fixture"});
        let models = client.account_probe_request(AccountProbe::CodexModels, &file, None)?;
        let usage = client.account_probe_request(AccountProbe::CodexUsage, &file, None)?;
        let directory = tempfile::tempdir()?;
        let router = config::prepare(directory.path())?;
        router.write_config(0, None, &BTreeMap::new(), &connection.codex)?;
        let config: Value = serde_json::from_slice(&fs::read(router.path.join("config.json"))?)?;
        let user_agent = models["header"]["User-Agent"].as_str().unwrap();
        assert_eq!(
            models["url"],
            "https://chatgpt.com/backend-api/codex/models?client_version=0.198.0"
        );
        assert!(user_agent.starts_with("codex-tui/0.198.0 ("));
        assert!(user_agent.ends_with(" FixtureTerminal/2.0 (codex-tui; 0.198.0)"));
        assert_eq!(usage["header"]["User-Agent"], user_agent);
        assert_eq!(
            config["oauth"]["providers"]["codex"]["header-defaults"]["user-agent"],
            user_agent
        );
        Ok(())
    }

    #[test]
    fn antigravity_user_agent_detects_plist_version_in_path_order() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let first = directory.path().join("system.plist");
        let second = directory.path().join("user.plist");
        let paths = [first.clone(), second.clone()];
        let write_version = |path: &Path, version: &str| {
            fs::write(
                path,
                format!(
                    "<plist><dict><key>CFBundleShortVersionString</key>\n <string>{version}</string></dict></plist>"
                ),
            )
        };
        let fallback = antigravity_user_agent_from_plists(&[]);
        assert!(fallback.starts_with("antigravity/hub/2.29.0 ("));
        assert!(fallback.ends_with("; cl=1013060670)"));
        assert_eq!(antigravity_user_agent_from_plists(&paths), fallback);

        write_version(&second, "2.35.1")?;
        let detected = antigravity_user_agent_from_plists(&paths);
        assert!(detected.starts_with("antigravity/hub/2.35.1 (aidev_client; os_type="));
        assert!(!detected.contains("cl="));
        write_version(&first, "2.29.0")?;
        assert_eq!(antigravity_user_agent_from_plists(&paths), fallback);
        fs::write(first, "<plist><dict/></plist>")?;
        assert_eq!(antigravity_user_agent_from_plists(&paths), detected);
        Ok(())
    }
}
