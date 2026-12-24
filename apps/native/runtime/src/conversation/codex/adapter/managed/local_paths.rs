//! Exclusive adapter side of path verification. Do not call on the owner
//! poll loop: evidence uses the live connection, not the launch metadata.
use super::*;
use crate::conversation::composer::materials::Target;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct PathDestination {
    revoked: AtomicBool,
    listener: std::sync::Weak<ManagedCodex>,
    generation: u64,
    scope: String,
    evidence: Evidence,
    pub(crate) images: bool,
}

// A settings fallback or a similarly named model is not a media declaration.
fn image_catalog(entries: &[Value], model: &str, provider: &str) -> bool {
    let mut matches = entries.iter().filter(|row| row["model"] == model);
    let Some(row) = matches.next() else { return false };
    matches.next().is_none() && row["hidden"] == false
        && row.get("modelProvider").is_none_or(|p| p == provider)
        && row["inputModalities"].as_array().is_some_and(|modes| {
            modes.iter().all(Value::is_string) && modes.iter().any(|mode| mode == "image")
        })
}

// A partial read policy may hide nested entries even under the cwd. Do not
// advertise an unfiltered workspace unless the native policy permits it.
fn workspace_readable(policy: &Value) -> bool {
    if *policy == crate::protocol::CodexProfile::Unrestricted.policy() {
        return true;
    }
    let Some(fields) = policy.as_object() else {
        return false;
    };
    if !policy["networkAccess"].is_boolean() {
        return false;
    }
    // Codex 0.169.1's native ReadOnlySandboxPolicy has exactly these two
    // fields. This permits only a user-confirmed path literal in the verified
    // local cwd. It is not a claim of full access or a grant to read bytes.
    if policy["type"] == "readOnly" && fields.len() == 2 && policy["networkAccess"] == false {
        return true;
    }
    let access = match policy["type"].as_str() {
        Some("readOnly") => "access",
        Some("workspaceWrite") => "readOnlyAccess",
        _ => return false,
    };
    fields.keys().all(|k| {
        matches!(k.as_str(), "type" | "networkAccess")
            || k == access
            || (access == "readOnlyAccess"
                && matches!(
                    k.as_str(),
                    "writableRoots" | "excludeTmpdirEnvVar" | "excludeSlashTmp"
                ))
    }) && policy[access] == json!({"type":"fullAccess"})
}

#[cfg(test)]
static PROBES: std::sync::Mutex<Vec<PathBuf>> = std::sync::Mutex::new(Vec::new());

impl CodexAdapter {
    #[cfg(test)]
    pub(crate) fn test_path_probes(root: &Path) -> usize {
        PROBES
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.as_path() == root)
            .count()
    }
    pub(crate) fn probe_path_destination(&mut self) -> Option<PathDestination> {
        self.probe_destination(true)
    }
    fn path_probe_timeout(&self) -> Duration {
        self.control_timeout.min(Duration::from_secs(6))
    }

    fn probe_destination(&mut self, check_images: bool) -> Option<PathDestination> {
        #[cfg(test)]
        PROBES.lock().unwrap().push(self.spec.cwd.clone());
        if !self.skill_session || self.managed.is_none() || self.shutdown_signal.requested() {
            return None;
        }
        let generation = self.generation?;
        let scope = self.material_scope();
        let probe_timeout = self.path_probe_timeout();
        // Never leave the worker waiting for the handoff timeout on a menu read,
        // while allowing enough room for proxy-routed account/read handshakes.
        self.path_deadline = Some(Instant::now() + probe_timeout);
        let result = self.evidence();
        self.path_deadline = None;
        let evidence = result.ok()?;
        let facts = &evidence.readback.facts;
        let mut overrides = json!({});
        self.permissions.apply(&mut overrides, true);
        if scope != self.material_scope()
            || generation != self.spec.generation
            || !workspace_readable(&evidence.readback.sandbox)
            || self
                .model
                .as_ref()
                .is_some_and(|m| Some(m) != facts.model.as_ref())
            || overrides != json!({})
        {
            return None;
        }
        // Only the already attached service can supply this catalog. Keep path
        // disclosure independent of missing/unsupported model metadata.
        self.path_deadline = Some(Instant::now() + probe_timeout);
        let is_subscription = matches!(evidence.route, Route::Subscription(_));
        let images = check_images && facts.route.as_deref().is_some_and(|provider| {
            self.fetch_provider_models(Some(provider)).map_or(is_subscription, |rows| {
                facts.model.as_deref().is_some_and(|model| {
                    image_catalog(&rows, model, provider)
                        || (is_subscription
                            && !rows.iter().any(|row| {
                                row["model"] == model
                                    && row["inputModalities"] == json!(["text"])
                            }))
                })
            })
        });
        self.path_deadline = None;
        if scope != self.material_scope() || self.shutdown_signal.requested() { return None; }
        let service = &self.managed.as_ref()?.card;
        let dest = PathDestination {
            revoked: AtomicBool::new(false),
            listener: Arc::downgrade(service),
            generation,
            scope,
            evidence,
            images,
        };
        dest.matches(service, &self.spec.card_id, generation, self.thread().ok()?)
            .then_some(dest)
    }
}
impl PathDestination {
    #[cfg(test)]
    pub(crate) fn disconnected_fixture(id: String, generation: u64, scope: String) -> Self {
        Self {
            revoked: AtomicBool::new(false),
            listener: std::sync::Weak::new(),
            generation,
            scope,
            images: false,
            evidence: Evidence {
                route: Route::Api(api_route::ApiRoute([1; 32])),
                readback: Readback {
                    facts: RestoreFacts::launch(
                        ProviderId::Codex,
                        id,
                        Some("offline".into()),
                        None,
                    ),
                    sandbox: json!({"type":"readOnly","networkAccess":false}),
                },
            },
        }
    }

    pub(crate) fn scope(&self) -> &str {
        &self.scope
    }

    pub(crate) fn target(&self, user: String, workspace: String) -> Option<(Target, PathBuf)> {
        let fingerprint: String = match &self.evidence.route {
            Route::Api(route) => route.0.iter().map(|b| format!("{b:02x}")).collect(),
            Route::Subscription(fields) => {
                use sha2::{Digest, Sha256};
                let mut hash = Sha256::new();
                for field in fields {
                    hash.update(Sha256::digest(field.as_bytes()));
                }
                hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
            }
        };
        let facts = &self.evidence.readback.facts;
        let provider = facts.route.as_deref()?;
        let model = facts.model.as_deref()?;
        if model.chars().any(char::is_control) || model.len() > 128 {
            return None;
        }
        let listener = self.listener.upgrade()?;
        let target = Target {
            user,
            workspace,
            card: listener.spec.card_id.clone(),
            session: facts.id.clone(),
            provider: ProviderId::Codex,
            account: fingerprint.clone(),
            route: format!("{fingerprint}:{}:{}:{model}", self.generation, self.scope),
            label: format!("{provider} · {model}"),
        };
        Some((target, listener.spec.cwd.clone()))
    }
    pub(crate) fn matches(
        &self,
        listener: &Arc<ManagedCodex>,
        card: &str,
        generation: u64,
        thread: &str,
    ) -> bool {
        !self.revoked.load(Ordering::Acquire)
            && self.listener.ptr_eq(&Arc::downgrade(listener))
            && listener.spec.card_id == card
            && generation == self.generation
            && self.evidence.readback.facts.id == thread
            && listener.state.try_lock().is_ok_and(|s| {
                s.service.is_some()
                    && !s.proxy_stopped
                    && s.generation == Some(generation)
                    && s.id.as_deref() == Some(thread)
            })
    }
    pub(crate) fn verify_before_write(&self, client: &mut CodexAdapter, images: bool) -> bool {
        let valid = !self.revoked.load(Ordering::Acquire)
            && self.scope == client.material_scope()
            && (!images || self.images)
            && client.probe_destination(images).is_some_and(|live| {
                self.listener.ptr_eq(&live.listener)
                    && self.generation == live.generation
                    && self.scope == live.scope
                    && self.evidence == live.evidence
                    && (!images || live.images)
            })
            && !client.shutdown_signal.requested();
        if !valid {
            self.revoked.store(true, Ordering::Release);
        }
        valid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_catalog_requires_unique_visible_current_entry() {
        let entry = json!({"model":"active","hidden":false,"inputModalities":["text","image"]});
        assert!(image_catalog(&[entry.clone()], "active", "service"));
        assert!(!image_catalog(&[entry.clone()], "other", "service"));
        assert!(!image_catalog(&[entry.clone(),entry.clone()], "active", "service"));
        for (key, value) in [("modelProvider",json!("other")), ("hidden",json!(true)),
            ("inputModalities",json!(["text"])), ("inputModalities",Value::Null)] {
            let mut bad = entry.clone();
            bad[key] = value;
            assert!(!image_catalog(&[bad], "active", "service"));
        }
    }
    #[test]
    fn local_path_read_policy_requires_known_visibility() {
        assert!(workspace_readable(&json!({"type":"readOnly","networkAccess":false})));
        for policy in [
            json!({"type":"readOnly"}),
            json!({"type":"readOnly","networkAccess":true}),
            json!({"type":"readOnly","networkAccess":false,"access":null}),
            json!({"type":"readOnly","networkAccess":false,"access":{"type":"restricted","readableRoots":["other"]}}),
            json!({"type":"externalSandbox","networkAccess":false}),
            json!({"type":"readOnly","networkAccess":false,"unknown":true}),
        ] {
            assert!(!workspace_readable(&policy));
        }
        assert!(workspace_readable(
            &json!({"type":"readOnly","networkAccess":false,"access":{"type":"fullAccess"}})
        ));
        assert!(workspace_readable(&json!({"type":"dangerFullAccess"})));
    }

    #[test]
    fn path_probe_timeout_covers_proxy_account_read_and_respects_control_timeout() {
        let spec = StartSpec {
            provider: ProviderId::Codex,
            card_id: "probe-timeout".into(),
            generation: 1,
            cwd: "project".into(),
        };
        let default_client = CodexAdapter::new(CodexLaunch::default(), spec.clone());
        assert_eq!(default_client.path_probe_timeout(), Duration::from_secs(6));
        let short_client = CodexAdapter::new(CodexLaunch::default(), spec)
            .with_timeouts(Duration::from_secs(5), Duration::from_secs(2));
        assert_eq!(short_client.path_probe_timeout(), Duration::from_secs(2));
    }
    #[test]
    #[ignore = "requires isolated native CLI and empty test root; no model request"]
    fn managed_native_path_readback_and_revocation() {
        let (_home, service, before, _) =
            ManagedCodex::isolated_seed("isolated-paths").expect("native isolated seed");
        let mut client = CodexAdapter::attach_card(service.clone());
        client.set_generation(8);
        assert_eq!(client.resume(before.id.clone()).unwrap(), before.id);
        let proof = client
            .probe_path_destination()
            .expect("live managed API route and readable workspace");
        assert!(proof.matches(&service, "isolated-paths", 8, &before.id));
        assert!(!proof.matches(&service, "other", 8, &before.id));
        assert!(!proof.matches(&service, "isolated-paths", 7, &before.id));
        assert!(!proof.matches(&service, "isolated-paths", 8, "other"));
        assert!(proof.verify_before_write(&mut client, false));
        client.set_model("changed").unwrap();
        assert!(!proof.verify_before_write(&mut client, false));
        client.shutdown().unwrap();
        assert!(!proof.matches(&service, "isolated-paths", 8, &before.id));
    }
}
