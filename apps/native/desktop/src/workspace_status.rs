use super::*;
use matou_native_desktop::card_status_strip::{
    ConversationStateView as State, HostStatus, StatusAction as Action, TerminalStrip,
};

impl Workspace {
    pub(super) fn show_stopped_tasks_notice(&mut self, id: &str, cx: &mut Context<Self>) {
        let card = id.to_owned();
        let attempt = Instant::now();
        self.conversation
            .switch_status
            .insert(card.clone(), SwitchStatus::TasksStopped(attempt));
        cx.spawn(async move|this,cx|{
            cx.background_executor().timer(Duration::from_secs(8)).await;
            let _=this.update(cx,|this,cx|{
                if matches!(this.conversation.switch_status.get(&card),Some(SwitchStatus::TasksStopped(start)) if *start==attempt) {
                    this.conversation.switch_status.remove(&card);
                    cx.notify();
                }
            });
        }).detach();
    }
    pub(super) fn host_statuses(&self, id: &str, node: &Value, terminal: bool) -> Vec<HostStatus> {
        let revision = node["providerSpawnRevision"].as_u64();
        let mut statuses: Vec<HostStatus> = Vec::new();
        let mut add = |state, reason: String, mut enabled: Vec<Action>| {
            if self.read_only.is_some()
                || statuses
                    .first()
                    .is_some_and(|s| s.state.blocks_other_repairs())
            {
                enabled.retain(|a| a.is_view_action());
            }
            statuses.push(HostStatus {
                state,
                reason,
                enabled,
                revision: if matches!(
                    state,
                    State::ProviderFailed | State::ProviderRestoring | State::LaunchFailed
                ) {
                    revision
                } else {
                    None
                },
            })
        };
        if self
            .detached_path_invalid(id)
            .unwrap_or_else(|| !self.active_path_valid())
        {
            let original = self
                .detached_workspace(id)
                .or_else(|| self.hierarchy.as_ref().and_then(|h| h.workspace.as_ref()))
                .map(|ws| ws.root_directory.as_str())
                .unwrap_or("");
            add(
                State::PathUnavailable,
                format!("{} · {}", original, self.workspace_path_unavailable()),
                vec![Action::PathHelp],
            );
        }
        if self.environment_unavailable(id)
            || self.storage_fault_sessions.contains(id)
            || self.storage_fault_feedback.contains_key(id)
            || self.is_deferred(id)
            || fork_progress_copy(node).is_some()
            || node["forkState"] == "failed"
        {
            return statuses;
        }
        if let Some(v) = self
            .card_egress_view(id)
            .filter(|v| !v.resumed && v.confirm.is_none())
        {
            let mut enabled = Vec::new();
            if v.recheck.is_some_and(|b| b.enabled) {
                enabled.push(Action::Recheck);
            }
            if v.override_button.is_some_and(|b| b.enabled) {
                enabled.push(Action::Continue);
            }
            add(State::EgressPaused, v.message, enabled);
        }
        // Account recovery owns the retry action while a quota issue is active.
        let provider = self.provider_restore_banner(id, node).filter(|_| {
            self.read_only.is_some() || self.wiring.is_detached(id)
                || self.quota_issue_for_banner(id, Some(node)).is_none()
        });
        if matches!(
            provider,
            Some(
                ProviderRestoreBanner::Restoring
                    | ProviderRestoreBanner::Failed { pending: true, .. }
            )
        ) {
            add(State::ProviderRestoring, String::new(), vec![]);
        }
        if let Some(ProviderRestoreBanner::Failed {
            reason,
            retry_blocked,
            fresh_blocked,
            pending: false,
            ..
        }) = provider
        {
            let mut enabled = vec![Action::History];
            if retry_blocked.is_none() {
                enabled.push(Action::RetryProvider);
            }
            if fresh_blocked.is_none() {
                enabled.push(Action::FreshCli);
            }
            add(State::ProviderFailed, reason.into(), enabled);
        }
        if let Some(f) = self.start_failure_card(id, node) {
            add(
                State::LaunchFailed,
                f.reason.into_owned(),
                if f.blocked.is_none() {
                    vec![Action::RetryLaunch, Action::RemoveFailed]
                } else {
                    vec![]
                },
            );
        }
        if matches!(
            self.conversation.switch_status.get(id),
            Some(SwitchStatus::TasksStopped(_))
        ) && !matches!(self.recovery.get(id), Some(RecoveryState::Failed(_)))
        {
            add(State::TasksStopped, String::new(), vec![]);
        }
        if !terminal {
            return statuses;
        }
        if let Some(RecoveryState::Failed(reason)) = self.recovery.get(id) {
            add(
                State::TerminalRecoveryFailed,
                reason.clone(),
                vec![Action::RetrySurface],
            );
        }
        match self.conversation.switch_status.get(id) {
            Some(SwitchStatus::Failed(e @ SwitchError::StopUnconfirmed)) => {
                add(
                    State::SwitchStopUnconfirmed,
                    switch_error_message(e, self.locale).into(),
                    vec![Action::RetryCleanup, Action::History],
                );
            }
            Some(SwitchStatus::Failed(e @ SwitchError::RecoveryFailed { .. })) => {
                add(
                    State::TerminalSwitchFailed,
                    switch_error_message(e, self.locale).into(),
                    vec![Action::FullHistory],
                );
            }
            Some(SwitchStatus::InProgress) => {
                add(State::Switching, String::new(), vec![]);
            }
            Some(SwitchStatus::BackfillFailed) => {
                add(
                    State::BackfillFailed,
                    String::new(),
                    vec![Action::BackfillHistory],
                );
            }
            _ => {}
        }
        let Some(gap) = self.history_gap_notices.get(id).filter(|g| !g.dismissed) else {
            return statuses;
        };
        let mut actions = vec![Action::CloseNotice];
        if card_history_provider(node) == Some("claude-code") {
            actions.push(Action::Records);
        }
        add(
            match gap.code {
                HistoryGapCode::MissingSegment => State::MissingHistory,
                HistoryGapCode::CorruptSegment => State::CorruptHistory,
            },
            String::new(),
            actions,
        );
        statuses
    }

    #[cfg(test)]
    pub(super) fn host_status(&self, id: &str, node: &Value, terminal: bool) -> Option<HostStatus> {
        self.host_statuses(id, node, terminal).into_iter().next()
    }

    pub(super) fn dispatch_status_action(
        &mut self,
        id: &str,
        a: Action,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        let Some(node) = self.hud_node(id) else {
            return;
        };
        if !self
            .host_statuses(id, node, self.conversation_view(id).is_none())
            .iter()
            .any(|h| h.enabled.contains(&a))
        {
            return;
        }
        match a {
            Action::RetryProvider | Action::FreshCli => {
                self.run_provider_restore(id, a == Action::FreshCli, w, c)
            }
            Action::RetryLaunch => self.retry_session_start(id, w, c),
            Action::RemoveFailed => self.remove_failed_session(id, c),
            Action::RetrySurface => self.send(
                Command::RetryRecovery {
                    session_id: id.into(),
                },
                c,
            ),
            Action::CloseNotice => {
                if let Some(g) = self.history_gap_notices.get_mut(id) {
                    g.dismissed = true;
                }
                c.notify();
            }
            Action::RetryCleanup => {
                self.conversation.send_switch_action(
                    &self.commands,
                    self.runtime_generation,
                    id,
                    ConversationAction::RetrySwitchCleanup,
                );
            }
            Action::Records | Action::FullHistory | Action::History | Action::BackfillHistory => {
                self.open_conversation_history(id, w, c)
            }
            Action::Recheck | Action::Continue => {
                self.apply_strip_egress(id, a == Action::Continue, w, c)
            }

            _ => {}
        }
    }

    pub(super) fn terminal_strip(
        &self,
        id: &str,
        status: Vec<HostStatus>,
        main: Option<AnyWindowHandle>,
        w: &mut Window,
        c: &mut Context<Self>,
    ) -> Option<Entity<TerminalStrip>> {
        let visible = !status.is_empty();
        let key = SharedString::from(format!("terminal-status-{id}"));
        let owner = c.weak_entity();
        let target = id.to_owned();
        let entity = w.use_keyed_state(key, c, |_, c| {
            TerminalStrip::new(
                self.skin().clone(),
                self.locale,
                main.is_some(),
                move |a, w, c| {
                    if let Some(main) = main.filter(|_| a.is_history()) {
                        let target = target.clone();
                        let owner = owner.clone();
                        c.defer(move |c| {
                            let _ = main.update(c, |_, w, c| {
                                let _ = owner.update(c, |this, c| {
                                    this.return_detached_card(&target, w, c);
                                    this.open_conversation_history(&target, w, c);
                                });
                            });
                        });
                        return;
                    }
                    let _ =
                        owner.update(c, |this, c| this.dispatch_status_action(&target, a, w, c));
                },
                c,
            )
        });
        entity.update(c, |v, c| {
            v.configure(
                status,
                self.skin().clone(),
                self.locale,
                self.read_only.is_some(),
                self.terminals.get(id).map(|t| t.read(c).focus.clone()),
                w,
                c,
            )
        });
        if self.carousel_has_overlay(w) {
            entity.update(c, |v, c| v.dismiss_menu(w, c));
        }
        visible.then_some(entity)
    }

    pub(super) fn configure_conversation_status(
        &self,
        id: &str,
        view: &Entity<ConversationView>,
        status: Vec<HostStatus>,
        covered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let blocked = self.environment_unavailable(id)
            || self.conversation.checking_mode(id)
            || self.storage_fault_feedback.contains_key(id);
        let backfill = matches!(
            self.conversation.switch_status.get(id),
            Some(SwitchStatus::BackfillFailed)
        );
        view.update(cx, |view, cx| {
            view.configure_status_strip(
                self.locale,
                self.read_only.is_some(),
                blocked,
                backfill,
                status,
                cx,
            );
            if covered {
                view.dismiss_status_menu(window, cx);
            }
        });
    }

    pub(super) fn status_header(
        &self,
        id: &str,
        terminal: Option<Entity<TerminalStrip>>,
        conversation: Option<Entity<ConversationView>>,
        w: &mut Window,
        c: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let conversation = conversation.filter(|v| v.read(c).has_strip());
        if terminal.is_none() && conversation.is_none() {
            return None;
        }
        let focus = if let Some(t) = &terminal {
            t.read(c).header_focus.clone()
        } else {
            w.use_keyed_state(
                SharedString::from(format!("status-header-focus-{id}")),
                c,
                |_, c| c.focus_handle().tab_stop(true),
            )
            .read(c)
            .clone()
        };
        let origin = terminal
            .as_ref()
            .map(|t| t.read(c).header_origin.clone())
            .unwrap_or_default();
        let bounds = origin.clone();
        let label = self.locale.text("状态与恢复", "Status and recovery");
        Some(
            self.button(
                div()
                    .id(SharedString::from(format!("status-recovery-{id}")))
                    .debug_selector(|| "status-recovery-header".into())
                    .relative()
                    .px(px(5.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .children(workspace_wiring::wiring_probe_bounds(format!(
                        "status-recovery-{id}"
                    )))
                    .child(ui_text(label))
                    .child(
                        canvas(move |b, _, _| bounds.set(b.bottom_left()), |_, _, _, _| {})
                            .absolute()
                            .inset_0(),
                    ),
                &focus,
                move |_, w, c| {
                    if let Some(t) = &terminal {
                        t.update(c, |t, c| t.open_menu(origin.get(), w, c));
                    } else if let Some(v) = &conversation {
                        v.update(c, |v, c| v.open_status_menu(origin.get(), w, c));
                    }
                },
                c,
            ),
        )
    }
}
