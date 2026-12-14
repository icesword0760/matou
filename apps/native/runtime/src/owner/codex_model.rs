//! Codex can defer SessionStart until the user sends the next message.
//! A process title is only a hint. Corroborate it with the bound rollout.
use super::*;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

#[derive(Default)]
pub(super) struct Live {
    tail: String,
    version: Option<bool>,
    title: Option<(String, String)>,
    pub(super) pending: bool,
    next: Option<Instant>,
}

impl Live {
    pub(super) fn ingest(&mut self, data: &str) {
        static TITLE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"\x1b\](?:0|2);([^\x07\x1b]*)(?:\x07|\x1b\\)").unwrap()
        });
        static PAIR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^([0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{5})\.\.\. \| (gpt-5\.4|gpt-5\.3-codex)$").unwrap()
        });
        self.tail.push_str(data);
        if self.version.is_none() {
            static BANNER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
                regex::Regex::new(r"\(v([0-9]+\.[0-9]+\.[^)]{1,24})\)").unwrap()
            });
            self.version = BANNER.captures(&self.tail).map(|m| &m[1] == "0.169.1");
        }
        if let Some(cap) = TITLE.captures_iter(&self.tail).last() {
            self.title = PAIR
                .captures(&cap[1])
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
fn verify(shell: &RunningShell, id: &str) -> Option<(PathBuf, u64)> {
    let hook = shell.hook.as_ref()?;
    let live = hook.codex_model.as_ref()?;
    let (prefix, model) = live.title.as_ref()?;
    let meta = &hook.launch_metadata;
    if live.version != Some(true) || !id.starts_with(prefix) || meta["model"] != *model {
        return None;
    }
    let home = hook.codex.as_ref()?.home()?;
    let (identity, path) = codex_rollout_for_title(home, prefix, true)?;
    if identity.to_string() != id {
        return None;
    }
    let mut file = File::open(&path).ok()?;
    let header = codex_fork_header(&file)?;
    let provider = format!("matou_{}", meta["agentEndpointHash"].as_str()?.get(..16)?);
    if header["id"] != id
        || header["cli_version"] != "0.169.1"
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
    file.take(len - start).read_to_end(&mut tail).ok()?;
    if !tail.ends_with(b"\n") {
        return None;
    }
    let mut used = None;
    let mut complete = false;
    let mut settings = false;
    for line in tail
        .split(|b| *b == b'\n')
        .skip(usize::from(start != 0))
        .filter(|l| !l.is_empty())
    {
        let row: Value = serde_json::from_slice(line).ok()?;
        let p = &row["payload"];
        match (row["type"].as_str()?, p["type"].as_str().unwrap_or("")) {
            ("event_msg", "thread_settings_applied") => {
                settings = p["thread_id"] == id
                    && p["thread_settings"]["model"] == *model
                    && p["thread_settings"]["model_provider_id"] == provider;
            }
            (
                "event_msg",
                "task_started" | "turn_aborted" | "user_message" | "context_compacted",
            )
            | ("turn_context" | "compacted", _) => {
                used = None;
                complete = false;
            }
            ("event_msg", "token_count") => {
                used = p["info"]["last_token_usage"]["total_tokens"].as_u64()
            }
            ("event_msg", "task_complete") => complete = used.is_some(),
            _ => {}
        }
    }
    if !settings || !complete {
        return None;
    }
    Some((path, used.filter(|n| *n > 0)?))
}

impl ShellOwner {
    pub(crate) fn codex_switch_usage(
        &self,
        session: &str,
        run: &str,
        b: &ProviderBinding,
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
                "agentCompaction",
                "agentCompactionHash",
                "agentCompactionEffort",
            ]
            .iter()
            .any(|k| h.launch_metadata[*k] != b.metadata[*k])
        {
            return None;
        }
        let (path, used) = verify(shell, &b.provider_session_id)?;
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
            let Some(live) = hook.codex_model.as_mut().filter(|v| {
                v.pending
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
            let (prefix, model) = live.title.as_ref().unwrap();
            if !id.starts_with(prefix) || hook.launch_metadata["model"] != *model {
                hook.permission_identity_error = Some("Codex title changed".into());
                continue;
            }
            let model = model.clone();
            let Some((path, _)) = verify(shell, &id) else {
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
        let mut wrong = Live::default();
        wrong.ingest("OpenAI Codex (v0.170.0) old message (v0.169.1)");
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
