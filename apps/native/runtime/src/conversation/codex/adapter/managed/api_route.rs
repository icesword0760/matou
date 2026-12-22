use super::*;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ApiRoute(pub(super) [u8; 32]);

use sha2::{Digest, Sha256};
use std::ffi::OsStr;

// Keep the accepted shape intentionally small. In particular, don't accept a
// token in a URL, URL normalization tricks, or cleartext outside loopback.
fn trusted_endpoint(raw: &str) -> bool {
    // DeepSeek's native Responses API uses the origin itself as its base.
    // The endpoint alone grants no media capability. The connected server
    // must also declare the exact model and its input modalities.
    if matches!(raw, "https://api.deepseek.com" | "https://api.deepseek.com/") {
        return true;
    }
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    url.as_str() == raw
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && matches!(url.path(), "/v1" | "/v1/")
        && url.port() != Some(0)
        && match url.scheme() {
            "https" => url.host().is_some(),
            "http" => matches!(url.host_str(), Some("127.0.0.1" | "[::1]")) && url.port().is_some(),
            _ => false,
        }
}

pub(super) fn explicit_api(account: &Value) -> bool {
    account.as_object().is_some_and(|fields| fields.len() == 4)
        && account["requiresOpenaiAuth"] == false
        && ["account", "userId", "workspaceRouting"]
            .iter()
            .all(|key| account.get(*key) == Some(&Value::Null))
}

impl ManagedCodex {
    pub(super) fn api_route(
        &self,
        account: &Value,
        config: &Value,
        thread: &Value,
        spec: &StartSpec,
        generation: Option<u64>,
    ) -> Option<ApiRoute> {
        // The controller assigns a new generation on every worker start. The
        // frozen launch spec predates that assignment; bind to the live attach.
        let bound = self.state.try_lock().ok()?.generation.unwrap_or(self.spec.generation);
        if spec.provider != self.spec.provider || spec.card_id != self.spec.card_id
            || spec.cwd != self.spec.cwd || spec.generation != bound || generation != Some(bound) || !explicit_api(account)
        {
            return None;
        }
        let provider = config["model_provider"].as_str()?;
        if provider.is_empty()
            || provider.eq_ignore_ascii_case("openai")
            || thread["modelProvider"] != provider
            || !provider
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return None;
        }
        let route = config["model_providers"].get(provider)?.as_object()?;
        // Unknown provider extensions may replace the authorization header.
        for (field, value) in route {
            match field.as_str() {
                "name" | "base_url" | "env_key" | "wire_api" | "env_key_instructions"
                    if value.is_string() =>
                {
                    ()
                }
                "requires_openai_auth" if value == false => (),
                "request_max_retries"
                | "stream_max_retries"
                | "stream_idle_timeout_ms"
                | "websocket_connect_timeout_ms"
                    if value.is_u64() =>
                {
                    ()
                }
                "supports_websockets" | "supports_standalone_web_search" if value.is_boolean() => (),
                "capabilities"
                    if value.as_object().is_some_and(|caps| {
                        caps.iter().all(|(k, v)| {
                            v.is_null()
                                || (k == "remote_compaction"
                                    && matches!(v.as_str(), Some("unsupported" | "supported")))
                        })
                    }) =>
                {
                    ()
                }
                _ if value.is_null() && field != "requires_openai_auth" => (),
                _ => return None,
            }
        }
        if [
            "auth",
            "api_key",
            "experimental_bearer_token",
            "http_headers",
            "env_http_headers",
            "openai_base_url",
            "forced_login_method",
            "forced_chatgpt_workspace_id",
            "profile",
        ]
        .iter()
        .any(|k| !config[*k].is_null())
        {
            return None;
        }
        let endpoint = route.get("base_url")?.as_str()?;
        let key = route.get("env_key")?.as_str()?;
        let protocol = route.get("wire_api")?.as_str()?;
        if protocol != "responses"
            || !trusted_endpoint(endpoint)
            || !key.starts_with(|c: char| c.is_ascii_uppercase())
            || !key
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            return None;
        }
        let env = &self.launch.env;
        if env.keys().filter_map(|k| k.to_str()).any(|k| {
            k != key
                && (k.eq_ignore_ascii_case(key)
                    || matches!(
                        k.to_ascii_uppercase().as_str(),
                        "OPENAI_API_KEY" | "CODEX_API_KEY" | "OPENAI_BASE_URL" | "CODEX_AUTH_TOKEN"
                    ))
        }) {
            return None;
        }
        let credential = env.get(OsStr::new(key))?.to_str()?;
        if credential.is_empty() || !credential.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        // A card can start only one listener. Its random, memory-only salt
        // makes this equality witness unusable across listener lifetimes.
        let mut digest = Sha256::new();
        digest.update(self.route_salt.as_bytes());
        for field in [provider, endpoint, key, protocol, credential] {
            digest.update((field.len() as u64).to_be_bytes());
            digest.update(field.as_bytes());
        }
        Some(ApiRoute(digest.finalize().into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a native Codex CLI with an isolated test root; no model request"]
    fn managed_private_api_before_detach() {
        use crate::conversation::Adapter;
        let (mut launch, home, root) = crate::conversation::codex::process::isolated_launch();
        let config = r#"model_provider = "matou-local"
model = "deepseek-chat"
sandbox_mode = "read-only"
[model_providers.matou-local]
name = "Local synthetic provider"
base_url = "http://127.0.0.1:1/v1"
env_key = "EXAMPLE_API_KEY"
wire_api = "responses"
"#;
        std::fs::write(home.path().join("config.toml"), config).unwrap();
        launch.env.insert("EXAMPLE_API_KEY".into(), "synthetic".into());
        let spec = StartSpec {
            provider: ProviderId::Codex,
            generation: 0,
            cwd: home.path().to_owned(),
            card_id: "isolated-local".into(),
        };
        let (mut client, service) = CodexAdapter::managed(launch, spec.clone(), root);
        // Mirror SessionController::open: the launch plan predates the run ID.
        client.set_generation(1);
        let id = client.start(StartSpec { generation: 1, ..spec }).expect("start isolated local thread");
        client.rpc("thread/inject_items", json!({"threadId":id,"items":[{
            "type":"message","role":"user","content":[{"type":"input_text","text":"offline sample"}]
        }]}), Duration::from_secs(3), "seed_timeout").unwrap();
        assert!(service.active());
        let facts = client.evidence().unwrap_or_else(|error| panic!("preflight: {}",error.code));
        assert!(matches!(facts.route, Route::Api(_)));
        assert_eq!(client.preflight_detach().unwrap().id, id);
        client.shutdown().unwrap();
        let mut other = CodexAdapter::attach_card(service);
        other.set_generation(2);
        assert_eq!(other.resume(id.clone()).unwrap(), id);
        other.shutdown().unwrap();
    }

    fn card(key: &str) -> Arc<ManagedCodex> {
        let mut launch = CodexLaunch::default();
        launch.env.insert("EXAMPLE_API_KEY".into(), key.into());
        let spec = StartSpec {
            card_id: "c".into(),
            provider: ProviderId::Codex,
            generation: 7,
            cwd: "project".into(),
        };
        CodexAdapter::managed(launch, spec, "root".into()).1
    }

    fn sample() -> Value {
        json!({"account":{"account":null,"userId":null,"requiresOpenaiAuth":false,"workspaceRouting":null},
            "config":{"model_provider":"local-only","model_providers":{"local-only":{
                "name":"Local test","base_url":"http://127.0.0.1:8317/v1","env_key":"EXAMPLE_API_KEY","wire_api":"responses"}}},
            "thread":{"id":"t","modelProvider":"local-only"}})
    }

    fn proof(card: &ManagedCodex, v: &Value) -> Option<ApiRoute> {
        card.api_route(
            &v["account"],
            &v["config"],
            &v["thread"],
            &card.spec,
            Some(7),
        )
    }

    #[test]
    fn official_root_is_a_distinct_destination_and_does_not_admit_other_origins() {
        let card = card("fixture");
        let mut v = sample();
        let original = proof(&card, &v).unwrap();
        for (endpoint, valid) in [
            ("https://api.deepseek.com/", true), ("https://api.deepseek.com", true),
            ("http://api.deepseek.com/", false), ("https://api.deepseek.com/anthropic", false),
            ("https://api.deepseek.com.example.org/", false), ("https://example.org/", false),
        ] {
            v["config"]["model_providers"]["local-only"]["base_url"] = json!(endpoint);
            let result = proof(&card, &v);
            assert_eq!(result.is_some(), valid, "{endpoint}");
            assert!(result.as_ref() != Some(&original));
        }
    }

    #[test]
    fn api_reattach_requires_same_service_generation_endpoint_and_frozen_value() {
        let mut listener = card("fixture");
        let mut v = sample();
        let source = proof(&listener, &v).expect("explicit API route");
        assert!(proof(&listener, &v).unwrap() == source);
        assert!(proof(&card("fixture"), &v).unwrap() != source);
        assert!(
            listener
                .api_route(
                    &v["account"],
                    &v["config"],
                    &v["thread"],
                    &listener.spec,
                    Some(8)
                )
                .is_none()
        );
        let mut other = listener.spec.clone();
        other.card_id = "other".into();
        assert!(
            listener
                .api_route(&v["account"], &v["config"], &v["thread"], &other, Some(7))
                .is_none()
        );
        v["config"]["model_providers"]["local-only"]["base_url"] =
            json!("http://127.0.0.1:8318/v1");
        assert!(proof(&listener, &v).unwrap() != source);
        let env = &mut Arc::get_mut(&mut listener).unwrap().launch.env;
        env.insert("EXAMPLE_API_KEY".into(), "changed".into());
        assert!(proof(&listener, &sample()).unwrap() != source);
        Arc::get_mut(&mut listener).unwrap().launch.env.clear();
        assert!(proof(&listener, &sample()).is_none());
        assert!(proof(&card("  "), &sample()).is_none());
    }

    #[test]
    fn api_ignores_only_typed_capabilities_in_the_native_provider_record() {
        let listener = card("fixture");
        let mut v = sample();
        let baseline = proof(&listener, &v).unwrap();
        let provider = &mut v["config"]["model_providers"]["local-only"];
        provider["requires_openai_auth"] = json!(false);
        provider["supports_websockets"] = json!(false);
        provider["supports_standalone_web_search"] = json!(false);
        assert!(proof(&listener, &v) == Some(baseline));
        v["config"]["model_providers"]["local-only"]["supports_standalone_web_search"] = json!("false");
        assert!(proof(&listener, &v).is_none());
    }

    #[test]
    fn api_background_started_during_probe_blocks_handoff() {
        let listener = card("fixture");
        let route = Route::Api(proof(&listener, &sample()).unwrap());
        let quiet = json!({"data":[],"nextCursor":null});
        assert!(empty_page(&quiet));
        assert!(route.confirm_background(|| Ok(quiet)).is_ok());
        assert!(
            route
                .confirm_background(|| Ok(json!({"data":[{"id":"job"}],"nextCursor":null})))
                .is_err()
        );
        assert!(route.confirm_background(|| Err(unverified())).is_err());
    }

    #[test]
    fn api_reattach_cannot_reuse_release_after_failed_live_confirmation() {
        let listener = card("fixture");
        let mut client = CodexAdapter::attach_card(listener.clone());
        let reply = json!({"thread":{"id":"t","cwd":"project","modelProvider":"local-only"},
            "cwd":"project","model":"test","modelProvider":"local-only","reasoningEffort":null,
            "sandbox":{"type":"readOnly","networkAccess":false},
            "approvalPolicy":"untrusted","approvalsReviewer":"user"});
        client.managed.as_mut().unwrap().checked = Some(Evidence {
            readback: Readback::parse(&reply, "t", &listener.spec.cwd).unwrap(),
            route: Route::Api(proof(&listener, &sample()).unwrap()),
        });
        client.record_release().unwrap();
        let mut next = CodexAdapter::attach_card(listener);
        // No live transport: even a valid source cannot stand in for a target.
        assert!(next.verify_attach().is_err());
        assert_eq!(
            next.verify_attach().unwrap_err().code,
            "private_source_unverified"
        );
    }

    #[test]
    fn api_rejects_ambiguous_frozen_environment() {
        for key in [
            "OPENAI_API_KEY",
            "CODEX_API_KEY",
            "OPENAI_BASE_URL",
            "example_api_key",
        ] {
            let mut listener = card("fixture");
            Arc::get_mut(&mut listener)
                .unwrap()
                .launch
                .env
                .insert(key.into(), "other".into());
            assert!(proof(&listener, &sample()).is_none());
        }
    }

    #[test]
    fn api_refuses_incomplete_or_mixed_routes() {
        let listener = card("fixture");
        for (path, fields) in [
            (
                "/account",
                &[
                    "account",
                    "requiresOpenaiAuth",
                    "userId",
                    "workspaceRouting",
                ][..],
            ),
            ("/config", &["model_provider", "model_providers"]),
            (
                "/config/model_providers/local-only",
                &["base_url", "env_key", "wire_api"],
            ),
            ("/thread", &["modelProvider"]),
        ] {
            for field in fields {
                let mut v = sample();
                v.pointer_mut(path)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove(*field);
                assert!(proof(&listener, &v).is_none(), "{field}");
            }
        }
        for (path, value) in [
            ("/account/account", json!({"type":"chatgpt"})),
            ("/account/requiresOpenaiAuth", json!(true)),
            ("/account/userId", json!("u")),
            ("/account/workspaceRouting", json!({"chatgptAccountId":"w"})),
            ("/thread/modelProvider", json!("other")),
            ("/config/model_provider", json!("other")),
        ] {
            let mut v = sample();
            *v.pointer_mut(path).unwrap() = value;
            assert!(proof(&listener, &v).is_none(), "{path}");
        }
        for (key, value) in [
            ("auth", json!({"command":"other"})),
            ("requires_openai_auth", json!(true)),
            ("experimental_bearer_token", json!("override")),
            ("env_http_headers", json!({"Authorization":"OTHER"})),
            ("http_headers", json!({"X-Key":"x"})),
            ("query_params", json!({"key":"x"})),
            ("wire_api", json!("chat")),
            ("base_url", json!("http://example.org/v1")),
            ("base_url", json!("https://user@example.org/v1")),
            ("base_url", json!("http://127.0.0.1:8317/v1?key=x")),
        ] {
            let mut v = sample();
            v["config"]["model_providers"]["local-only"][key] = value;
            assert!(proof(&listener, &v).is_none(), "{key}");
        }
    }
}
