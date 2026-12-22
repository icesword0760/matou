//! Codex can defer SessionStart until the user sends the next message.
//! A process title is only a hint. Corroborate it with the bound rollout.
use super::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

mod permission;

pub(super) struct Live {
    started: i64,
    permission: Option<permission::Expected>,
    tail: String,
    version: Option<bool>,
    title: Option<(String, String)>,
    pub(super) pending: bool,
    pub(super) outside: Option<(String,Option<String>)>,
    next: Option<Instant>,
}

impl Default for Live {
    fn default() -> Self {
        // Constructed before the PTY worker is spawned.
        Self {
            started: now(),
            permission: None,
            tail: String::new(),
            version: None,
            title: None,
            pending: false,
            outside:None,
            next: None,
        }
    }
}

// 0.169.1 shortens ASCII components exceeding 32 columns to 29 + "...".
// The hint never supplies the model: verify() checks the complete slug in
// the latest thread_settings_applied before a switch can be confirmed.
fn title_matches(display: &str, model: &str) -> bool {
    crate::codex_launch::title_model(model)
        && if model.len() > 32 {
            display.strip_suffix("...") == model.get(..29)
        } else {
            // Built-in GPT entries use a display name in the title (e.g. "GPT-6.3-Astra"
            // or "GPT-6.1 Terra"). The bound settings row below still requires the exact slug.
            display == model
                || (model.starts_with("gpt-")
                    && display.len() == model.len()
                    && display
                        .bytes()
                        .zip(model.bytes())
                        .all(|(a, b)| a.eq_ignore_ascii_case(&b) || (a == b' ' && b == b'-')))
        }
}

pub(crate) fn compatible_version(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    let mut parts = core.split('.');
    let (Some(maj), Some(min), Some(pat), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let parse = |s: &str| s.parse::<u32>().ok().filter(|n| n.to_string() == s);
    let (Some(maj), Some(min), Some(pat)) = (parse(maj), parse(min), parse(pat)) else {
        return false;
    };
    (maj, min, pat) >= (0, 169, 1)
}

impl Live {
    pub(super) fn current(&self, thread:&str, at:f64)->bool {
        !self.pending && self.version==Some(true) && at>=self.started as f64
            && self.title.as_ref().is_some_and(|(prefix,_)|thread.starts_with(prefix))
    }
    pub(super) fn empty_model(&self,model:&str)->bool {
        self.version==Some(true) && self.title.as_ref().is_some_and(|(_,display)|title_matches(display,model))
    }
    pub(super) fn title_matches_or_absent(&self, model: &str) -> bool {
        match &self.title {
            Some((_, display)) => title_matches(display, model),
            None => true,
        }
    }
    pub(super) fn ingest(&mut self, data: &str) {
        static TITLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\x1b\](?:0|2);([^\x07\x1b]*)(?:\x07|\x1b\\)").unwrap()
        });
        static PAIR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(
                r"^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{5})\.\.\. \| ([^\r\n]{1,32})\z",
            )
            .unwrap()
        });
        self.tail.push_str(data);
        if self.version.is_none() {
            static BANNER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r"\(v([0-9]+\.[0-9]+\.[^)]{1,24})\)").unwrap()
            });
            self.version = BANNER.captures(&self.tail).map(|m| compatible_version(&m[1]));
            if self.version == Some(false) && self.permission.take().is_some() {
                self.pending = false;
            }
        }
        if let Some(cap) = TITLE.captures_iter(&self.tail).last() {
            self.title = PAIR
                .captures(&cap[1])
                .filter(|pair| {
                    let hint = &pair[2];
                    crate::codex_launch::title_model(hint)
                        || (hint.len() == 32 && hint.ends_with("...") && hint.is_ascii())
                })
                .map(|pair| (pair[1].into(), pair[2].into()));
            let end = cap.get(0).unwrap().end();
            self.tail.drain(..end);
        }
        let cut = self
            .tail
            .ceil_char_boundary(self.tail.len().saturating_sub(256));
        self.tail.drain(..cut);
    }
}

// Ignore neither unreadable subtrees nor ambiguous prefixes. Only open the
// matched thread, and only inspect a bounded tail of completed turn metadata.
fn verify(
    shell: &RunningShell,
    id: &str,
    require_failure: bool,
    allow_failed_native: bool,
) -> Option<(PathBuf, u64)> {
    let hook = shell.hook.as_ref()?;
    let live = hook.codex_model.as_ref()?;
    let (prefix, display) = live.title.as_ref()?;
    let meta = &hook.launch_metadata;
    let model = hook
        .hot_override
        .as_ref()
        .map(|o| o.launch_model.as_str())
        .or_else(|| meta["model"].as_str())?;
    if live.version != Some(true) || !id.starts_with(prefix) || !title_matches(display, model) {
        return None;
    }
    let home = hook.codex.as_ref()?.home()?;
    let (identity, path) = codex_rollout_for_title(home, prefix, true)?;
    if identity.to_string() != id {
        return None;
    }
    let mut file = File::open(&path).ok()?;
    let header = codex_fork_header(&file)?;
    let provider = if meta["agentCodexStable"] == true {
        crate::codex_launch::STABLE_PROVIDER.to_owned()
    } else if crate::host::agent_switch::official_codex::is_native_meta(meta) {
        header["model_provider"].as_str()?.to_owned()
    } else {
        format!("matou_{}", meta["agentEndpointHash"].as_str()?.get(..16)?)
    };
    if header["id"] != id
        || !compatible_version(header["cli_version"].as_str()?)
        || header["model_provider"] != provider
        || Path::new(header["cwd"].as_str()?).canonicalize().ok()?
            != Path::new(&shell.cwd).canonicalize().ok()?
    {
        return None;
    }
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(512 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut tail = Vec::new();
    (&mut file).take(len - start).read_to_end(&mut tail).ok()?;
    if tail.len() as u64 != len - start || file.metadata().ok()?.len() != len {
        return None;
    }
    let used = verified_usage_with_settings(
        &tail,
        start != 0,
        id,
        model,
        &provider,
        require_failure,
        allow_failed_native && crate::host::agent_switch::official_codex::is_native_meta(meta),
        |row| live.permission.as_ref().is_none_or(|expected| {
            expected.matches(row, live.started, &shell.cwd, &meta["reasoningEffort"])
        }),
    )?;
    Some((path, used))
}

#[cfg(test)]
fn verified_usage(
    tail: &[u8],
    partial: bool,
    id: &str,
    model: &str,
    provider: &str,
    require_failure: bool,
) -> Option<u64> {
    verified_usage_with_settings(tail, partial, id, model, provider, require_failure, false, |_| true)
}

fn verified_usage_with_settings(
    tail: &[u8],
    partial: bool,
    id: &str,
    model: &str,
    provider: &str,
    require_failure: bool,
    allow_failed_native: bool,
    check: impl Fn(&Value) -> bool,
) -> Option<u64> {
    if !tail.ends_with(b"\n") {
        return None;
    }
    let mut used = None;
    let mut complete = false;
    let mut settings = false;
    let mut failed = false;
    for line in tail
        .split(|b| *b == b'\n')
        .skip(usize::from(partial))
        .filter(|l| !l.is_empty())
    {
        let row: Value = serde_json::from_slice(line).ok()?;
        let p = &row["payload"];
        match (row["type"].as_str()?, p["type"].as_str().unwrap_or("")) {
            ("event_msg", "thread_settings_applied") => {
                settings = p["thread_id"] == id
                    && p["thread_settings"]["model"] == model
                    && p["thread_settings"]["model_provider_id"] == provider
                    && check(&row);
            }
            (
                "event_msg",
                "task_started" | "user_message" | "context_compacted",
            )
            | ("turn_context" | "compacted", _) => {
                used = None;
                complete = false;
            }
            ("event_msg","turn_aborted") => {
                // A rejected approval has no task_complete. Only accept a final
                // count from this turn and never treat it as a provider failure.
                complete = p["reason"] == "interrupted" && p["turn_id"].is_string()
                    && p["turn_id"]==p["root_turn_id"] && used.is_some();
                failed = false;
            }
            ("event_msg", "token_count") => {
                used = p["info"]["last_token_usage"]["total_tokens"].as_u64()
            }
            ("event_msg", "task_complete") => {
                if complete {
                    return None;
                }
                failed = !p["error"].is_null();
                // A failed task can repeat the previous turn's count. A null
                // response with no error is not evidence of a paid turn either.
                complete =
                    failed || (used.is_some() && p.get("last_agent_message") != Some(&Value::Null));
            }
            _ => {}
        }
    }
    if !settings || !complete {
        return None;
    }
    if failed {
        if allow_failed_native {
            return Some(used.unwrap_or(0));
        }
        return if !partial && provider == crate::codex_launch::STABLE_PROVIDER {
            failed_turn::budget(tail, id, model, provider)
        } else {
            None
        };
    }
    used.filter(|n| *n > 0 && !require_failure)
}

impl ShellOwner {
    pub(crate) fn codex_switch_usage(
        &self,
        session: &str,
        run: &str,
        b: &ProviderBinding,
        require_failure: bool,
    ) -> Option<u64> {
        let shell = self.shells.get(session)?;
        let h = shell.hook.as_ref()?;
        if shell.ended
            || shell.retiring
            || shell.worker.is_finished()
            || shell.run_id != run
            || shell.provider_startup_pending
            || h.fork.is_some()
            || h.codex_resume.is_some()
            || h.last_observation.as_ref()?.identity.as_deref() != Some(&b.provider_session_id)
            || !crate::codex_launch::default_title(
                Path::new(&shell.cwd),
                &self.launch_environment(),
            )
            || [
                "model",
                "providerConfigId",
                "providerSource",
                "agentEndpointHash",
                "agentCodexStable",
                "agentContextWindow",
                "agentEffort",
                "agentWebSearch",
                "agentWebSearchHash",
                "agentWebSearchEffort",
                "agentCompaction",
                "agentViaChat",
                "agentCompactionViaChat",
                "agentCompactionHash",
                "agentCompactionEffort",
            ]
            .iter()
            .any(|k| h.launch_metadata[*k] != b.metadata[*k])
        {
            return None;
        }
        let (path, used) = verify(shell, &b.provider_session_id, require_failure, false)?;
        (h.codex.as_ref()?.transcript_path()?.canonicalize().ok()? == path).then_some(used)
    }

    pub(super) fn poll_codex_switches(&mut self, events: &mut Vec<OwnerEvent>) {
        let now = Instant::now();
        let mut ready = vec![];
        for (session, shell) in &mut self.shells {
            if shell.retiring
                || shell.ended
                || shell.worker.is_finished()
                || shell.provider_startup_pending
            {
                continue;
            }
            let Some(hook) = shell.hook.as_mut() else {
                continue;
            };
            // Cold resumes may not emit SessionStart until the next request.
            // Use the same verified rollout as a switch while still accepting
            // the normal hook if the title is absent or incompatible.
            let cold = hook.codex_resume.is_some()
                && hook.launch_metadata["agentCodexStable"] == true
                && hook.last_submission.is_none();
            let Some(live) = hook.codex_model.as_mut().filter(|v| {
                (v.pending || cold)
                    && v.version == Some(true)
                    && v.title.is_some()
                    && v.next.is_none_or(|at| at <= now)
            }) else {
                continue;
            };
            live.next = Some(now + Duration::from_millis(300));
            let Some(resume) = hook.codex_resume.as_ref() else {
                continue;
            };
            let id = resume.provider_session_id.clone();
            let (prefix, display) = live.title.as_ref().unwrap();
            let model = hook.launch_metadata["model"].as_str().unwrap_or_default();
            if !id.starts_with(prefix) || !title_matches(display, model) {
                if live.pending {
                    hook.permission_identity_error = Some("Codex title changed".into());
                }
                continue;
            }
            let model = model.to_owned();
            let Some((path, _)) = verify(shell, &id, false, true) else {
                continue;
            };
            let payload = json!({"transcript_path":path});
            ready.push((
                Scope {
                    profile: LaunchProfile::Codex,
                    session_id: session.clone(),
                    run_id: shell.run_id.clone(),
                    generation: self.generation.clone(),
                    expected_id: Some(id.clone()),
                    fork_source_id: None,
                },
                Observation {
                    event: "SessionStart",
                    identity: Some(id),
                    model: Some(model),
                    permission_mode: None,
                    cwd: Some(shell.cwd.clone()),
                    notification: None,
                    codex: Some(codex_events::Hook::parse(
                        payload.as_object().unwrap(),
                        "SessionStart",
                    )),
                    hud_payload: None,
                    statusline: false,
                },
            ));
        }
        for (scope, obs) in ready {
            if let Some(live) = self
                .shells
                .get_mut(&scope.session_id)
                .and_then(|s| s.hook.as_mut())
                .and_then(|h| h.codex_model.as_mut())
            {
                live.pending = false;
                live.permission = None;
            }
            self.apply_hook_at(scope, obs, now, events);
        }
    }
    pub(crate) fn require_codex_title(&mut self, id: &str) -> Result<()> {
        self.shells
            .get_mut(id)
            .and_then(|s| s.hook.as_mut())
            .and_then(|h| h.codex_model.as_mut())
            .context("Codex title unavailable")?
            .pending = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codex_title_matches_only_a_complete_safe_managed_slug() {
        assert!(title_matches("GPT-5.5", "gpt-5.5"));
        assert!(!title_matches("GPT-5.5", "gpt-5.4"));
        assert!(!title_matches("Other", "other"));
        let mut live = Live::default();
        let prefix = "01a1ddc1-88fd-7fc1-8c66-ab8d3";
        for model in [
            "deepseek-v3.2",
            "glm-5.1",
            "deepseek/deepseek-v3.2",
            "qwen3:32b",
        ] {
            live.ingest(&format!("\x1b]2;{prefix}... | {model}\x07"));
            assert_eq!(live.title, Some((prefix.into(), model.into())));
        }
        for model in [
            "deepseek-v3...",
            "glm 5",
            "x | fake",
            "model\nname",
            "../model",
            "x/../model",
            "model…",
            "-option",
            "deepseek/",
        ] {
            live.ingest(&format!("\x1b]2;{prefix}... | {model}\x07"));
            assert!(live.title.is_none(), "{model:?}");
        }
    }

    #[test]
    fn codex_title_long_and_legacy_models_use_complete_settings() {
        let model = "long/model-0123456789012345678901234567890123456789";
        let prefix = "01a1ddc1-88fd-7fc1-8c66-ab8d3";
        let mut live = Live::default();
        live.ingest(&format!(
            "\x1b]2;{prefix}... | long/model-012345678901234567...\x07"
        ));
        let (_, display) = live.title.unwrap();
        assert!(title_matches(&display, model));
        assert!(!title_matches(&display, &model[..32]));
        assert!(!title_matches(&display, &format!("x{model}")));
        let other = format!("{model}-other");
        assert!(title_matches(&display, &other));
        let settings = |name: &str| json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"thread","thread_settings":{"model":name,"model_provider_id":"managed"}}});
        let mut tail = format!(
            "{}\n{}\n{}\n",
            settings(model),
            json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":321}}}}),
            json!({"type":"event_msg","payload":{"type":"task_complete"}})
        );
        let usage = |text: &str, slug: &str| {
            verified_usage(text.as_bytes(), false, "thread", slug, "managed", false)
        };
        assert_eq!(usage(&tail, model), Some(321));
        assert_eq!(usage(&tail, &other), None);
        assert_eq!(
            verified_usage(tail.as_bytes(), false, "thread", model, "other", false),
            None
        );
        tail += &format!("{}\n", settings(&other));
        assert_eq!(usage(&tail, model), None);
        assert_eq!(usage(&tail, &other), Some(321));
        assert!(crate::codex_launch::title_model(model));
        assert!(crate::codex_launch::title_model("glm-5.1"));
        assert!(!crate::codex_launch::title_model(&"a".repeat(257)));
    }

    #[test]
    fn codex_compatible_patch_still_requires_the_live_title() {
        let mut live=Live::default();
        live.ingest("OpenAI Codex (v0.169.2)");
        assert!(!live.empty_model("gpt-5.4"));
        live.ingest("\x1b]2;01a1ddc1-88fd-7fc1-8c66-ab8d3... | gpt-5.4\x07");
        assert!(live.empty_model("gpt-5.4"));
        assert!(!live.empty_model("another-model"));
    }

    #[test]
    fn codex_title_requires_one_rollout_and_a_supported_banner() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("sessions");
        std::fs::create_dir(&root)?;
        let prefix = "01a1ddc1-88fd-7fc1-8c66-ab8d3";
        let mut live = Live::default();
        live.ingest("OpenAI Codex (v0.169.1)\x1b]2;01a1ddc1-88fd-");
        live.ingest("7fc1-8c66-ab8d3... | gpt-5.4\x07");
        assert_eq!(live.title, Some((prefix.into(), "gpt-5.4".into())));
        assert_eq!(live.version, Some(true));
        live.ingest("\x1b]2;other\x07");
        assert!(live.title.is_none());
        let mut newer = Live::default();
        newer.ingest("OpenAI Codex (v0.179.0)\x1b]0;01a1ddc1-88fd-7fc1-8c66-ab8d3... | deepseek-flash\x07");
        assert_eq!(newer.version, Some(true));
        assert!(newer.empty_model("deepseek-flash"));
        assert!(compatible_version("0.180.0-beta.1"));
        assert!(compatible_version("1.0.0"));
        assert!(!compatible_version("0.169.0"));
        let mut wrong = Live::default();
        wrong.ingest("OpenAI Codex (v0.168.9) old message (v0.169.1)");
        assert_eq!(wrong.version, Some(false));
        let file = |suffix| root.join(format!("rollout-test-{prefix}{suffix}.jsonl"));
        std::fs::write(file("8719da8"), "")?;
        assert!(codex_rollout_for_title(temp.path(), prefix, true).is_some());
        std::fs::write(file("8719da9"), "")?;
        assert!(codex_rollout_for_title(temp.path(), prefix, true).is_none());
        Ok(())
    }

    #[test]
    fn codex_title_respects_user_and_project_customization() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cwd = tmp.path().join("project");
        let home = tmp.path().join("home");
        let config = cwd.join(".codex");
        std::fs::create_dir_all(&config)?;
        std::fs::create_dir_all(&home)?;
        let env = [("CODEX_HOME".into(), home.clone().into_os_string())].into();
        assert!(crate::codex_launch::default_title(&cwd, &env));
        std::fs::write(
            home.join("config.toml"),
            "[profiles.work.tui]\nterminal_title=[]",
        )?;
        assert!(!crate::codex_launch::default_title(&cwd, &env));
        std::fs::write(home.join("config.toml"), "")?;
        std::fs::write(
            config.join("config.toml"),
            "[tui]\nterminal_title=['model']",
        )?;
        assert!(!crate::codex_launch::default_title(&cwd, &env));
        Ok(())
    }
}

#[cfg(test)]
mod failed_tests;
mod failed_turn;
