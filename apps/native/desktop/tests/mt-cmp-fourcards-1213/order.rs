use crate::{
    conversation_wiring::{ConversationWiring, RuntimeSender},
    skin_engine::resolve_builtin_skin,
    theme_tokens::AppTheme,
};
use matou_native_runtime::{
    conversation::{
        ConversationEvent, EventEnvelope, EventMeta, ProviderId, history::ReplayBinding,
        provider::ProviderProfile,
    },
    protocol::ConversationUpdate as Update,
};
use std::sync::{Arc, Mutex};

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<ConversationAction>>>);
impl RuntimeSender for Sink {
    fn send_conversation(&self, g: u64, card: &str, a: ConversationAction) -> bool {
        assert_eq!(card, "card");
        if !matches!(a, ConversationAction::Inspect) {
            assert_eq!(g, 2);
            self.0.lock().unwrap().push(a);
        }
        true
    }
}
pub(crate) fn ready(id: &str, g: u64) -> Update {
    Update::Envelope(EventEnvelope {
        meta: EventMeta {
            provider: ProviderId::Codex,
            card_id: "card".into(),
            session_id: id.into(),
            generation: g,
            sequence: 1,
        },
        event: ConversationEvent::Ready,
    })
}
fn binding(id: &str, g: u64) -> Update {
    Update::HistoryBinding(ReplayBinding {
        provider: ProviderId::Codex,
        session_id: id.into(),
        snapshot: format!("s{g}"),
        generation: g,
        read_on_mount: false,
    })
}
fn draft(g: &str, text: &str) -> Update {
    Update::Draft(ConversationDraft {
        view: Default::default(),
        generation: g.into(),
        version: 1,
        text: text.into(),
    })
}
fn scenario(test: impl FnOnce(&mut ConversationWiring, Entity<ConversationView>, Sink, &mut App)) {
    let cx = TestAppContext::single();
    cx.update(|cx| {
        let mut w = ConversationWiring::default();
        let sink = Sink::default();
        let v = mount(&mut w, &sink, 1, cx);
        test(&mut w, v, sink, cx);
    });
}
fn mount(w: &mut ConversationWiring, s: &Sink, g: u64, cx: &mut App) -> Entity<ConversationView> {
    w.mount(
        s,
        g,
        "card",
        Some(ProviderProfile::for_provider(ProviderId::Codex).unwrap()),
        resolve_builtin_skin(AppTheme::Light, 0),
        cx,
    )
}
fn reconnect(w: &mut ConversationWiring, v: &Entity<ConversationView>, s: &Sink, cx: &mut App) {
    w.disconnect(cx);
    assert_eq!(mount(w, s, 2, cx), *v);
    w.inspect(
        s,
        2,
        "card",
        ProviderProfile::for_provider(ProviderId::Codex).ok(),
    );
}
fn keep(w: &mut ConversationWiring, v: &Entity<ConversationView>, s: &Sink, cx: &mut App) {
    w.apply("card", draft("old", "mine"), cx);
    w.apply("card", ready("A", 8), cx);
    reconnect(w, v, s, cx);
    w.apply("card", draft("replacement", ""), cx);
    v.update(cx, |v, cx| {
        assert!(v.input.conflict);
        resolve_draft_conflict(v, true, cx)
    });
    assert!(s.0.lock().unwrap().is_empty());
}
#[::core::prelude::v1::test]
fn rejected_old_ready_cannot_release_local_input() {
    for replay in [true, false] {
        scenario(|w, v, s, cx| {
            keep(w, &v, &s, cx);
            if replay {
                w.apply("card", binding("B", 3), cx);
            }
            w.apply("card", ready("B", 3), cx);
            w.apply("card", ready("A", if replay { 4 } else { 2 }), cx);
            w.apply("card", draft("replacement", ""), cx);
            assert!(
                s.0.lock().unwrap().is_empty(),
                "late Ready escaped, binding={replay}"
            );
            assert_eq!(v.read(cx).input.draft.read(cx).text, "mine");
        });
    }
}
#[::core::prelude::v1::test]
fn original_ready_after_final_draft_flushes_once() {
    for replay in [false, true] {
        scenario(|w, v, s, cx| {
            keep(w, &v, &s, cx);
            if replay {
                w.apply("card", binding("A", 1), cx);
            }
            w.apply("card", ready("A", 1), cx);
            w.apply("card", ready("A", 1), cx);
            assert!(
                matches!(s.0.lock().unwrap().as_slice(),[ConversationAction::EditDraft{generation,text,..}] if generation=="replacement" && text=="mine")
            );
        });
    }
}
#[::core::prelude::v1::test]
fn unknown_original_cannot_be_proved_by_identical_snapshot() {
    scenario(|w, v, s, cx| {
        w.apply("card", draft("same", "mine"), cx);
        reconnect(w, &v, &s, cx);
        w.apply("card", draft("same", "mine"), cx);
        w.apply("card", ready("B", 1), cx);
        v.update(cx, |v, cx| {
            v.input.draft.update(cx, |e, cx| e.paste_text("x", cx));
            sync_editor(v, cx)
        });
        assert!(s.0.lock().unwrap().is_empty());
    });
}
#[::core::prelude::v1::test]
fn empty_first_card_can_start() {
    scenario(|w, v, s, cx| {
        w.apply("card", draft("old", ""), cx);
        reconnect(w, &v, &s, cx);
        w.apply("card", draft("new", ""), cx);
        w.apply("card", ready("B", 1), cx);
        v.update(cx, |v, cx| {
            v.input.draft.update(cx, |e, cx| e.paste_text("x", cx));
            sync_editor(v, cx)
        });
        assert!(
            matches!(s.0.lock().unwrap().as_slice(),[ConversationAction::EditDraft{text,..}] if text=="x")
        );
    });
}

#[::core::prelude::v1::test]
fn replay_generation_and_card_must_match_before_resume() {
    scenario(|w, v, s, cx| {
        w.apply("card", binding("A", 8), cx);
        keep(w, &v, &s, cx);
        w.apply("card", binding("A", 3), cx);
        w.apply("card", ready("A", 2), cx);
        let Update::Envelope(mut foreign) = ready("A", 4) else {
            unreachable!()
        };
        foreign.meta.card_id = "other".into();
        w.apply("card", Update::Envelope(foreign), cx);
        assert!(s.0.lock().unwrap().is_empty());
        w.apply("card", ready("A", 3), cx);
        assert!(
            matches!(s.0.lock().unwrap().as_slice(),[ConversationAction::EditDraft{text,..}] if text=="mine")
        );
    });
}

#[::core::prelude::v1::test]
fn ready_alone_does_not_release_edits_before_inspect() {
    scenario(|w, v, s, cx| {
        w.apply("card", draft("same", ""), cx);
        w.apply("card", ready("A", 2), cx);
        reconnect(w, &v, &s, cx);
        v.update(cx, |v, cx| {
            v.input.draft.update(cx, |e, cx| e.paste_text("after", cx));
            sync_editor(v, cx);
        });
        w.apply("card", ready("A", 1), cx);
        assert!(s.0.lock().unwrap().is_empty());
        w.apply("card", draft("same", ""), cx);
        assert!(
            matches!(s.0.lock().unwrap().as_slice(),[ConversationAction::EditDraft{text,..}] if text=="after")
        );
    });
}

#[::core::prelude::v1::test]
fn no_snapshot_or_ready_before_disconnect_keeps_offline_text_local() {
    scenario(|w, v, s, cx| {
        v.update(cx, |v, cx| {
            v.input.draft.update(cx, |e, cx| e.paste_text("mine", cx))
        });
        reconnect(w, &v, &s, cx);
        w.apply("card", draft("new", ""), cx);
        w.apply("card", ready("B", 1), cx);
        assert_eq!(v.read(cx).input.draft.read(cx).text, "mine");
        assert!(s.0.lock().unwrap().is_empty());
    });
}
