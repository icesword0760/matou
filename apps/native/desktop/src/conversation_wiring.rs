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

use crate::conversation_view::composer::{ComposerRequest, ComposerSnapshot};

pub trait RuntimeSender {
    fn composer_request(&self, generation: u64, card: &str, request: ComposerRequest) -> bool {
        use crate::conversation_view::composer::Material;
        use matou_native_runtime::protocol::ComposerAction;
        let action = match request {
            ComposerRequest::ReadChange {scope,request_id,range}=>ComposerAction::ReadChange{scope,request_id,range},
            ComposerRequest::McpInventory{scope,request_id}=>ComposerAction::McpInventory{scope,request_id},
            ComposerRequest::SkillText {scope,request_id,skill} => ComposerAction::SkillText {scope,request_id,skill},
            ComposerRequest::Drafts { scope,generation,version, action } => ComposerAction::Drafts {scope,generation,version,action},
            ComposerRequest::Continuation { scope, action } => ComposerAction::Continuation { scope, action },
            ComposerRequest::Stop {
                op_id,
                scope,
                revision,
                expected_turn,
            } => ComposerAction::Stop {
                op_id,
                scope,
                revision,
                expected_turn,
            },
            ComposerRequest::Material(Material::Search(s)) => ComposerAction::Find(s),
            ComposerRequest::Material(Material::Select(s, key)) if key.connection == generation => {
                ComposerAction::Select(s, key)
            }
            ComposerRequest::EditMaterial(req) => ComposerAction::Material(req),
            ComposerRequest::RetryDiscovery { scope, sequence } => ComposerAction::RetryDiscovery { scope, sequence },
            ComposerRequest::Refresh(_) => ComposerAction::Refresh,
            ComposerRequest::RefreshCommands { scope } => ComposerAction::RefreshCommands { scope },
            ComposerRequest::CommandPanel {scope,request_id,input} =>
                ComposerAction::CommandPanel {scope,request_id,input},
            ComposerRequest::StageArchive { key, request_id, folder } if key.connection == generation => {
                ComposerAction::StageArchive { key, request_id, folder }
            }
            ComposerRequest::ViewDiff { key, request_id } if key.connection == generation => {
                ComposerAction::ViewDiff { scope: key.scope, revision: key.revision, request_id }
            }
            ComposerRequest::Submit(op) if op.binding.key.connection == generation => {
                ComposerAction::Bind(op)
            }
            _ => return false,
        };
        self.send_conversation(generation, card, ConversationAction::Composer(action))
    }
    fn send_conversation(&self, generation: u64, card: &str, action: ConversationAction) -> bool;
}

use crate::{conversation_view::ConversationView, skin_engine::ResolvedSkin};

#[derive(Default)]
pub struct ConversationWiring {
    modes: HashMap<String, ConversationMode>,
    pending_modes: HashMap<String, ConversationMode>,
    awaiting_choice: HashSet<String>,
    pub switch_status: HashMap<String, SwitchStatus>,
    pub terminal_frames_pending: HashSet<String>,
    // The scene graph only includes the visible tab. A hidden terminal has
    // no ConversationView, but it still receives mode changes for its agent.
    inspected: HashMap<String, Option<ProviderProfile>>,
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
    pub fn inspect<R: RuntimeSender>(
        &mut self,
        runtime: &R,
        generation: u64,
        card: &str,
        provider: Option<ProviderProfile>,
    ) {
        if provider.is_none() {
            if self.modes.contains_key(card)
                || self.views.contains_key(card)
                || self.inspected.get(card).is_some_and(Option::is_some)
            {
                self.remove(card);
            }
            return;
        }
        if let Some(known) = self.inspected.get_mut(card) {
            if *known != provider {
                *known = provider;
                let was_conversation = self.mode(card) == ConversationMode::Conversation;
                self.views.remove(card);
                self.modes.remove(card);
                if was_conversation {
                    self.pending_modes
                        .insert(card.into(), ConversationMode::Conversation);
                }
                let _ = send(runtime, generation, card, ConversationAction::Inspect);
            }
        } else if send(runtime, generation, card, ConversationAction::Inspect) {
            self.inspected.insert(card.into(), provider);
        }
    }

    pub fn prepare_reconfigure(&mut self, card: &str, to_plain_shell: bool) {
        self.remove(card);
        if !to_plain_shell {
            self.track_agent_view(card, ConversationMode::Conversation);
        }
    }

    pub fn inspected_provider(&self, card: &str) -> Option<ProviderProfile> {
        self.inspected.get(card).copied().flatten()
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
        self.inspected.entry(card.into()).or_default();
        if mode == ConversationMode::Conversation {
            // A frame delayed until the tab is revisited must never undo a later switch.
            self.terminal_frames_pending.remove(card);
        }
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

    pub fn checking_mode(&self, card: &str) -> bool {
        self.pending_modes.contains_key(card)
            && !matches!(self.switch_status.get(card), Some(SwitchStatus::InProgress))
    }

    pub fn finish_agent_view(&mut self) {
        // The settings window may have closed or changed cards during the switch.
        self.pending_modes.clear();
    }

    pub fn track_agent_view(&mut self, id: &str, mode: ConversationMode) {
        if self.mode(id) != mode {
            self.pending_modes.insert(id.into(), mode);
        }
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
        self.pending_modes.contains_key(card) || matches!(self.switch_status.get(card),
            Some(SwitchStatus::InProgress | SwitchStatus::Failed(
                SwitchError::StopUnconfirmed | SwitchError::RecoveryFailed { .. }
            )))
    }

    pub fn visible_view(&self, card: &str) -> Option<&Entity<ConversationView>> {
        (self.mode(card) == ConversationMode::Conversation || self.history_cards.contains(card))
            .then(|| self.views.get(card))
            .flatten()
    }

    pub fn mounted_views(&self) -> impl Iterator<Item = (&String, &Entity<ConversationView>)> {
        self.views.iter()
    }

    pub fn menu_handles_tab(&self, reverse: bool, window: &gpui::Window, cx: &App) -> bool {
        self.views.values().any(|view| view.read(cx).menu_handles_tab(reverse, window, cx))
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

    pub(crate) fn apply_preferences(&self,store:&crate::conversation_preferences::Store,cx:&mut App) {
        for view in self.views.values() {
            view.update(cx,|v,cx| {
                v.preferences=store.effective(v.workspace_id.as_deref());
                cx.notify();
            })
        }
    }

    pub fn set_skin(&self, skin: &Arc<ResolvedSkin>, cx: &mut App) {
        for view in self.views.values() {
            view.update(cx, |view, cx| view.set_skin(skin.clone(), cx));
        }
    }

    pub fn is_awaiting_choice(&self, card: &str) -> bool {
        self.awaiting_choice.contains(card)
    }

    pub fn set_awaiting_choice(&mut self, card: &str, awaiting: bool, cx: &mut App) {
        if awaiting {
            self.awaiting_choice.insert(card.into());
        } else {
            self.awaiting_choice.remove(card);
        }
        if let Some(view) = self.views.get(card) {
            view.update(cx, |view, cx| {
                view.handle_runtime_update(ConversationUpdate::AwaitingAgentChoice(awaiting), cx);
            });
        }
    }

    pub fn remove(&mut self, card: &str) {
        self.reject_mode_change(card);
        self.awaiting_choice.remove(card);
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
        self.awaiting_choice.clear();
        self.terminal_frames_pending.clear();
        for view in self.views.values() {
            view.update(cx, |view, cx| {
                view.composer.disconnect();
                view.history_disconnected();
                view.input.disconnected(cx);
                view.set_engine(EngineState::Recovering, cx);
            });
        }
    }

    pub fn update_composer(&self, card: &str, update: ComposerSnapshot, cx: &mut App) {
        if let Some(view) = self.views.get(card) {
            view.update(cx, |view, cx| view.install_composer(update, cx));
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
        let awaiting_choice = self.awaiting_choice.contains(card);
        view.update(cx, |view, _| {
            view.configure_provider(provider);
            if awaiting_choice {
                view.launchpad.awaiting_choice = true;
            }
            view.composer.card = Some(card.into());
            if view.composer.connection != generation {
                view.composer.disconnect();
                view.composer.connection = generation;
            }
            view.composer.request = Some(Arc::new({
                let runtime = runtime.clone();
                let card = card.to_owned();
                move |request| runtime.composer_request(generation, &card, request)
            }));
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

#[cfg(test)]
#[::core::prelude::v1::test]
fn disconnect_then_same_inspect_unblocks_draft_edits() {
    use crate::{conversation_input, skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use gpui::{EntityInputHandler, TestAppContext};
    use matou_native_runtime::protocol::ConversationDraft;
    use std::sync::Mutex;
    for composition in [false, true] {
        let mut cx = TestAppContext::single();
        let mut wiring = ConversationWiring::default();
        let card = uuid::Uuid::new_v4().to_string();
        let actions = Arc::new(Mutex::new(Vec::new()));
        let capture = actions.clone();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(move |action| {
                capture.lock().unwrap().push(action);
                true
            }));
            view
        });
        let base = ConversationDraft { view: Default::default(), generation: "g".into(), version: 3, text: "A".into() };
        let entity = host.update(&mut cx, |view, window, cx| {
            view.handle_runtime_update(ConversationUpdate::Draft(base.clone()), cx);
            view.input.draft.update(cx, |e, cx| {
                if composition {
                    e.replace_and_mark_text_in_range(Some(1..1), "x", None, window, cx);
                } else {
                    e.replace_text_in_range(Some(1..1), "B", window, cx);
                }
            });
            conversation_input::sync_editor(view, cx);
            cx.entity()
        }).unwrap();
        wiring.views.insert(card.clone(), entity);
        let Some(ConversationAction::EditDraft { request_id: old, .. }) = actions.lock().unwrap().pop() else { panic!() };
        cx.update(|cx| {
            wiring.apply(&card, conversation_input::reconnect_order_tests::ready("original", 1), cx);
            wiring.disconnect(cx);
        });
        host.update(&mut cx, |view, window, cx| {
            view.input.draft.update(cx, |e, cx| {
                if composition { e.replace_and_mark_text_in_range(None, "", None, window, cx); }
                else { e.paste_text("C", cx); }
            });
        }).unwrap();
        assert!(actions.lock().unwrap().is_empty());
        cx.update(|cx| wiring.apply(&card, ConversationUpdate::Draft(base.clone()), cx));
        assert!(actions.lock().unwrap().is_empty());
        cx.update(|cx| wiring.apply(&card, conversation_input::reconnect_order_tests::ready("original", 1), cx));
        let Some(ConversationAction::EditDraft { request_id, text, composing, .. }) =
            actions.lock().unwrap().pop() else { panic!() };
        assert_ne!(request_id, old);
        assert!(!composing);
        assert_eq!(text, if composition { "A" } else { "ABC" });
        let version = if composition { 3 } else { 4 };
        cx.update(|cx| {
            wiring.apply(&card, ConversationUpdate::DraftEdited {
                draft: base.clone(), request_id: old, accepted: false,
            }, cx);
            wiring.apply(&card, ConversationUpdate::DraftEdited {
                draft: ConversationDraft { text, version, ..base }, request_id, accepted: true,
            }, cx);
        });
        host.update(&mut cx, |view, _, cx| {
            view.set_engine(EngineState::Ready {
                idle: true, root_running: false, waiting: false, background_tasks: 0,
            }, cx);
            conversation_input::send(view, cx);
        }).unwrap();
        assert!(matches!(actions.lock().unwrap().as_slice(),
            [ConversationAction::SubmitDraft { version: v, .. }] if *v == version));
    }
}
