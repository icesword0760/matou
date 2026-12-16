use std::time::{Duration, Instant};

use gpui::{
    Bounds, Context, Entity, EntityInputHandler, IntoElement, Modifiers, Pixels, Render,
    TestAppContext, VisualTestContext, Window, WindowHandle, px,
};
use matou_native_runtime::{
    conversation::{
        EngineState, ProviderId, RequestState, TimelineKind, ToolStatus, provider::ProviderProfile,
    },
    host::Command,
    owner::{ConversationMode, switch_fixture::SwitchFixture},
    protocol::ConversationAction,
};

use super::ConversationView;
use crate::{
    conversation_wiring::ConversationWiring, runtime_bridge::RuntimeCommands,
    skin_engine::resolve_builtin_skin, theme_tokens::AppTheme,
};

struct MatrixCard(Entity<ConversationView>);

impl Render for MatrixCard {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.0.clone()
    }
}

struct Matrix {
    fixture: SwitchFixture,
    wiring: ConversationWiring,
    commands: Box<dyn Fn() -> Vec<Command>>,
    app: TestAppContext,
    window: WindowHandle<MatrixCard>,
    visual: VisualTestContext,
}

impl Matrix {
    fn new(profile: ProviderProfile) -> Self {
        let mut fixture = SwitchFixture::new().unwrap();
        fixture.change_kind(profile.card_kind()).unwrap();
        let card = fixture.card().to_owned();
        let (runtime, commands) = RuntimeCommands::recording_for_test();
        let mut app = TestAppContext::single();
        let mut wiring = ConversationWiring::default();
        let window = app.add_window(|_, cx| {
            MatrixCard(wiring.mount(
                &runtime,
                0,
                &card,
                Some(profile),
                resolve_builtin_skin(AppTheme::Light, 0),
                cx,
            ))
        });
        let visual = VisualTestContext::from_window(window.into(), &app);
        fixture.action(ConversationAction::SetMode {
            mode: ConversationMode::Conversation,
        });
        Self {
            fixture,
            wiring,
            commands: Box::new(commands),
            app,
            window,
            visual,
        }
    }

    fn view<R>(&mut self, read: impl FnOnce(&ConversationView, &gpui::App) -> R) -> R {
        self.window
            .update(&mut self.app, |root, _, cx| read(root.0.read(cx), cx))
            .unwrap()
    }

    fn pump(&mut self) {
        for command in (self.commands)() {
            let Command::Conversation { card_id, action } = command else {
                panic!("the window sent a command outside its conversation");
            };
            assert_eq!(card_id, self.fixture.card());
            self.fixture.action(action);
        }
        let card = self.fixture.card().to_owned();
        let updates = self.fixture.take_updates().unwrap();
        let wiring = &self.wiring;
        self.window
            .update(&mut self.app, |_, _, cx| {
                for update in updates {
                    wiring.apply(&card, update, cx);
                }
            })
            .unwrap();
    }

    fn until(&mut self, label: &str, condition: impl Fn(&ConversationView, &gpui::App) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            self.pump();
            if self.view(&condition) {
                return;
            }
            assert!(Instant::now() < deadline, "waiting for {label}");
        }
    }

    fn draw(&mut self) {
        self.visual.update(|window, cx| window.draw(cx).clear());
    }

    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing visible {selector}"))
    }

    fn click(&mut self, selector: &'static str) {
        self.draw();
        let bounds = self.bounds(selector);
        assert!(
            bounds.size.width > px(0.) && bounds.size.height > px(0.),
            "{selector} has no hit area"
        );
        self.visual
            .simulate_click(bounds.center(), Modifiers::default());
    }

    fn type_draft(&mut self, text: &str) {
        self.window
            .update(&mut self.app, |root, window, cx| {
                root.0.update(cx, |view, cx| {
                    window.focus(&view.input.focus);
                    view.input.draft.update(cx, |editor, cx| {
                        editor.replace_text_in_range(
                            Some(0..editor.text.encode_utf16().count()),
                            text,
                            window,
                            cx,
                        );
                    });
                });
            })
            .unwrap();
        self.pump();
        self.draw();
    }

    fn request(&mut self, native_id: &str) {
        self.window
            .update(&mut self.app, |root, _, cx| {
                root.0.update(cx, |view, cx| {
                    let item = view
                        .timeline
                        .items()
                        .iter()
                        .find(|item| item.id.native_id == native_id)
                        .expect("request in the conversation timeline");
                    view.open_request(item.id.clone(), cx);
                });
            })
            .unwrap();
    }
}

fn root_running(view: &ConversationView) -> bool {
    matches!(
        view.engine,
        EngineState::Ready {
            root_running: true,
            ..
        }
    )
}

fn idle(view: &ConversationView) -> bool {
    matches!(view.engine, EngineState::Ready { idle: true, .. })
}

fn request_state(view: &ConversationView, id: &str) -> Option<RequestState> {
    view.timeline
        .items()
        .iter()
        .find(|item| item.id.native_id == id)
        .and_then(|item| crate::conversation_cards::request_state(&item.kind))
}

fn user_text(view: &ConversationView, expected: &str) -> bool {
    view.timeline
        .items()
        .iter()
        .any(|item| matches!(&item.kind, TimelineKind::UserText { text, .. } if text == expected))
}

fn run_provider_matrix(provider: ProviderId) {
    let profile = ProviderProfile::for_provider(provider).unwrap();
    let mut matrix = Matrix::new(profile);
    matrix.until("fixture timeline and permission", |view, _| {
        request_state(view, "demo-question") == Some(RequestState::Pending)
    });
    let original = matrix.fixture.identity().clone();
    assert_eq!(original.provider, provider);
    assert_eq!(original.card_id, matrix.fixture.card());
    assert!(original.generation > 0 && !original.session_id.is_empty());

    // The approval must already be actionable without opening a summary first.
    matrix.draw();
    let timeline = matrix.view(|view, _| view.timeline_viewport());
    let approval = matrix.bounds("approval-strip");
    let form = matrix.bounds("conversation-question-card");
    assert!(timeline.size.height > px(0.) && timeline.size.width > px(0.));
    let option = matrix.bounds("conversation-request-option-0");
    let detail = matrix.bounds("approval-detail");
    println!("{provider:?} initial approval={approval:?} detail={detail:?} option={option:?} form={form:?}");
    assert!(approval.intersects(&timeline) && timeline.bottom() <= form.top());
    assert!(detail.top() >= approval.bottom() && option.top() >= detail.bottom());
    assert!(option.bottom() <= timeline.bottom());
    assert!(matrix.visual.debug_bounds("conversation-approval-open").is_none());
    assert!(matrix.visual.debug_bounds("conversation-question-feedback").is_none());
    assert!(matrix.view(|view, _| {
        view.timeline.items().iter().any(|item| {
        matches!(&item.kind, TimelineKind::Tool { status: Some(ToolStatus::Succeeded), detail, .. }
            if detail.output.is_some())
    })
    }));
    assert!(matrix.view(|view, _| view.timeline.items().iter().any(|item| {
        matches!(&item.kind, TimelineKind::AssistantText { streaming: false, text } if !text.is_empty())
    })));
    println!(
        "{provider:?} messages/tools: completed message and tool, approval in the timeline above the form"
    );

    assert_eq!(
        matrix
            .visual
            .debug_bounds("conversation-request-edit")
            .is_some(),
        profile.approval_input_edit
    );
    matrix.click("conversation-request-option-0");
    matrix.until("permission acknowledgement", |view, _| {
        request_state(view, "demo-approval") == Some(RequestState::Acknowledged)
    });
    println!("{provider:?} permissions: rendered option clicked, acknowledgement by the owner");

    matrix.request("demo-question");
    matrix.draw();
    assert_eq!(
        matrix
            .visual
            .debug_bounds("conversation-request-close")
            .is_some(),
        profile.native_question_cancel
    );
    matrix.click("conversation-request-question-0-0");
    matrix.click("conversation-request-question-1-0");
    matrix.click("conversation-request-question-1-1");
    matrix.click("conversation-request-answer");
    matrix.until("question acknowledgement", |view, _| {
        request_state(view, "demo-question") == Some(RequestState::Acknowledged)
    });
    matrix.draw();
    assert!(
        matrix.view(|view, _| view
            .pinned_request
            .as_ref()
            .is_none_or(|id| id.native_id != "demo-question")),
        "answered question should release the input seat"
    );
    if provider == ProviderId::Codex {
        matrix.request("demo-form");
        matrix.click("conversation-request-close");
        matrix.until("MCP form cancellation", |view, _| {
            request_state(view, "demo-form") == Some(RequestState::Cancelled)
        });
    }
    matrix.until("idle after requests", |view, _| idle(view));
    println!(
        "{provider:?} questions/forms: single and multi-select submitted; per-request cancel policy verified"
    );

    matrix.type_draft("保留的草稿");
    matrix.click("conversation-command-menu");
    matrix.click("conversation-fixture-command");
    let command = format!("/{}", profile.fixture_commands()[0].name);
    matrix.until("command received by the fixture", |view, _| {
        user_text(view, &command)
    });
    matrix.until("command completion", |view, _| idle(view));
    assert_eq!(
        matrix.view(|view, cx| view.input.draft.read(cx).text.clone()),
        "保留的草稿"
    );
    println!("{provider:?} menu/command: declared command executed and the draft was preserved");

    matrix.type_draft("保留的草稿");
    matrix.visual.simulate_keystrokes("enter");
    matrix.until("first input is running", |view, _| {
        root_running(view) && !view.input.awaiting_receipt() && user_text(view, "保留的草稿")
    });
    matrix.type_draft("运行中补充");
    matrix.bounds("conversation-active-input-reason");
    assert_eq!(
        matrix.visual.debug_bounds("conversation-steer").is_some(),
        profile.active_input.is_some()
    );
    matrix.visual.simulate_keystrokes("enter");
    if provider == ProviderId::Codex {
        matrix.until("steer reached the active turn", |view, _| {
            user_text(view, "运行中补充")
        });
        matrix.type_draft("停止后保留");
    } else {
        let actions = (matrix.commands)();
        assert!(actions.iter().all(|command| !matches!(
            command,
            Command::Conversation {
                action: ConversationAction::SubmitDraft { .. },
                ..
            }
        )));
        matrix.pump();
        assert!(!matrix.view(|view, _| user_text(view, "运行中补充")));
    }
    matrix.click("conversation-stop");
    matrix.until("stop confirmed", |view, _| {
        view.engine == EngineState::Stopped
    });
    matrix.click("conversation-resume");
    matrix.until("same-session recovery", |view, _| idle(view));
    let restored = matrix.fixture.identity();
    assert_eq!(restored.session_id, original.session_id);
    assert_eq!(restored.provider, original.provider);
    assert_ne!(restored.generation, original.generation);
    let saved = if provider == ProviderId::Codex {
        "停止后保留"
    } else {
        "运行中补充"
    };
    assert_eq!(
        matrix.view(|view, cx| view.input.draft.read(cx).text.clone()),
        saved
    );
    assert_eq!(
        matrix.view(|view, _| view
            .timeline
            .items()
            .iter()
            .filter(|item| {
                matches!(&item.kind, TimelineKind::UserText { text, .. } if text == "保留的草稿")
            })
            .count()),
        1
    );
    println!(
        "{provider:?} input/stop/resume: busy action and reason, stop, same ID, new generation and draft"
    );
}

#[test]
fn conversation_provider_matrix_claude() {
    run_provider_matrix(ProviderId::Claude);
}

#[test]
fn conversation_provider_matrix_codex() {
    run_provider_matrix(ProviderId::Codex);
}

#[test]
fn conversation_provider_matrix_antigravity() {
    run_provider_matrix(ProviderId::Antigravity);
}

#[test]
fn conversation_provider_matrix_dsh() {
    run_provider_matrix(ProviderId::Dsh);
}
