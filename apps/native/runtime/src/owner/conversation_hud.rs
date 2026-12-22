//! The footer follows the live owner of a card. A conversation has no PTY or
//! shell hook. Keep observations on its own run, never on the retired shell.
use super::*;
use crate::conversation::{ConversationEvent as Event, launch::ConversationLaunchPlan as Plan};

pub(super) struct ConversationHud {
    profile: LaunchProfile,
    projection: AgentHudProjection,
    pub(super) guard: SessionHandoffState,
    git: Option<(PathBuf, Instant, bool)>,
    config: Option<(PathBuf, Instant, Value)>,
    external_agents: Option<(PathBuf, ExternalAgents)>,
    pub(super) projects: Option<PathBuf>,
    ag_config: Vec<PathBuf>,
    pub(super) codex: Option<codex_events::Run>,
    pub(super) rollout: Option<PathBuf>,
    gateway: Option<Arc<Gateway>>,
    pub(super) secrets: Vec<String>,
    context: Option<(u64, u64)>,
    tools: HashMap<String, String>,
    completed: std::collections::BTreeMap<String, u64>,
}

impl ConversationHud {
    pub(super) fn new(spec: &ConversationStartSpec, plan: &Plan) -> Self {
        let (profile, provider) = match spec.provider {
            ProviderId::Claude => (LaunchProfile::ClaudeCode, HudProvider::ClaudeCode),
            ProviderId::Antigravity => (LaunchProfile::Antigravity, HudProvider::Antigravity),
            ProviderId::Dsh => (LaunchProfile::Dsh, HudProvider::Dsh),
            ProviderId::Codex => (LaunchProfile::Codex, HudProvider::Codex),
        };
        let env = plan.environment();
        let get = |key: &str| get_var(&env, key).filter(|s| !s.is_empty());
        let cwd = &spec.cwd;
        let mut ag_config = Vec::new();
        if profile == LaunchProfile::Antigravity {
            if let Some(path) = get("ANTIGRAVITY_HOME") {
                ag_config.push(cwd.join(path));
            }
            if let Some(home) = get("HOME").or_else(|| get("USERPROFILE")).map(Path::new) {
                ag_config.extend([
                    home.join(".gemini/antigravity"),
                    home.join(".gemini/config"),
                    crate::antigravity_catalog::catalog_root(home, &env),
                ]);
            }
            ag_config.push(cwd.join(".gemini"));
        }
        let projects = (profile == LaunchProfile::ClaudeCode)
            .then(|| claude_projects_for(cwd, &env))
            .flatten();
        let gateway = match plan {
            Plan::Claude {
                subscriptions: Some(lease),
                ..
            } => Some(lease.gateway.clone()),
            _ => None,
        };
        let secrets = [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "GEMINI_API_KEY",
            "OPENAI_API_KEY",
            "DEEPSEEK_API_KEY",
        ]
        .into_iter()
        .filter_map(|k| get(k)?.to_str())
        .chain(gateway.as_ref().map(|g| g.base_url()))
        .map(str::to_owned)
        .collect();
        let codex = (profile == LaunchProfile::Codex).then(|| {
            let home = crate::codex_launch::config_root(get).map(|root| cwd.join(root));
            codex_events::Run::from_home(home)
        });
        let external_agents = get("MATOU_AGENT_STATUS_DIR")
            .map(PathBuf::from)
            .map(|dir| (dir, ExternalAgents::default()));
        let mut projection = AgentHudProjection::new(&spec.card_id, provider, now() as f64);
        projection.seed_settings(cwd.to_str(), None, None, None, false);
        Self {
            profile,
            projection,
            guard: SessionHandoffState::new(provider),
            projects,
            ag_config,
            codex,
            rollout: None,
            gateway,
            secrets,
            config: None,
            external_agents,
            git: None,
            context: None,
            tools: Default::default(),
            completed: Default::default(),
        }
    }

    pub(super) fn observe(&mut self, event: &Event, identity: &str) {
        match event {
            Event::Ready => {
                if let Some(gateway) = self.gateway.as_deref() {
                    gateway.bind_usage_identity(identity);
                }
            }
            Event::ContextUsageUpdated { used, size } if *size > 0 => {
                self.context = Some((*used, *size))
            }
            Event::CompactionBoundary => {
                self.context = None;
                self.guard.on_compaction();
            }
            Event::ToolStarted {
                tool_id,
                name,
                input,
                activity,
                ..
            } if name != "reasoning" && !activity.as_ref().is_some_and(|a| a.replay) => {
                self.tools.insert(tool_id.clone(), name.clone());
                if self.profile != LaunchProfile::Dsh {
                    self.projection.ingest_provider(
                        &json!({"hook_event_name":"PreToolUse",
                        "tool_use_id":tool_id, "tool_name":name, "tool_input":input}),
                        now() as f64,
                    );
                }
            }
            Event::ToolEnded {
                tool_id, status, ..
            } => {
                let Some(name) = self.tools.remove(tool_id) else {
                    return;
                };
                if self.profile == LaunchProfile::Dsh {
                    *self.completed.entry(name).or_default() += 1;
                } else {
                    let end = if *status == conversation::ToolStatus::Succeeded {
                        "PostToolUse"
                    } else {
                        "PostToolUseFailure"
                    };
                    self.projection.ingest_provider(
                        &json!({"hook_event_name":end,
                        "tool_use_id":tool_id, "tool_name":name}),
                        now() as f64,
                    );
                }
            }
            _ => {}
        }
    }
}

impl ConversationCard {
    pub(super) fn hud_ready(&self) -> bool {
        !self.worker_failed
            && !self.gate.locked()
            && self.ready_generation == Some(self.worker_generation)
            && matches!(self.state, EngineState::Ready { .. })
    }

    pub(super) fn conversation_hud(&mut self, root: &Path) -> Option<Value> {
        let id = self.identity.as_deref()?;
        if !self.hud_ready() {
            return None;
        }
        let source = self.hud.as_mut()?;
        let time = now() as f64;
        let cwd = &self.spec.cwd;
        let facts = self
            .gate
            .current
            .as_ref()
            .map(|current| &current.facts)
            .filter(|facts| facts.id == id && facts.provider == self.spec.provider);
        let (model, effort, permission) = {
            let menu = self.worker.models.lock().ok()?;
            (
                menu.model.as_ref().map(|option| option.current.clone()),
                menu.reasoning.as_ref().map(|option| option.current.clone()),
                menu.permission
                    .filter(|(generation, _)| *generation == self.worker_generation)
                    .map(|(_, fact)| fact),
            )
        };
        let mut model = model
            .or_else(|| facts.and_then(|f| f.model.clone()))
            .or_else(|| self.launch_metadata["model"].as_str().map(str::to_owned));
        let effort = effort.or_else(|| facts.and_then(|f| f.effort.clone()));
        let mut teammates = Vec::new();
        if let Some(projects) = source.projects.as_deref()
            && let Some(path) = provider_catalog::resume_transcript(projects, cwd, id)
            && let Some(rows) = read_hud_transcript(projects, &path)
        {
            let locale = sessions::current_interface_locale(sessions::read_locale_preference(root));
            let run = self.conversation_run_id.as_deref().unwrap_or(id);
            teammates = project_teammates(run, &self.spec.card_id, &rows, locale);
            source.projection.refresh_transcript(&rows);
            if let Some(actual) = rows
                .iter()
                .rev()
                .filter(|r| r["type"] == "assistant")
                .filter_map(|r| r["message"]["model"].as_str())
                .find(|s| !s.is_empty() && *s != "<synthetic>")
            {
                model = Some(actual.to_owned());
            }
        }
        let gateway = source.gateway.as_deref();
        if let Some(gateway) = gateway
            && let Some(resolved) = gateway.resolve_hud_model(model.as_deref(), model.as_deref())
        {
            model = Some(resolved);
        }
        refresh_hud_config(
            &mut source.projection,
            &mut source.config,
            source.profile,
            cwd.clone(),
            source.projects.as_deref(),
            source.codex.as_ref().and_then(|c| c.home()),
            &source.ag_config,
            false,
        );
        let mut agents = Vec::new();
        if let Some(codex) = &mut source.codex {
            if source
                .rollout
                .as_ref()
                .is_some_and(|path| codex.attach_conversation(path, id))
            {
                source.rollout = None;
            }
            agents = codex.hud_agents(time);
        }
        if let Some((dir, reader)) = &mut source.external_agents {
            source.projection.set_external_agents(reader.read(dir, time));
        }
        let mut snapshot = source.projection.snapshot_with_agents(time, agents);
        snapshot.model = model.or(snapshot.model);
        snapshot.effort = effort.or(snapshot.effort);
        snapshot.permission_mode = None;
        snapshot.model_strategy = None;
        snapshot.resumable = self.binding_recorded;
        snapshot.task_status = match self.state {
            EngineState::Ready { waiting: true, .. } => TaskStatus::NeedsInput,
            EngineState::Ready { idle: false, .. } => TaskStatus::Running,
            _ => TaskStatus::Idle,
        };
        let mut hud = json!(snapshot);
        project_hud_config(&mut hud, &source.config);
        hud["conversationPermission"] = json!(permission);
        // A missing editable menu must not hide the scope that the same
        // native session reported on start. Label that separately in the UI.
        if permission.is_none() {
            hud["startupPermission"] =
                json!(facts.filter(|f| f.confirmed).and_then(|f| f.permission));
        }
        if let Some(codex) = &source.codex {
            let data = codex.hud_projection(|s| safe_hook_text(s, &source.secrets).is_some());
            if let Value::Object(fields) = data {
                for (key, value) in fields {
                    if value.as_array().is_some_and(Vec::is_empty)
                        && hud[&key].as_array().is_some_and(|a| !a.is_empty())
                    {
                        continue;
                    }
                    hud[key] = value;
                }
            }
        }
        if source.profile == LaunchProfile::Dsh {
            hud["runningTools"] = json!(
                source
                    .tools
                    .values()
                    .map(|name| json!({"name":name}))
                    .collect::<Vec<_>>()
            );
            hud["toolCounts"] = json!(
                source
                    .completed
                    .iter()
                    .map(|(name, count)| json!({"name":name, "count":count}))
                    .collect::<Vec<_>>()
            );
        }
        let sample = gateway.and_then(Gateway::context_usage).filter(|sample| {
            sample.observed_at_ms.is_some_and(|at| source.projection.accepts_request_usage(at))
        });
        let (percent, used, size) = source.projection.context_metrics(sample);
        if let Some((used, size)) = source
            .context
            .or_else(|| used.zip(size))
            .filter(|(_, size)| *size > 0)
        {
            hud["contextWindowSize"] = json!(size);
            hud["contextUsedTokens"] = json!(used);
            hud["contextPercent"] = json!((100. * used as f64 / size as f64).min(100.).round());
        }
        source
            .guard
            .on_context_percent(hud["contextPercent"].as_f64().or(percent));
        source.guard.set_used_tokens(hud["contextUsedTokens"].as_u64().or(used));
        source.guard.set_active_tool(!source.tools.is_empty());
        project_hud_git(&mut hud, Some(cwd.clone()), &mut source.git);
        let mut projection = json!({"hud":hud, "teammates":teammates});
        redact_hud(&mut projection, &source.secrets);
        Some(projection)
    }
}
