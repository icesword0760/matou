//! A connection-local capability, not a model catalog or an account cache.
use super::*;
use crate::host::provider_model_discovery::{DIRECT_ENDPOINT, FLASH};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Default)]
pub(super) enum Images {
    #[default]
    Off,
    AwaitUser,
    AwaitInit,
    Checking(Receiver<bool>),
    Granted(Uuid),
}

impl ClaudeAdapter {
    pub(crate) fn direct_token(launch: &ClaudeLaunch) -> Option<&str> {
        // Managed launches use separate flag/value pairs. Reject settings,
        // alternate transports, extra positional arguments and model overrides.
        let mut args = launch.args.iter().map(|s| s.to_str());
        if args.next() != Some(Some("--model")) || args.next() != Some(Some(FLASH)) {
            return None;
        }
        while let Some(arg) = args.next() {
            match arg? {
                "--effort" | "--permission-mode"
                    if args.next()??.chars().all(|c| c.is_ascii_alphabetic()) => {}
                "--dangerously-skip-permissions" => {}
                _ => return None,
            }
        }
        let mut token = None;
        let mut endpoint = false;
        for (key, value) in &launch.env {
            match key.to_str()?.to_ascii_uppercase().as_str() {
                "ANTHROPIC_BASE_URL" if !endpoint && value == DIRECT_ENDPOINT => endpoint = true,
                "ANTHROPIC_AUTH_TOKEN" if token.is_none() => token = Some(value.to_str()?),
                "ANTHROPIC_BASE_URL"
                | "ANTHROPIC_AUTH_TOKEN"
                | "ANTHROPIC_API_KEY"
                | "ANTHROPIC_CUSTOM_HEADERS"
                | "ANTHROPIC_MODEL"
                | "CLAUDE_CODE_OAUTH_TOKEN"
                | "CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR"
                | "CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR"
                | "CLAUDE_CODE_USE_BEDROCK"
                | "CLAUDE_CODE_USE_VERTEX"
                | "CLAUDE_CODE_USE_FOUNDRY"
                | "HTTPS_PROXY"
                | "HTTP_PROXY"
                | "ALL_PROXY" => return None,
                _ => {}
            }
        }
        token.filter(|s| endpoint && !s.is_empty() && s.bytes().all(|b| (0x21..=0x7e).contains(&b)))
    }

    pub(super) fn arm_images(&mut self, reply: &Value) {
        if self.launch.inherit_env
            || self._subscriptions.as_ref().is_some_and(|lease| !lease.targets.is_empty())
            || Self::direct_token(&self.launch).is_none()
            || reply["account"]
                != json!({"tokenSource":"ANTHROPIC_AUTH_TOKEN","apiProvider":"firstParty"})
            || reply["current_permission_mode"] != "default"
            || reply["models"].as_array().is_none_or(|models| {
                !models.iter().any(|entry| {
                    entry["resolvedModel"] == FLASH
                        || entry["value"] == FLASH && entry.get("resolvedModel").is_none()
                })
            })
        {
            return;
        }
        self.images = Images::AwaitUser;
    }

    pub(super) fn observe_images(&mut self, frame: &Value, discover: fn(&str) -> Option<bool>) {
        if matches!(self.images, Images::Off) {
            return;
        }
        let init = frame["subtype"] == "init";
        if self.writes_revoked
            || self.shutdown_signal.requested()
            || self.model_source.is_none()
            || frame.get("account").is_some()
            || frame.get("model").is_some_and(|m| m != FLASH)
            || frame.get("apiKeySource").is_some_and(|s| s != "none")
            || init
                && (frame["session_id"] != self.session_id
                    || frame["model"] != FLASH
                    || frame["apiKeySource"] != "none"
                    || !frame["parent_tool_use_id"].is_null()
                    || frame["isReplay"] == true
                    || self.permission.is_none())
        {
            self.images = Images::Off;
            return;
        }
        if !init || !matches!(self.images, Images::AwaitInit) || self.turn_id.is_none() {
            return;
        }
        self.check_image_catalog(discover);
    }

    // get_settings is a correlated control response on the newly initialized
    // process. It reads the applied model without posting a synthetic turn.
    pub(super) fn applied_image_model(&mut self, model: &str, discover: fn(&str) -> Option<bool>) {
        if model != FLASH {
            self.images = Images::Off;
        } else if matches!(self.images, Images::AwaitUser)
            && self.permission.is_some() && !self.session_id.is_empty()
            && !self.writes_revoked && self.model_source.is_some() && !self.shutdown_signal.requested()
        {
            self.check_image_catalog(discover);
        }
    }

    fn check_image_catalog(&mut self, discover: fn(&str) -> Option<bool>) {
        let Some(token) = Self::direct_token(&self.launch).map(str::to_owned) else {
            return;
        };
        let (tx, rx) = mpsc::sync_channel(1);
        // Dropping this receiver invalidates even a late successful response.
        self.images = Images::Checking(rx);
        let _ = std::thread::Builder::new()
            .name("claude-image-model".into())
            .spawn(move || {
                let _ = tx.send(discover(&token) == Some(true));
            });
    }

    pub(super) fn poll_images(&mut self) {
        if let Images::Checking(rx) = &self.images {
            self.images = match rx.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(true) if !self.writes_revoked && self.model_source.is_some() => {
                    Images::Granted(Uuid::new_v4())
                }
                _ => Images::Off,
            };
        }
    }
}

#[test]
fn direct_flash_connection_evidence_is_revocable() {
    let launch = ClaudeLaunch {
        executable: "not-started".into(),
        inherit_env: false,
        args: vec!["--model".into(), FLASH.into()],
        env: [
            ("ANTHROPIC_BASE_URL".into(), DIRECT_ENDPOINT.into()),
            ("ANTHROPIC_AUTH_TOKEN".into(), "offline-only".into()),
        ]
        .into(),
    };
    for (key, value) in [
        ("ANTHROPIC_API_KEY", "duplicate"),
        ("https_proxy", "proxy"),
        ("ANTHROPIC_BASE_URL", "https://proxy.invalid/anthropic"),
        ("ANTHROPIC_AUTH_TOKEN", ""),
    ] {
        let mut other = launch.clone();
        other.env.insert(key.into(), value.into());
        assert!(ClaudeAdapter::direct_token(&other).is_none());
    }
    let mut a = ClaudeAdapter::new(
        launch,
        StartSpec {
            provider: ProviderId::Claude,
            generation: 3,
            card_id: "c".into(),
            cwd: ".".into(),
        },
    );
    let reply = json!({"models":[{"value":FLASH}],"current_permission_mode":"default",
        "account":{"apiProvider":"firstParty","tokenSource":"ANTHROPIC_AUTH_TOKEN"}});
    let mut wrong = reply.clone();
    wrong["account"]["extra"] = json!(true);
    a.arm_images(&wrong);
    assert!(matches!(a.images, Images::Off));
    a.arm_images(&reply);
    assert!(matches!(a.images, Images::AwaitUser));
    a.model_source = Some("matched".into());
    a.session_id = "s".into();
    let initial = a.material_scope();
    let init = json!({"subtype":"init","session_id":"s","model":FLASH,"apiKeySource":"none","permissionMode":"default"});
    a.permission = claude_permission(&init, "permissionMode");
    a.applied_image_model(FLASH, |_| Some(true));
    assert!(matches!(a.images, Images::Checking(_)));
    a.applied_image_model("other", |_| Some(true));
    assert!(matches!(a.images, Images::Off));
    a.arm_images(&reply);
    a.observe_images(&init, |_| Some(true));
    assert!(matches!(a.images, Images::AwaitUser));
    a.turn_id = Some("ordinary-user-turn".into());
    for (key, value) in [
        ("isReplay", json!(true)),
        ("session_id", json!("other")),
        ("apiKeySource", json!("apiKey")),
        ("model", json!("other")),
        ("parent_tool_use_id", json!("tool")),
    ] {
        let mut bad = init.clone();
        bad[key] = value;
        a.images = Images::AwaitInit;
        a.observe_images(&bad, |_| Some(true));
        assert!(matches!(a.images, Images::Off));
    }
    for declaration in [None, Some(false), Some(true)] {
        a.images = Images::AwaitInit;
        let probe: fn(&str) -> Option<bool> = match declaration {
            None => |_| None,
            Some(false) => |_| Some(false),
            Some(true) => |_| Some(true),
        };
        a.observe_images(&init, probe);
        assert_eq!(initial, a.material_scope());
        let deadline = Instant::now() + Duration::from_secs(2);
        while matches!(a.images, Images::Checking(_)) {
            assert!(Instant::now() < deadline);
            a.poll_images();
            std::thread::yield_now();
        }
        assert_eq!(
            matches!(a.images, Images::Granted(_)),
            declaration == Some(true)
        );
    }
    assert!(a.material_scope().starts_with("claude-flash-images:"));
    a.observe_activity(&json!({"session_id":"s","subtype":"status","model":"deepseek-v4-pro"}));
    assert!(!a.material_scope().starts_with("claude-flash-images:"));
    let (tx, rx) = mpsc::channel();
    a.images = Images::Checking(rx);
    a.observe_activity(&json!({"session_id":"s","subtype":"status","account":{}}));
    assert!(tx.send(true).is_err());
}
