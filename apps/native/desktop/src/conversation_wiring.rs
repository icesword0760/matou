use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui::{App, AppContext, Entity};
use matou_native_runtime::{
    conversation::{EngineState, provider::ProviderProfile, switching::SwitchError},
    host::Command,
    protocol::{ConversationAction, ConversationUpdate},
};

pub use matou_native_runtime::owner::ConversationMode;

use crate::{
    conversation_view::ConversationView, runtime_bridge::RuntimeCommands, skin_engine::ResolvedSkin,
};

#[derive(Default)]
pub(crate) struct ConversationWiring {
    modes: HashMap<String, ConversationMode>,
    pending_modes: HashMap<String, ConversationMode>,
    pub(crate) switch_status: HashMap<String, SwitchStatus>,
    pub(crate) terminal_frames_pending: HashSet<String>,
    inspected: HashSet<String>,
    history_cards: HashSet<String>,
    views: HashMap<String, Entity<ConversationView>>,
}

#[derive(Debug)]
pub(crate) enum SwitchStatus {
    InProgress,
    Failed(SwitchError),
    BackfillFailed,
}

impl ConversationWiring {
    pub(crate) fn inspect(&mut self, runtime: &RuntimeCommands, generation: u64, card: &str) {
        if !self.inspected.contains(card)
            && send(runtime, generation, card, ConversationAction::Inspect)
        {
            self.inspected.insert(card.into());
        }
    }

    pub(crate) fn mode(&self, card: &str) -> ConversationMode {
        self.modes.get(card).copied().unwrap_or_default()
    }

    pub(crate) fn update_mode(&mut self, card: &str, mode: ConversationMode) -> bool {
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

    pub(crate) fn reject_mode_change(&mut self, card: &str) -> bool {
        self.pending_modes.remove(card).is_some()
    }

    pub(crate) fn change_mode(
        &mut self,
        runtime: &RuntimeCommands,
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

    pub(crate) fn send_switch_action(
        &self, runtime: &RuntimeCommands, generation: u64, card: &str, action: ConversationAction,
    ) -> bool {
        send(runtime, generation, card, action)
    }

    pub(crate) fn blocks_input(&self, card: &str) -> bool {
        matches!(self.switch_status.get(card),
            Some(SwitchStatus::InProgress | SwitchStatus::Failed(
                SwitchError::StopUnconfirmed | SwitchError::RecoveryFailed { .. }
            )))
    }

    pub(crate) fn visible_view(&self, card: &str) -> Option<&Entity<ConversationView>> {
        (self.mode(card) == ConversationMode::Conversation || self.history_cards.contains(card))
            .then(|| self.views.get(card))
            .flatten()
    }

    pub(crate) fn open_history(&mut self, card: &str) {
        self.history_cards.insert(card.into());
    }

    pub(crate) fn close_history(&mut self, card: &str) {
        self.history_cards.remove(card);
        if self.mode(card) == ConversationMode::Terminal {
            self.views.remove(card);
        }
    }

    pub(crate) fn set_skin(&self, skin: &Arc<ResolvedSkin>, cx: &mut App) {
        for view in self.views.values() {
            view.update(cx, |view, cx| view.set_skin(skin.clone(), cx));
        }
    }

    pub(crate) fn remove(&mut self, card: &str) {
        self.reject_mode_change(card);
        self.switch_status.remove(card);
        self.terminal_frames_pending.remove(card);
        self.views.remove(card);
        self.modes.remove(card);
        self.inspected.remove(card);
        self.history_cards.remove(card);
    }

    pub(crate) fn disconnect(&mut self, cx: &mut App) {
        self.inspected.clear();
        self.pending_modes.clear();
        self.terminal_frames_pending.clear();
        for view in self.views.values() {
            view.update(cx, |view, cx| view.set_engine(EngineState::Recovering, cx));
        }
    }

    pub(crate) fn apply(&self, card: &str, update: ConversationUpdate, cx: &mut App) {
        if let Some(view) = self.views.get(card) {
            view.update(cx, |view, cx| view.handle_runtime_update(update, cx));
        }
    }

    pub(crate) fn mount(
        &mut self,
        runtime: &RuntimeCommands,
        generation: u64,
        card: &str,
        provider: Option<ProviderProfile>,
        skin: Arc<ResolvedSkin>,
        cx: &mut App,
    ) -> Entity<ConversationView> {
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
            view.configure_fixture(provider);
            view.send_action = Some(bridge.clone());
            view.send_command = Some(Arc::new({
                let bridge = bridge.clone();
                move |command| bridge(ConversationAction::Worker(command))
            }));
            view.retry = Some(Arc::new(move || {
                bridge(ConversationAction::Retry);
            }));
        });
        view
    }
}

fn send(
    runtime: &RuntimeCommands,
    generation: u64,
    card: &str,
    action: ConversationAction,
) -> bool {
    runtime
        .send_at(
            generation,
            Command::Conversation {
                card_id: card.into(),
                action,
            },
        )
        .is_ok()
}
