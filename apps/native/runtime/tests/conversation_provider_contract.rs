#![cfg(feature = "conversation-fake")]

use std::{path::PathBuf, time::Duration};

use matou_native_runtime::conversation::{
    Adapter, ConversationEvent, ProviderId, SendInput, SendIntent, StartSpec,
    provider::{ProviderProfile, fixture_adapter, real_adapter},
};

fn spec(provider: ProviderId) -> StartSpec {
    StartSpec {
        provider,
        card_id: format!("{provider:?}-card"),
        generation: 7,
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
    }
}

#[test]
fn conversation_provider_factory_binds_each_fixture_and_constructs_each_real_adapter() {
    for provider in [
        ProviderId::Claude,
        ProviderId::Codex,
        ProviderId::Antigravity,
        ProviderId::Dsh,
    ] {
        let spec = spec(provider);
        let profile = ProviderProfile::for_provider(provider).unwrap();
        assert_eq!(
            ProviderProfile::for_card_kind(profile.card_kind())
                .unwrap()
                .id(),
            provider
        );
        let mut fake = fixture_adapter(&spec, None, Vec::new()).unwrap();
        assert_eq!(fake.list_commands(), profile.fixture_commands());
        let mut wrong = spec.clone();
        wrong.card_id = "other-card".into();
        assert_eq!(fake.start(wrong).unwrap_err().code, "wrong_identity");
        let mut wrong_provider = spec.clone();
        wrong_provider.provider = if provider == ProviderId::Dsh {
            ProviderId::Claude
        } else {
            ProviderId::Dsh
        };
        assert_eq!(
            fake.start(wrong_provider).unwrap_err().code,
            "wrong_identity"
        );
        assert!(profile.messages_and_tools);
        let session_id = fake.start(spec.clone()).unwrap();
        let ready = fake.poll(Duration::ZERO).unwrap().remove(0);
        assert_eq!(ready.event, ConversationEvent::Ready);
        assert_eq!(ready.meta.provider, provider);
        assert_eq!(ready.meta.card_id, spec.card_id);
        assert_eq!(ready.meta.generation, spec.generation);
        assert_eq!(ready.meta.session_id, session_id);
        assert_eq!(
            fake.send(SendInput {
                text: "busy input".into(),
                attachments: Vec::new(),
                intent: SendIntent::QueueNext,
            })
            .unwrap_err()
            .code,
            "unsupported"
        );
        drop(real_adapter(spec).unwrap());
    }

    let dsh = ProviderProfile::for_provider(ProviderId::Dsh).unwrap();
    assert_eq!(dsh.card_kind(), "dsh");
    assert!(dsh.active_input.is_none());
    assert!(!dsh.approval_input_edit);
    assert!(dsh.native_question_cancel);
    assert!(ProviderProfile::for_card_kind("shell").is_err());
    assert!(fixture_adapter(&spec(ProviderId::Dsh), None, Vec::new()).is_ok());
    drop(real_adapter(spec(ProviderId::Dsh)).unwrap());
}

#[test]
fn old_question_envelopes_without_a_cancel_field_remain_readable() {
    let question: ConversationEvent = serde_json::from_value(serde_json::json!({
        "QuestionRequested": {"request_id":"old", "questions":[]}
    }))
    .unwrap();
    assert!(matches!(
        question,
        ConversationEvent::QuestionRequested {
            cancel_supported: false,
            ..
        }
    ));
}
