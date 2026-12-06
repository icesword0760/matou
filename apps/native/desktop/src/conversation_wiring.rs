use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use gpui::{App, AppContext, Entity};
use matou_native_runtime::{
    conversation::EngineState,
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
    pending_mode: Option<(String, ConversationMode)>,
    inspected: HashSet<String>,
    history_cards: HashSet<String>,
    views: HashMap<String, Entity<ConversationView>>,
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
        self.modes.insert(card.into(), mode);
        self.inspected.insert(card.into());
        if self
            .pending_mode
            .as_ref()
            .is_some_and(|(id, requested)| id == card && *requested == mode)
        {
            self.pending_mode = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn reject_mode_change(&mut self, card: &str) -> bool {
        if self.pending_mode.as_ref().is_some_and(|(id, _)| id == card) {
            self.pending_mode = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn change_mode(
        &mut self,
        runtime: &RuntimeCommands,
        generation: u64,
        card: &str,
        mode: ConversationMode,
    ) -> bool {
        let sent = send(
            runtime,
            generation,
            card,
            ConversationAction::SetMode { mode },
        );
        if sent {
            self.pending_mode = Some((card.into(), mode));
        }
        sent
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
    }

    pub(crate) fn set_skin(&self, skin: &Arc<ResolvedSkin>, cx: &mut App) {
        for view in self.views.values() {
            view.update(cx, |view, cx| view.set_skin(skin.clone(), cx));
        }
    }

    pub(crate) fn remove(&mut self, card: &str) {
        self.reject_mode_change(card);
        self.views.remove(card);
        self.modes.remove(card);
        self.inspected.remove(card);
        self.history_cards.remove(card);
    }

    pub(crate) fn disconnect(&mut self, cx: &mut App) {
        self.inspected.clear();
        self.pending_mode = None;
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
