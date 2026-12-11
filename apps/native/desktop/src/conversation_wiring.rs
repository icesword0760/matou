use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui::{App, AppContext, Entity};
use matou_native_runtime::{
    conversation::{EngineState, provider::ProviderProfile, switching::SwitchError},
    protocol::{ConversationAction, ConversationUpdate},
};

pub use matou_native_runtime::owner::ConversationMode;

pub trait RuntimeSender {
    fn send_conversation(&self, generation: u64, card: &str, action: ConversationAction) -> bool;
}

use crate::{conversation_view::ConversationView, skin_engine::ResolvedSkin};

#[derive(Default)]
pub struct ConversationWiring {
    modes: HashMap<String, ConversationMode>,
    pending_modes: HashMap<String, ConversationMode>,
    pub switch_status: HashMap<String, SwitchStatus>,
    pub terminal_frames_pending: HashSet<String>,
    inspected: HashSet<String>,
    history_cards: HashSet<String>,
    views: HashMap<String, Entity<ConversationView>>,
}

#[derive(Debug)]
pub enum SwitchStatus {
    InProgress,
    Failed(SwitchError),
    BackfillFailed,
    TasksStopped(std::time::Instant),
}

impl ConversationWiring {
    pub fn inspect<R: RuntimeSender>(&mut self, runtime: &R, generation: u64, card: &str) {
        if !self.inspected.contains(card)
            && send(runtime, generation, card, ConversationAction::Inspect)
        {
            self.inspected.insert(card.into());
        }
    }

    pub fn mode(&self, card: &str) -> ConversationMode {
        self.modes.get(card).copied().unwrap_or_default()
    }

    pub fn update_mode(&mut self, card: &str, mode: ConversationMode) -> bool {
        let changed = self.mode(card) != mode;
        self.modes.insert(card.into(), mode);
        if changed && self.history_cards.remove(card) {
            self.views.remove(card);
        }
        self.inspected.insert(card.into());
        if mode == ConversationMode::Terminal && !self.history_cards.contains(card) {
            self.views.remove(card);
        }
        if self.pending_modes.get(card) == Some(&mode) {
            self.pending_modes.remove(card);
            true
        } else {
            false
        }
    }

    pub fn reject_mode_change(&mut self, card: &str) -> bool {
        self.pending_modes.remove(card).is_some()
    }

    pub fn change_mode(
        &mut self,
        runtime: &impl RuntimeSender,
        generation: u64,
        card: &str,
        mode: ConversationMode,
    ) -> bool {
        if self.pending_modes.contains_key(card) {
            return true;
        }
        let sent = send(runtime, generation, card, ConversationAction::SetMode { mode });
        if sent {
            self.pending_modes.insert(card.into(), mode);
        }
        sent
    }

    pub fn send_switch_action(
        &self, runtime: &impl RuntimeSender, generation: u64, card: &str, action: ConversationAction,
    ) -> bool {
        send(runtime, generation, card, action)
    }

    pub fn blocks_input(&self, card: &str) -> bool {
        matches!(self.switch_status.get(card),
            Some(SwitchStatus::InProgress | SwitchStatus::Failed(
                SwitchError::StopUnconfirmed | SwitchError::RecoveryFailed { .. }
            )))
    }

    pub fn visible_view(&self, card: &str) -> Option<&Entity<ConversationView>> {
        (self.mode(card) == ConversationMode::Conversation || self.history_cards.contains(card))
            .then(|| self.views.get(card))
            .flatten()
    }

    pub fn open_history(&mut self, card: &str) {
        self.history_cards.insert(card.into());
    }

    pub fn close_history(&mut self, card: &str) {
        self.history_cards.remove(card);
        if self.mode(card) == ConversationMode::Terminal {
            self.views.remove(card);
        }
    }

    pub fn set_skin(&self, skin: &Arc<ResolvedSkin>, cx: &mut App) {
        for view in self.views.values() {
            view.update(cx, |view, cx| view.set_skin(skin.clone(), cx));
        }
    }

    pub fn remove(&mut self, card: &str) {
        self.reject_mode_change(card);
        self.switch_status.remove(card);
        self.terminal_frames_pending.remove(card);
        self.views.remove(card);
        self.modes.remove(card);
        self.inspected.remove(card);
        self.history_cards.remove(card);
    }

    pub fn disconnect(&mut self, cx: &mut App) {
        self.inspected.clear();
        self.pending_modes.clear();
        self.terminal_frames_pending.clear();
        for view in self.views.values() {
            view.update(cx, |view, cx| {
                view.history_disconnected();
                view.set_engine(EngineState::Recovering, cx);
            });
        }
    }

    pub fn apply(&self, card: &str, update: ConversationUpdate, cx: &mut App) {
        if let Some(view) = self.views.get(card) {
            view.update(cx, |view, cx| view.handle_runtime_update(update, cx));
        }
    }

    pub fn mount<R: RuntimeSender + Clone + 'static>(
        &mut self,
        runtime: &R,
        generation: u64,
        card: &str,
        provider: Option<ProviderProfile>,
        skin: Arc<ResolvedSkin>,
        cx: &mut App,
    ) -> Entity<ConversationView> {
        let created = !self.views.contains_key(card);
        let view = self
            .views
            .entry(card.into())
            .or_insert_with(|| cx.new(|cx| ConversationView::new(skin, cx)))
            .clone();
        let bridge: Arc<dyn Fn(ConversationAction) -> bool> = Arc::new({
            let runtime = runtime.clone();
            let card = card.to_owned();
            move |action| send(&runtime, generation, &card, action)
        });
        view.update(cx, |view, _| {
            view.configure_provider(provider);
            view.send_action = Some(bridge.clone());
            view.send_command = Some(Arc::new({
                let bridge = bridge.clone();
                move |command| bridge(ConversationAction::Worker(command))
            }));
            view.retry = Some(Arc::new(move || {
                bridge(ConversationAction::Retry)
            }));
        });
        // The view now exists, so ask the runtime for an idempotent current
        // snapshot. This closes the startup window where Ready arrived before
        // the desktop had mounted the surface.
        if created {
            let _ = send(runtime, generation, card, ConversationAction::Inspect);
        }
        view
    }
}

fn send(
    runtime: &impl RuntimeSender,
    generation: u64,
    card: &str,
    action: ConversationAction,
) -> bool {
    runtime.send_conversation(generation, card, action)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn blocks_input_only_for_switches_that_leave_the_session_unavailable() {
        let card = "switch-state-card";
        let mut wiring = ConversationWiring::default();
        let expected = [
            (Some(SwitchStatus::InProgress), true),
            (
                Some(SwitchStatus::Failed(SwitchError::StopUnconfirmed)),
                true,
            ),
            (
                Some(SwitchStatus::Failed(SwitchError::RecoveryFailed {
                    old_engine: "old".into(),
                    new_engine: "new".into(),
                })),
                true,
            ),
            (
                Some(SwitchStatus::Failed(SwitchError::NeedsConfirmation {
                    pending: true,
                    running: true,
                })),
                false,
            ),
            (
                Some(SwitchStatus::Failed(SwitchError::WaitingForIdentity)),
                false,
            ),
            (
                Some(SwitchStatus::Failed(SwitchError::RolledBack {
                    new_engine: "terminal".into(),
                    stopped_tasks: false,
                })),
                false,
            ),
            (
                Some(SwitchStatus::Failed(SwitchError::Unavailable(
                    "offline".into(),
                ))),
                false,
            ),
            (Some(SwitchStatus::BackfillFailed), false),
            (None, false),
        ];

        for (status, blocks) in expected {
            wiring.switch_status.clear();
            if let Some(status) = status {
                wiring.switch_status.insert(card.into(), status);
            }
            assert_eq!(wiring.blocks_input(card), blocks);
        }
    }

    #[::core::prelude::v1::test]
    fn removing_a_completed_card_clears_a_stale_switch_failure() {
        let card = "completed-switch-card";
        let mut wiring = ConversationWiring::default();
        wiring.switch_status.insert(
            card.into(),
            SwitchStatus::Failed(SwitchError::RecoveryFailed {
                old_engine: "old".into(),
                new_engine: "new".into(),
            }),
        );
        assert!(wiring.blocks_input(card));

        wiring.remove(card);

        assert!(!wiring.blocks_input(card));
    }
}
