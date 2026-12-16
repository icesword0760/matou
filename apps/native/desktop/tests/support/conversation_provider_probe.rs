use std::{
    ffi::{CString, c_char, c_void},
    path::PathBuf,
    time::{Duration, Instant},
};

use gpui::*;
use matou_native_runtime::{
    conversation::provider::ProviderProfile as Profile,
    conversation::{
        ApprovalDecision, ConversationEvent, EngineState, ProviderId, QuestionAnswer, SendInput,
        SendIntent, WorkerCommand,
    },
    owner::{ConversationMode, switch_fixture::SwitchFixture},
    protocol::{ConversationAction, ConversationUpdate},
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

pub use matou_native_desktop::{rename_input, skin_engine, theme_tokens};
#[path = "@SRC@/conversation_cards.rs"]
mod conversation_cards;
#[path = "@SRC@/conversation_input.rs"]
mod conversation_input;
#[path = "@SRC@/conversation_skin.rs"]
mod conversation_skin;
#[path = "@SRC@/conversation_states.rs"]
mod conversation_states;
mod conversation_view {
    use super::Profile;
    include!("@SRC@/conversation_view.rs");

    impl ConversationView {
        pub(crate) fn show_request(&mut self, id: Option<&str>, cx: &mut Context<Self>) {
            if let Some(id) = id {
                let item = self
                    .timeline
                    .items()
                    .iter()
                    .find(|item| item.id.native_id == id)
                    .unwrap();
                self.open_request(item.id.clone(), cx);
            } else {
                self.pinned_request = None;
                cx.notify();
            }
        }

        pub(crate) fn show_commands(&mut self, show: bool, cx: &mut Context<Self>) {
            self.command_menu_open = show;
            cx.notify();
        }

        pub(crate) fn connect_probe(&mut self, profile: Profile) {
            self.configure_fixture(Some(profile));
            self.send_action = Some(std::sync::Arc::new(|_| false));
        }
    }
}
use conversation_view::ConversationView;

unsafe extern "C" {
    fn spike_prepare_app() -> bool;
    fn spike_is_silent(view: *mut c_void) -> bool;
    fn spike_draw_hidden_frame(view: *mut c_void, path: *const c_char) -> bool;
}

const IDLE: EngineState = EngineState::Ready {
    idle: true,
    root_running: false,
    waiting: false,
    background_tasks: 0,
};
fn fixture_updates(
    fixture: &mut SwitchFixture,
    ready: impl Fn(&ConversationUpdate) -> bool,
) -> Vec<ConversationUpdate> {
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut updates = Vec::new();
    loop {
        let batch = fixture.take_updates().unwrap();
        let finished = batch.iter().any(&ready);
        updates.extend(batch);
        if finished {
            return updates;
        }
        assert!(
            Instant::now() < deadline,
            "fixture did not reach the screenshot state"
        );
    }
}

fn answer_request(update: &ConversationUpdate) -> Option<WorkerCommand> {
    let ConversationUpdate::Envelope(envelope) = update else {
        return None;
    };
    let meta = envelope.meta.clone();
    match &envelope.event {
        ConversationEvent::ApprovalRequested {
            request_id,
            options,
            ..
        } => Some(WorkerCommand::AnswerApproval {
            meta,
            request_id: request_id.clone(),
            decision: ApprovalDecision::Allow {
                option_id: options[0].id.clone(),
                updated_input: None,
            },
        }),
        ConversationEvent::QuestionRequested { request_id, .. } if request_id == "demo-form" => {
            Some(WorkerCommand::CancelQuestion {
                meta,
                request_id: request_id.clone(),
            })
        }
        ConversationEvent::QuestionRequested {
            request_id,
            questions,
            ..
        } => Some(WorkerCommand::AnswerQuestion {
            meta,
            request_id: request_id.clone(),
            answers: questions
                .iter()
                .map(|question| QuestionAnswer {
                    question_id: question.id.clone(),
                    selected_option_ids: vec![question.options[0].id.clone()],
                    free_text: None,
                })
                .collect(),
        }),
        _ => None,
    }
}

async fn capture(
    handle: WindowHandle<ConversationView>,
    cx: &mut AsyncApp,
    output: &std::path::Path,
    name: &str,
) {
    cx.background_executor()
        .timer(Duration::from_millis(125))
        .await;
    let view = handle
        .update(cx, |_, window, _| {
            window.refresh();
            match HasWindowHandle::window_handle(window).unwrap().as_raw() {
                RawWindowHandle::AppKit(handle) => handle.ns_view.as_ptr(),
                _ => unreachable!(),
            }
        })
        .unwrap();
    let path = output.join(format!("{name}.png"));
    let raw = CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
    assert!(unsafe { spike_is_silent(view) }, "{name} before capture");
    assert!(
        unsafe { spike_draw_hidden_frame(view, raw.as_ptr()) },
        "{name}"
    );
    assert!(unsafe { spike_is_silent(view) }, "{name} after capture");
    println!("hidden-window {name} {}", path.display());
}

fn main() {
    let output = PathBuf::from(std::env::var_os("MATOU_PROBE_OUTPUT").unwrap());
    let app = Application::headless();
    assert!(unsafe { spike_prepare_app() });
    app.run(move |cx| {
        cx.spawn(async move |cx| {
            for (label, provider) in [
                ("claude", ProviderId::Claude),
                ("codex", ProviderId::Codex),
                ("antigravity", ProviderId::Antigravity),
            ] {
                let profile = Profile::for_provider(provider).unwrap();
                let mut fixture = SwitchFixture::new().unwrap();
                fixture.change_kind(profile.card_kind()).unwrap();
                fixture.action(ConversationAction::SetMode { mode: ConversationMode::Conversation });
                let updates = fixture_updates(&mut fixture, |update| {
                    matches!(update, ConversationUpdate::SwitchFinished(_))
                });
                assert_eq!(fixture.identity().provider, profile.id());
                let draft = updates.iter().find_map(|update| match update {
                    ConversationUpdate::Draft(draft) => Some(draft.clone()),
                    _ => None,
                }).unwrap();
                let waiting = updates.iter().rev().find_map(|update| match update {
                    ConversationUpdate::State(state) => Some(*state),
                    _ => None,
                }).unwrap();
                let (interactive, timeline) = updates.into_iter().partition::<Vec<_>, _>(|update| {
                    matches!(update, ConversationUpdate::Envelope(envelope) if matches!(
                        envelope.event,
                        ConversationEvent::ApprovalRequested { .. } | ConversationEvent::QuestionRequested { .. }
                    ))
                });
                let answers: Vec<_> = interactive.iter().filter_map(answer_request).collect();
                let window = cx.update(|cx| cx.open_window(
                    WindowOptions {
                        titlebar: None, show: false, focus: false,
                        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                            None, size(px(480.), px(635.)), cx,
                        ))),
                        ..Default::default()
                    },
                    |_, cx| cx.new(|cx| {
                        let mut view = ConversationView::new(
                            skin_engine::resolve_builtin_skin(theme_tokens::AppTheme::Light, 0), cx,
                        );
                        view.connect_probe(profile);
                        for update in timeline {
                            view.handle_runtime_update(update, cx);
                        }
                        view.set_engine(IDLE, cx);
                        view
                    }),
                )).unwrap().unwrap();
                capture(window, cx, &output, &format!("{label}-messages-tools")).await;
                window.update(cx, |view, _, cx| {
                    for update in interactive {
                        view.handle_runtime_update(update, cx);
                    }
                    view.set_engine(waiting, cx);
                    view.show_request(Some("demo-approval"), cx);
                }).unwrap();
                capture(window, cx, &output, &format!("{label}-permission")).await;
                window.update(cx, |view, _, cx| view.show_request(Some("demo-question"), cx)).unwrap();
                capture(window, cx, &output, &format!("{label}-question")).await;
                if provider == ProviderId::Codex {
                    window.update(cx, |view, _, cx| view.show_request(Some("demo-form"), cx)).unwrap();
                    capture(window, cx, &output, "codex-mcp-form").await;
                }
                for answer in answers {
                    fixture.action(ConversationAction::Worker(answer));
                }
                let resolved = fixture_updates(&mut fixture, |update| {
                    matches!(update, ConversationUpdate::State(EngineState::Ready { idle: true, .. }))
                });
                window.update(cx, |view, _, cx| {
                    view.show_request(None, cx);
                    for update in resolved {
                        view.handle_runtime_update(update, cx);
                    }
                    view.show_commands(true, cx);
                }).unwrap();
                capture(window, cx, &output, &format!("{label}-command")).await;
                fixture.action(ConversationAction::Worker(WorkerCommand::Send(SendInput {
                    text: format!("/{}", profile.fixture_commands()[0].name),
                    attachments: Vec::new(),
                    intent: SendIntent::NewTurn,
                })));
                fixture.action(ConversationAction::EditDraft {
                    view: Default::default(),
                    request_id: None,
                    edits: None,
                    text: "补充说明：保留原文件。".into(),
                    generation: draft.generation,
                    version: draft.version,
                    composing: false,
                });
                let busy = fixture_updates(&mut fixture, |update| {
                    matches!(update, ConversationUpdate::State(EngineState::Ready { root_running: true, .. }))
                });
                window.update(cx, |view, _, cx| {
                    view.show_commands(false, cx);
                    for update in busy {
                        // Read the accepted draft into the screenshot window. The
                        // edit originated in the fixture rather than its editor.
                        let update = match update {
                            ConversationUpdate::DraftEdited { draft, accepted: true, .. } => {
                                ConversationUpdate::Draft(draft)
                            }
                            update => update,
                        };
                        view.handle_runtime_update(update, cx);
                    }
                }).unwrap();
                capture(window, cx, &output, &format!("{label}-input")).await;
                window.update(cx, |_, window, _| window.remove_window()).unwrap();
            }
            cx.update(|cx| cx.quit()).unwrap();
        }).detach();
    });
}
