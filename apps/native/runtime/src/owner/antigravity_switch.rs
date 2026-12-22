use super::*;
use crate::conversation::launch::ConversationLaunchPlan;

use ag_handoff::Blocked;

#[derive(Clone, PartialEq, Eq)]
pub(super) struct AgTransfer {
    run: String,
    pub(super) first_from_terminal: bool,
    pub(super) settings: restore::Baseline,
    pub(super) client: ag_handoff::Client,
}

impl AgTransfer {
    pub(super) fn validate_target(&self, plan: &ConversationLaunchPlan) -> Result<()> {
        ensure!(
            plan.provider() == ProviderId::Antigravity
                && plan.resume_id() == Some(self.settings.facts.id.as_str())
                && plan.args() == [std::ffi::OsString::from("acp")],
            Blocked::Changed
        );
        let mut env = plan.environment();
        if let ConversationLaunchPlan::Antigravity { preferences, .. } = plan {
            restore::normalize_antigravity_gateway_env(&mut env, preferences);
        }
        ag_handoff::check_profile(
            &self.settings,
            &self.client,
            plan.executable(),
            &env,
        )
    }
}

pub(super) enum FolderDecision {
    Pending {
        token: String,
        created: Instant,
        id: String,
        source: AgTransfer,
    },
    Saving(mpsc::Receiver<bool>),
}

impl ShellOwner {
    pub(crate) fn pending_ag_folder(&self) -> Option<(String, String)> {
        let FolderDecision::Pending { token, source, .. } = self.ag_folder.as_ref()? else {
            return None;
        };
        let path = source.settings.cwd.to_str()?;
        if path.chars().any(char::is_control) {
            return None;
        }
        Some((token.clone(), path.to_owned()))
    }

    pub(crate) fn saving_ag_folder(&self) -> bool {
        matches!(self.ag_folder, Some(FolderDecision::Saving(_)))
    }

    pub(crate) fn answer_ag_folder(&mut self, token: &str, approve: bool) -> Result<()> {
        ensure!(
            matches!(&self.ag_folder, Some(FolderDecision::Pending { token: current, .. })
            if current == token),
            Blocked::Changed
        );
        let Some(FolderDecision::Pending {
            created,
            id,
            source,
            ..
        }) = self.ag_folder.take()
        else {
            anyhow::bail!(Blocked::Changed);
        };
        if !approve {
            return Ok(());
        }
        ensure!(
            created.elapsed() < Duration::from_secs(300)
                && !self.control_is_read_only()?
                && !self.agent_view_busy()
                && !self.mode_switches.contains_key(&id),
            Blocked::Changed
        );
        let session = self.session(&id)?.context(Blocked::Changed)?;
        ensure!(
            session.archived_at.is_none() && Path::new(&session.cwd) == source.settings.cwd,
            Blocked::Changed
        );
        let card = self
            .conversation_cards
            .get_mut(&id)
            .context(Blocked::Changed)?;
        ensure!(
            card.conversation_run_id.as_ref() == Some(&source.run)
                && card.gate.current.as_ref() == Some(&source.settings)
                && card.gate.launch.ag_client.as_ref() == Some(&source.client)
                && matches!(card.state, EngineState::Ready { idle: true, .. }),
            Blocked::Changed
        );
        let saved = card
            .composer
            .menus
            .confirm_ag_folder(&source.settings.cwd, &source.client)?;
        self.ag_folder = Some(FolderDecision::Saving(saved));
        Ok(())
    }

    pub(crate) fn poll_ag_folder(&mut self) -> Option<bool> {
        let FolderDecision::Saving(saved) = self.ag_folder.as_ref()? else {
            return None;
        };
        let result = match saved.try_recv() {
            Ok(confirmed) => confirmed,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(_) => false,
        };
        self.ag_folder = None;
        Some(result)
    }

    pub(super) fn ag_terminal_source(&self, id: &str) -> Result<AgTransfer> {
        let shell = self.shells.get(id).context(Blocked::Busy)?;
        let guard = shell.ag_guard.as_ref().context(Blocked::Busy)?;
        ensure!(!guard.unsupported, Blocked::UnknownSettings);
        let settings = guard.current().context(Blocked::Busy)?;
        ensure!(
            self.terminal_relaunch_identity_confirmed(id, &settings.facts.id),
            Blocked::Changed
        );
        Ok(AgTransfer {
            run: shell.run_id.clone(),
            first_from_terminal: guard.observing(),
            settings: settings.clone(),
            client: guard.client.clone(),
        })
    }

    pub(super) fn check_ag_source(
        &self,
        id: &str,
        switch: &ModeSwitch,
        before: &AgTransfer,
    ) -> Result<()> {
        let binding = self.antigravity_binding(id)?.context(Blocked::Changed)?;
        let saved = &binding.metadata["restore_baseline"];
        if before.first_from_terminal {
            ensure!(
                saved.is_null()
                    && switch.record.conversation_mode == ConversationMode::Terminal
                    && binding.metadata["cwd"].as_str().map(Path::new)
                        == Some(before.settings.cwd.as_path()),
                Blocked::Changed
            );
        } else {
            let stored: restore::Baseline = serde_json::from_value(saved.clone())
                .map_err(|_| anyhow::anyhow!(Blocked::Changed))?;
            ensure!(
                ag_handoff::same_settings(&before.settings, &stored),
                Blocked::Changed
            );
        }
        ensure!(
            binding.resumable
                && binding.provider_session_id == before.settings.facts.id
                && switch.record.identity.as_ref() == Some(&binding.provider_session_id)
                && binding.metadata["acpPermissionPending"].is_null()
                && ["agent", "appDataDir", "cliLogFile", "logFile"]
                    .iter()
                    .all(|k| binding.metadata[*k].is_null())
                && binding.metadata["addDirs"]
                    .as_array()
                    .is_none_or(Vec::is_empty),
            Blocked::Changed
        );
        match switch.record.conversation_mode {
            ConversationMode::Terminal => {
                ensure!(&self.ag_terminal_source(id)? == before, Blocked::Changed)
            }
            ConversationMode::Conversation => {
                let card = self.conversation_cards.get(id).context(Blocked::Changed)?;
                ensure!(
                    card.conversation_run_id.as_ref() == Some(&before.run)
                        && card.gate.current.as_ref() == Some(&before.settings)
                        && card.gate.launch.ag_client.as_ref() == Some(&before.client),
                    Blocked::Changed
                );
            }
        }
        Ok(())
    }

    pub(super) fn prepare_ag_switch(&self, id: &str, before: AgTransfer) -> Result<SwitchPhase> {
        let mut env = self.launch_environment();
        let mut run_env = ag_handoff::Environment::default();
        if let Some(binding) = self.antigravity_binding(id)? {
            restore::normalize_antigravity_gateway_env(&mut run_env, &binding.metadata);
        }
        let home = self.antigravity_home.clone();
        let check = before.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("antigravity-profile-check".into())
            .spawn(move || {
                let result = (|| {
                    if let Some(home) = home {
                        antigravity_launch::prepare_environment(&home, &mut env)
                            .map_err(|_| anyhow::anyhow!(Blocked::Changed))?;
                    }
                    ag_handoff::terminal_with_run_env(&check.settings, &check.client, env, run_env)?;
                    Ok(())
                })();
                let _ = tx.send(result);
            })?;
        Ok(SwitchPhase::PrepareAg(before, rx))
    }

    pub(super) fn advance_ag_probe(
        &mut self,
        root: &Path,
        id: &str,
        switch: &mut ModeSwitch,
        expired: bool,
    ) -> Result<bool> {
        ensure!(!expired, Blocked::Changed);
        match &switch.phase {
            SwitchPhase::ProbeAg(generation, reply) => {
                let facts = match reply.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return Ok(false),
                    Ok(Some(facts)) => facts,
                    _ => anyhow::bail!(Blocked::UnknownSession),
                };
                let card = self.conversation_cards.get(id).context(Blocked::Changed)?;
                let current = card.gate.current.as_ref().context(Blocked::Changed)?;
                ensure!(
                    *generation == card.worker_generation && facts == current.facts,
                    Blocked::Changed
                );
                let before = AgTransfer {
                    run: card.conversation_run_id.clone().context(Blocked::Changed)?,
                    first_from_terminal: false,
                    settings: current.clone(),
                    client: card
                        .gate
                        .launch
                        .ag_client
                        .clone()
                        .context(Blocked::Changed)?,
                };
                self.check_ag_source(id, switch, &before)?;
                switch.phase = self.prepare_ag_switch(id, before)?;
            }
            SwitchPhase::PrepareAg(before, reply) => {
                match reply.try_recv() {
                    Err(mpsc::TryRecvError::Empty) => return Ok(false),
                    Ok(Err(error))
                        if matches!(error.downcast_ref::<Blocked>(), Some(Blocked::Folder))
                            && switch.target == ConversationMode::Terminal
                            && self.changing_agent_view(id) =>
                    {
                        // Refuse the whole switch. The separate decision can
                        // only answer this client's question for this folder.
                        self.check_ag_source(id, switch, before)?;
                        if self.ag_folder.is_none() {
                            self.ag_folder = Some(FolderDecision::Pending {
                                token: Uuid::new_v4().to_string(),
                                created: Instant::now(),
                                id: id.to_owned(),
                                source: before.clone(),
                            });
                        }
                        return Err(error);
                    }
                    Ok(result) => result?,
                    _ => anyhow::bail!(Blocked::Changed),
                }
                self.check_ag_source(id, switch, before)?;
                switch.antigravity = Some(before.clone());
                switch.deadline = Instant::now() + SWITCH_TIMEOUT;
                if switch.target == ConversationMode::Terminal {
                    switch.phase = SwitchPhase::Check(
                        self.conversation_cards[id]
                            .worker
                            .preflight_stop(None, false)?
                            .0,
                        None,
                    );
                } else {
                    let activity = self.terminal_activity(id)?;
                    ensure!(!activity.pending && !activity.running, Blocked::Busy);
                    self.stage_release(root, id, switch, activity, Release::Terminal(None))?;
                }
            }
            _ => unreachable!(),
        }
        Ok(false)
    }
}
