use super::*;
use conversation::dsh::handoff;

// A preflight observes the saved session while its current owner is still
// alive. The TUI and JSON-RPC server are both disabled in that process.
#[allow(clippy::too_many_arguments)]
fn prepare(
    root: PathBuf,
    mut env: std::collections::BTreeMap<std::ffi::OsString, std::ffi::OsString>,
    store: Option<PathBuf>,
    before: &restore::Baseline,
    prior_binding: Option<Value>,
    subscriptions: Option<Arc<crate::subscription_service::SubscriptionService>>,
    blocked_gateway_families: Arc<std::sync::atomic::AtomicU8>,
    terminal: bool,
) -> Result<(restore::Baseline, Option<DshLaunch>)> {
    use matou_native_core::provider_config::{ProviderConfigLocale, ProviderConfigStore};

    if let Some(dir) = &store {
        set_var(
            &mut env,
            "DSH_TUI_SESSION_ROOT".into(),
            dir.as_os_str().to_owned(),
        );
    }
    let plan = dsh_launch::prepare(DshLaunchInput {
        cwd: &before.cwd,
        patch_path: None,
        resume_session_id: Some(&before.facts.id),
        inherited_environment: env,
        run_environment: Default::default(),
    })?;
    let dump = terminal
        .then(|| crate::host::dump_dsh_config(&plan, &root))
        .transpose()?;
    let clone_plan = |p: &dsh_launch::DshLaunchPlan| dsh_launch::DshLaunchPlan {
        executable: p.executable.clone(),
        argv: p.argv.clone(),
        cwd: p.cwd.clone(),
        environment: p.environment.clone(),
        mode: dsh_launch::DshLaunchMode::Resume {
            expected_session_id: before.facts.id.clone(),
        },
    };
    let managed = before.facts.token_source.as_deref() == Some("managed");
    let (probe_plan, probe_patch, resolved_route, resolved_bridges, resolved_search) =
        if managed {
            let cfg_store = ProviderConfigStore::new(&root, ProviderConfigLocale::En);
            let mut route = cfg_store
                .agent_launch("dsh", prior_binding.as_ref())?
                .context("Managed DSH provider unavailable")?;
            if let Some(model) = before.facts.model.as_deref() {
                route.target.model = model.to_owned();
            }
            if before.facts.effort.is_some() {
                route.effort = before.facts.effort.clone();
            } else if dsh_launch::needs_adapter(&route) && route.effort.is_none() {
                route.effort = cfg_store.default_effort_for("dsh", &route.target)?;
            }
            let expected_provider = format!("matou-{}", &route.endpoint_hash()[..16]);
            ensure!(
                before.facts.route.as_deref() == Some(expected_provider.as_str()),
                "Managed DSH provider changed"
            );
            let access = subscriptions.as_ref().map(|service| {
                crate::codex_launch::compaction::SubscriptionAccess {
                    service: Arc::clone(service),
                    blocked: Arc::clone(&blocked_gateway_families),
                }
            });
            let active_dump = match dump.as_deref() {
                Some(d) => d.to_owned(),
                None => crate::host::dump_dsh_sdk_config(&plan, &root)?,
            };
            if route.compaction.is_some() {
                if terminal {
                    crate::host::verify_dsh_summary(&plan, &root, &active_dump, &route)?;
                } else {
                    crate::host::verify_dsh_sdk_summary(&plan, &root, &active_dump, &route)?;
                }
            }
            let search = cfg_store
                .agent_search("dsh", prior_binding.as_ref())?
                .map(|s| {
                    let router = crate::agent_search::start_dsh(
                        &s,
                        &active_dump,
                        &plan.environment,
                        access.clone(),
                    )?;
                    Ok::<_, anyhow::Error>((s, router))
                })
                .transpose()?;
            let bridges = crate::dsh_bridges::Bridges::prepare(
                Some(&route),
                &plan.environment,
                access.as_ref(),
            )?;
            let choices = if dsh_launch::needs_adapter(&route) {
                Vec::new()
            } else {
                native_selection::dsh_choices(&root, &route)?
            };
            let mut probe_plan = clone_plan(&plan);
            let mut probe_meta = route.binding();
            let mut probe_secrets = Vec::new();
            let mut patch = bridges.apply(
                &route,
                &active_dump,
                &mut probe_plan.environment,
                &mut probe_meta,
                &mut probe_secrets,
                &choices,
            )?;
            if let Some((ref search_route, ref router)) = search {
                crate::agent_search::apply_dsh(
                    search_route,
                    router,
                    &mut probe_meta,
                    &mut patch,
                    &mut probe_plan.environment,
                );
            }
            (probe_plan, Some(patch), Some(route), bridges, search)
        } else {
            (
                clone_plan(&plan),
                None,
                None,
                crate::dsh_bridges::Bridges::default(),
                None,
            )
        };
    let candidate = handoff::probe(
        &root,
        &probe_plan,
        before,
        dump.as_deref(),
        probe_patch.as_deref(),
    )?;
    let launch = if terminal {
        let config_dump = dump.context("DSH profile unavailable")?;
        let settings = handoff::Settings::from_snapshot(&candidate)?;
        // Reject profiles that cannot load the observer before the original
        // writer is released. No hook is registered for this dry run.
        dsh_launch::observation_profile(&config_dump, "./dsh/bridge.mjs", "", "", Some(&settings))?;
        Some(DshLaunch {
            bridges: resolved_bridges,
            route: resolved_route,
            search: resolved_search,
            switch: false,
            plan,
            config_dump,
            catalog_root: store,
            environment_handoff: false,
        })
    } else {
        None
    };
    Ok((candidate, launch))
}

impl ShellOwner {
    // A failed terminal startup is distinct from a rejected native identity.
    // Only the original conversation may recover that exact, validated root.
    pub(super) fn retry_dsh_startup_exit(
        &mut self,
        id: &str,
        record: &ConversationModeRecord,
        binding: &ProviderBinding,
    ) -> Result<()> {
        if record.conversation_mode != ConversationMode::Conversation
            || record.identity.as_deref() != Some(&binding.provider_session_id)
            || binding.restore_state != "failed"
            || binding.resumable
            || self.has_shell_worker(id)
            || self.control_is_read_only()?
            || !binding.metadata["dshPermissionPending"].is_null()
        {
            return Ok(());
        }
        let early_exit: bool = self.connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM provider_bindings WHERE id=?1 AND session_id=?2
             AND provider='dsh' AND restore_error=?3 AND user_exited_at IS NULL
             AND resume_state='failed' AND validated_at IS NOT NULL
             AND NOT EXISTS (SELECT 1 FROM session_runs WHERE session_id=?2 AND status='running'))",
            rusqlite::params![binding.id, id, DSH_EXIT_BEFORE_READY],
            |row| row.get(0),
        )?;
        if !early_exit {
            return Ok(());
        }
        let old: restore::Baseline =
            serde_json::from_value(binding.metadata["restore_baseline"].clone())?;
        let stored = self.session(id)?.context(UNVERIFIED_RESTORE_MESSAGE)?;
        let mut env = self.launch_environment();
        let store = self
            .resolved_dsh_session_root()
            .context(UNVERIFIED_RESTORE_MESSAGE)?;
        set_var(
            &mut env,
            "DSH_TUI_SESSION_ROOT".into(),
            store.as_os_str().to_owned(),
        );
        ensure!(
            old.facts.id == binding.provider_session_id
                && old.cwd == Path::new(&stored.cwd)
                && old.facts.provider == ProviderId::Dsh
                && restore::Launch::from_environment(ProviderId::Dsh, &old.cwd, &env)
                    .snapshot(&old.cwd, old.facts.clone())
                    .matches_handoff(&old)
                && dsh_catalog::session_has_transcript(&store, &old.cwd, &old.facts.id)
                    .unwrap_or(false),
            UNVERIFIED_RESTORE_MESSAGE
        );
        self.reset_environment_resume(id, "dsh", &binding.id)
    }

    pub(crate) fn take_prepared_dsh(
        &mut self,
        id: &str,
        expected: Option<&str>,
    ) -> Result<Option<DshLaunch>> {
        let Some(launch) = self.prepared_dsh_relaunch.take() else {
            return Ok(None);
        };
        ensure!(
            self.switch_terminal_authority
                .as_ref()
                .is_some_and(|(card, session)| card == id && session.as_deref() == expected)
                && expected.is_some()
                && launch.plan.mode.expected_session_id() == expected,
            "原会话已变更"
        );
        handoff::check_launch(
            &launch.plan,
            self.launching_dsh.as_ref().context("缺少原会话设置")?,
        )?;
        Ok(Some(launch))
    }

    pub(super) fn advance_dsh_probe(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        expired: bool,
    ) -> Result<bool> {
        ensure!(!expired, "检查 DSH 设置超时，已保留当前模式");
        let busy = "请等本轮和后台任务结束，先暂停仍在执行的目标";
        let changed = "会话或设置已变化，已保留当前模式";
        let source = match &switch.phase {
            SwitchPhase::ProbeDsh(generation, receiver) => {
                let facts = match receiver.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return Ok(false),
                    reply => reply.ok().flatten().context(busy)?,
                };
                let card = self.conversation_cards.get(id).context(changed)?;
                let settings = card.gate.current.as_ref().context(changed)?;
                ensure!(
                    *generation == card.worker_generation
                        && settings.facts == facts
                        && !card.gate.locked(),
                    changed
                );
                FrozenWriter {
                    run: card.conversation_run_id.clone().context(changed)?,
                    settings: settings.clone(),
                }
            }
            SwitchPhase::FreezeDsh(run, checked) => {
                let shell = self
                    .shells
                    .get_mut(id)
                    .filter(|s| &s.run_id == run && !s.ended && !s.retiring)
                    .context(changed)?;
                let guard = shell
                    .hook
                    .as_mut()
                    .and_then(|h| h._registration.dsh_guard.as_mut())
                    .context(changed)?;
                let Some(reply) = guard.answer() else {
                    return Ok(false);
                };
                let settings = reply.ok().context(busy)?;
                let source = FrozenWriter {
                    run: run.clone(),
                    settings,
                };
                if let Some(previous) = checked {
                    ensure!(source.settings.matches_handoff(previous), changed);
                    shell.handoff_settings = Some(source.settings.clone());
                    shell.prepared_conversation = Some(previous.clone());
                    switch.source = Some(source);
                    let activity = self.terminal_activity(id)?;
                    ensure!(!activity.pending && !activity.running, busy);
                    self.stage_release(root, id, switch, activity, Release::Terminal(None))?;
                    switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                    return Ok(false);
                }
                source
            }
            SwitchPhase::PrepareDsh(before, receiver) => {
                let (candidate, launch) = match receiver.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return Ok(false),
                    Ok(Ok(reply)) => reply,
                    Ok(Err(error)) => {
                        eprintln!("[switch] DSH preflight failed: kind={}", conversation_failure_kind(&error));
                        let reason = error.downcast_ref::<handoff::ProbeError>()
                            .map(|e| e.0)
                            .unwrap_or("无法核实 DSH 原会话、模型与权限");
                        anyhow::bail!("{reason}，已保留当前模式");
                    }
                    Err(_) => anyhow::bail!("DSH 设置检查中断，已保留当前模式"),
                };
                ensure!(candidate.matches_handoff(&before.settings), changed);
                switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                if let Some(launch) = launch {
                    let card = self.conversation_cards.get_mut(id).context(changed)?;
                    ensure!(
                        card.conversation_run_id.as_ref() == Some(&before.run)
                            && card.gate.current.as_ref() == Some(&before.settings),
                        changed
                    );
                    card.gate.prepared_terminal = Some((card.worker_generation, candidate));
                    switch.source = Some(before.clone());
                    switch.dsh_target = Some(launch);
                    switch.phase =
                        SwitchPhase::Check(card.worker.preflight_stop(None, false)?.0, None);
                } else {
                    // Native settings and active tasks may have changed while
                    // loading the other profile. Consume a fresh challenge.
                    let shell = self
                        .shells
                        .get_mut(id)
                        .filter(|s| s.run_id == before.run)
                        .context(changed)?;
                    shell
                        .hook
                        .as_mut()
                        .context(changed)?
                        ._registration
                        .challenge_dsh()?;
                    switch.phase = SwitchPhase::FreezeDsh(before.run.clone(), Some(candidate));
                }
                return Ok(false);
            }
            _ => unreachable!(),
        };
        ensure!(
            Some(&source.settings.facts.id) == switch.record.identity.as_ref()
                && source.settings.facts.provider == ProviderId::Dsh
                && self.switch_scope_valid(
                    id,
                    switch.scope.as_ref().context(changed)?,
                    &switch.record,
                    true
                )?,
            changed
        );
        let root = root.to_owned();
        let env = self.launch_environment();
        let store = self.resolved_dsh_session_root();
        let snapshot = source.settings.clone();
        let prior_binding = self
            .dsh_binding(id)?
            .map(|b| b.metadata)
            .or_else(|| self.conversation_cards.get(id).map(|c| c.launch_metadata.clone()));
        let subscriptions = self.subscriptions.clone();
        let blocked_gateway_families = Arc::clone(&self.blocked_gateway_families);
        let terminal = switch.target == ConversationMode::Terminal;
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("dsh-profile-check".into())
            .spawn(move || {
                let _ = tx.send(prepare(
                    root,
                    env,
                    store,
                    &snapshot,
                    prior_binding,
                    subscriptions,
                    blocked_gateway_families,
                    terminal,
                ));
            })?;
        switch.phase = SwitchPhase::PrepareDsh(source, rx);
        switch.deadline = Instant::now() + Duration::from_secs(15);
        Ok(false)
    }
}
