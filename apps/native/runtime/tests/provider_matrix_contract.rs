#![cfg(feature = "conversation-fake")]

use std::{path::PathBuf, time::Duration};

use matou_native_runtime::conversation::{
    Adapter, ProviderId, SendInput, SendIntent, StartSpec,
    provider::{ProviderProfile, fixture_adapter},
};

#[derive(Debug, Clone, Copy)]
struct Expected {
    provider: ProviderId,
    card_kind: &'static str,
    approval_input_edit: bool,
    question_cancel: bool,
    active_input: Option<SendIntent>,
}

#[test]
fn four_provider_five_class_matrix_only_opens_verified_actions() {
    let expected = [
        Expected {
            provider: ProviderId::Claude,
            card_kind: "claude-code",
            approval_input_edit: true,
            question_cancel: true,
            active_input: None,
        },
        Expected {
            provider: ProviderId::Codex,
            card_kind: "codex",
            approval_input_edit: false,
            question_cancel: false,
            active_input: Some(SendIntent::SteerCurrent),
        },
        Expected {
            provider: ProviderId::Antigravity,
            card_kind: "antigravity",
            approval_input_edit: false,
            question_cancel: true,
            active_input: None,
        },
        Expected {
            provider: ProviderId::Dsh,
            card_kind: "dsh",
            approval_input_edit: false,
            question_cancel: true,
            active_input: None,
        },
    ];

    for item in expected {
        let profile = ProviderProfile::for_provider(item.provider).unwrap();
        assert_eq!(profile.card_kind(), item.card_kind);

        // Messages/tools and stop/recovery are shared by every verified adapter.
        assert!(profile.messages_and_tools);
        assert!(!profile.fixture_commands().is_empty());
        assert_eq!(profile.send_intent(false).unwrap(), SendIntent::NewTurn);

        // Permission editing and question cancellation are rendered only when
        // the adapter's protocol contract provides them.
        assert_eq!(profile.approval_input_edit, item.approval_input_edit);
        assert_eq!(profile.native_question_cancel, item.question_cancel);

        // A running-turn action is an open control only for the provider that
        // exposes that protocol method. Queueing stays closed for all four.
        assert_eq!(profile.active_input, item.active_input);
        match item.active_input {
            Some(intent) => assert_eq!(profile.send_intent(true).unwrap(), intent),
            None => assert_eq!(profile.send_intent(true).unwrap_err().code, "unsupported"),
        }
        assert!(!profile.queue_reason.is_empty());

        let spec = StartSpec {
            provider: item.provider,
            card_id: format!("matrix-{item:?}"),
            generation: 1,
            cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        };
        let mut adapter = fixture_adapter(&spec, None, Vec::new()).unwrap();
        adapter.start(spec).unwrap();
        assert_eq!(
            adapter
                .send(SendInput {
                    text: "queued".into(),
                    attachments: Vec::new(),
                    intent: SendIntent::QueueNext,
                })
                .unwrap_err()
                .code,
            "unsupported"
        );
        let _ = adapter.poll(Duration::ZERO);
    }
}
