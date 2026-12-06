use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use gpui::{prelude::*, *};
use gpui_component::{Disableable, Selectable, Sizable, button::Button};
use matou_native_runtime::conversation::{
    ApprovalDecision, ApprovalOption, ApprovalOptionKind, EventMeta, Question, QuestionAnswer,
    RequestKind, RequestState, TimelineItemId, TimelineKind, TimelineRequest, WorkerCommand,
};
use serde_json::Value;

use crate::{
    conversation_skin,
    conversation_view::{ConversationView, conversation_text, framed_panel},
    rename_input::RenameInput,
    skin_engine::SurfaceRolePalette,
};

const CLICK_GUARD: Duration = Duration::from_millis(500);

struct ApprovalCard<'a> {
    request_id: &'a str,
    meta: &'a EventMeta,
    tool: &'a str,
    input: &'a Value,
    options: &'a [ApprovalOption],
    state: RequestState,
    submitting_since: Option<Instant>,
}

struct QuestionCard<'a> {
    request_id: &'a str,
    meta: &'a EventMeta,
    questions: &'a [Question],
    answers: &'a HashMap<String, Vec<String>>,
    free_text: &'a HashMap<String, Entity<RenameInput>>,
    state: RequestState,
}

#[derive(Default)]
pub(super) struct RequestControls {
    answers: HashMap<String, Vec<String>>,
    free_text: HashMap<String, Entity<RenameInput>>,
    editor: Option<Entity<RenameInput>>,
    edit_focus: Option<FocusHandle>,
    last_submit: Option<Instant>,
    submitting_since: Option<Instant>,
    error: Option<String>,
}

impl RequestControls {
    pub(super) fn new(
        request: &TimelineRequest,
        skin: &crate::skin_engine::ResolvedSkin,
        cx: &mut Context<ConversationView>,
    ) -> Self {
        let mut controls = Self::default();
        if let RequestKind::Question { questions } = &request.kind {
            for question in questions.iter().filter(|question| question.allow_free_text) {
                let editor = cx.new(|cx| {
                    let mut editor = RenameInput::new(String::new(), cx);
                    editor.placeholder = "输入其他答案".into();
                    editor.search_style = true;
                    editor.set_dialog_skin(skin);
                    editor
                });
                cx.observe(&editor, |_, _, cx| cx.notify()).detach();
                controls.free_text.insert(question.id.clone(), editor);
            }
        }
        controls
    }

    pub(super) fn set_skin(&self, skin: &crate::skin_engine::ResolvedSkin, cx: &mut App) {
        for editor in self.free_text.values().chain(self.editor.iter()) {
            editor.update(cx, |editor, cx| {
                editor.set_dialog_skin(skin);
                cx.notify();
            });
        }
    }

    pub(super) fn finish(&mut self, error: Option<String>) {
        self.submitting_since = None;
        self.error = error;
    }

    fn can_submit(&self, now: Instant) -> bool {
        self.submitting_since.is_none()
            && self
                .last_submit
                .is_none_or(|at| now.saturating_duration_since(at) >= CLICK_GUARD)
    }

    fn begin_submission(&mut self, now: Instant) {
        self.last_submit = Some(now);
        self.submitting_since = Some(now);
        self.error = None;
    }
}

#[derive(Clone)]
pub(super) enum RequestAction {
    Option(String),
    Edit,
    Select { question: String, option: String },
    Answer,
    CancelQuestion,
}

impl ApprovalCard<'_> {
    fn command(&self, option: &str, updated_input: Option<Value>) -> Option<WorkerCommand> {
        if self.state != RequestState::Pending || self.submitting_since.is_some() {
            return None;
        }
        let choice = self.options.iter().find(|choice| choice.id == option)?;
        let decision = match choice.kind {
            ApprovalOptionKind::Allow => ApprovalDecision::Allow {
                option_id: choice.id.clone(),
                updated_input,
            },
            ApprovalOptionKind::Deny => ApprovalDecision::Deny {
                option_id: Some(choice.id.clone()),
                message: None,
            },
            ApprovalOptionKind::Cancel => ApprovalDecision::Cancel,
        };
        Some(WorkerCommand::AnswerApproval {
            meta: self.meta.clone(),
            request_id: self.request_id.to_owned(),
            decision,
        })
    }
}

impl QuestionCard<'_> {
    fn response(&self, cx: &App) -> Option<Vec<QuestionAnswer>> {
        self.questions
            .iter()
            .map(|question| {
                let selected_option_ids =
                    self.answers.get(&question.id).cloned().unwrap_or_default();
                let free_text = self
                    .free_text
                    .get(&question.id)
                    .map(|editor| editor.read(cx).text.trim())
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned);
                (!question.required || !selected_option_ids.is_empty() || free_text.is_some()).then(
                    || QuestionAnswer {
                        question_id: question.id.clone(),
                        selected_option_ids,
                        free_text,
                    },
                )
            })
            .collect()
    }

    fn answered(&self, question: &Question, cx: &App) -> bool {
        self.answers
            .get(&question.id)
            .is_some_and(|options| !options.is_empty())
            || self
                .free_text
                .get(&question.id)
                .is_some_and(|editor| !editor.read(cx).text.trim().is_empty())
    }
}

fn update_selection(answers: &mut HashMap<String, Vec<String>>, question: &Question, option: &str) {
    if !question.options.iter().any(|choice| choice.id == option) {
        return;
    }
    let selected = answers.entry(question.id.clone()).or_default();
    if let Some(index) = selected.iter().position(|value| value == option) {
        selected.remove(index);
    } else {
        if !question.multiple {
            selected.clear();
        }
        selected.push(option.to_owned());
    }
}

pub(super) fn request_state(kind: &TimelineKind) -> Option<RequestState> {
    match kind {
        TimelineKind::Approval { state, .. } | TimelineKind::Question { state, .. } => Some(*state),
        _ => None,
    }
}

pub(super) fn request_status(state: RequestState) -> &'static str {
    match state {
        RequestState::Pending => "等待处理",
        RequestState::Responding => "正在提交",
        RequestState::Acknowledged => "已收到答复",
        RequestState::Cancelled => "已取消，本次请求已结束",
        RequestState::Expired => "请求已失效。会话已结束或等待超时。",
        RequestState::DeliveryUnknown => "答复送达未确认。请查看后续会话进展。",
    }
}

pub(super) fn act(
    view: &mut ConversationView,
    id: &TimelineItemId,
    action: RequestAction,
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) {
    let Some(item) = view.timeline.item(id) else {
        return;
    };
    if request_state(&item.kind) != Some(RequestState::Pending) || view.request_in_flight.is_some()
    {
        return;
    }
    let Some(request) = view.timeline.request(id) else {
        return;
    };
    let Some(controls) = view.request_controls.get_mut(id) else {
        return;
    };

    let now = Instant::now();
    let command = match (&request.kind, action) {
        (RequestKind::Approval { input, .. }, RequestAction::Edit)
            if request.supports_updated_input =>
        {
            let focus = cx.focus_handle().tab_stop(true);
            let text = serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string());
            let editor = cx.new(|cx| {
                let mut editor = RenameInput::instructions(text, focus.clone(), cx);
                editor.set_inline_document_layout(px(6.));
                editor.set_popover_skin(&view.skin);
                editor
            });
            controls.edit_focus = window.focused(cx);
            controls.editor = Some(editor);
            controls.error = None;
            window.focus(&focus);
            cx.notify();
            return;
        }
        (
            RequestKind::Approval {
                tool,
                input,
                options,
            },
            RequestAction::Option(option),
        ) => {
            if !controls.can_submit(now) {
                return;
            }
            let card = ApprovalCard {
                request_id: &id.native_id,
                meta: &request.meta,
                tool,
                input,
                options,
                state: RequestState::Pending,
                submitting_since: controls.submitting_since,
            };
            let updated = if options
                .iter()
                .any(|choice| choice.id == option && choice.kind == ApprovalOptionKind::Allow)
                && let Some(editor) = &controls.editor
            {
                match serde_json::from_str(&editor.read(cx).text) {
                    Ok(value) => Some(value),
                    Err(_) => {
                        controls.error = Some("参数格式有误，请输入有效的 JSON。".into());
                        cx.notify();
                        return;
                    }
                }
            } else {
                None
            };
            card.command(&option, updated)
        }
        (RequestKind::Question { questions }, RequestAction::Select { question, option }) => {
            if let Some(question) = questions.iter().find(|item| item.id == question) {
                update_selection(&mut controls.answers, question, &option);
            }
            cx.notify();
            return;
        }
        (RequestKind::Question { questions }, RequestAction::Answer) => {
            if !controls.can_submit(now) {
                return;
            }
            let card = QuestionCard {
                request_id: &id.native_id,
                meta: &request.meta,
                questions,
                answers: &controls.answers,
                free_text: &controls.free_text,
                state: RequestState::Pending,
            };
            card.response(cx)
                .map(|answers| WorkerCommand::AnswerQuestion {
                    meta: card.meta.clone(),
                    request_id: card.request_id.to_owned(),
                    answers,
                })
        }
        (RequestKind::Question { .. }, RequestAction::CancelQuestion)
            if request.cancel_supported && controls.can_submit(now) =>
        {
            Some(WorkerCommand::CancelQuestion {
                meta: request.meta.clone(),
                request_id: id.native_id.clone(),
            })
        }
        _ => None,
    };
    if let Some(command) = command {
        if view.input.awaiting_receipt() {
            return;
        }
        if view.send_command.as_ref().is_some_and(|send| send(command)) {
            controls.begin_submission(now);
            view.request_in_flight = Some(id.clone());
        } else {
            controls.error = Some("会话已断开。请检查会话状态后再试。".into());
        }
        cx.notify();
    }
}

pub(super) fn render(
    view: &ConversationView,
    id: &TimelineItemId,
    colors: SurfaceRolePalette,
    cx: &mut Context<ConversationView>,
) -> Option<(Stateful<Div>, Div)> {
    let item = view.timeline.item(id)?;
    let state = request_state(&item.kind)?;
    let request = view.timeline.request(id)?;
    let controls = view.request_controls.get(id)?;
    let enabled = state == RequestState::Pending && controls.submitting_since.is_none();
    let reason = controls.error.as_deref().unwrap_or_else(|| {
        if controls.submitting_since.is_some() {
            "正在提交…"
        } else {
            request_status(state)
        }
    });
    let item_key = format!("{:?}:{:?}", cx.entity_id(), id);
    let button =
        |suffix: &str, label: &str, action: RequestAction, available: bool, selected: bool| {
            let id = id.clone();
            Button::new(SharedString::from(format!("{item_key}:{suffix}")))
                .debug_selector(|| format!("conversation-request-{suffix}"))
                .small()
                .max_w_full()
                .h_auto()
                .min_h(px(26.))
                .py(px(5.))
                .outline()
                .disabled(!available)
                .selected(selected)
                .child(conversation_skin::label(
                    label.to_owned(),
                    if available { colors.text } else { colors.muted },
                ))
                .on_click(cx.listener(move |view, _, window, cx| {
                    act(view, &id, action.clone(), window, cx)
                }))
        };

    let mut actions = div().flex_none().flex().flex_wrap().gap(px(6.));
    let mut panel = framed_panel(colors)
        .id(SharedString::from(format!("{item_key}:request")))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(match request.kind {
                    RequestKind::Approval { .. } => "需要你的批准",
                    RequestKind::Question { .. } => "需要你的回答",
                }),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(rgba(colors.muted))
                .child(reason.to_owned()),
        );

    match &request.kind {
        RequestKind::Approval {
            tool,
            input,
            options,
        } => {
            let card = ApprovalCard {
                request_id: &id.native_id,
                meta: &request.meta,
                tool,
                input,
                options,
                state,
                submitting_since: controls.submitting_since,
            };
            panel = panel.child(conversation_text(card.tool)).child(
                div()
                    .text_size(px(12.))
                    .child(conversation_text(&describe_arguments(card.input))),
            );
            if let Some(editor) = &controls.editor {
                if enabled {
                    panel = panel.child(div().h(px(74.)).flex().flex_col().child(editor.clone()));
                } else {
                    panel = panel.child(conversation_text(&editor.read(cx).text));
                }
            } else if request.supports_updated_input && enabled {
                panel = panel.child(button("edit", "修改参数", RequestAction::Edit, true, false));
            }
            actions = actions.children(card.options.iter().enumerate().map(|(index, option)| {
                button(
                    &format!("option-{index}"),
                    &option.label,
                    RequestAction::Option(option.id.clone()),
                    enabled,
                    false,
                )
            }));
        }
        RequestKind::Question { questions } => {
            let card = QuestionCard {
                request_id: &id.native_id,
                meta: &request.meta,
                questions,
                answers: &controls.answers,
                free_text: &controls.free_text,
                state,
            };
            for (index, question) in card.questions.iter().enumerate() {
                let choices = question
                    .options
                    .iter()
                    .enumerate()
                    .map(|(choice_index, choice)| {
                        let checked = card
                            .answers
                            .get(&question.id)
                            .is_some_and(|selected| selected.contains(&choice.id));
                        button(
                            &format!("question-{index}-{choice_index}"),
                            &choice.label,
                            RequestAction::Select {
                                question: question.id.clone(),
                                option: choice.id.clone(),
                            },
                            enabled,
                            checked,
                        )
                    });
                let mut group = div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(conversation_text(&question.prompt))
                    .when(
                        question.required
                            && !card.answered(question, cx)
                            && card.state == RequestState::Pending,
                        |group| {
                            group.child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgba(colors.muted))
                                    .child("此题必填"),
                            )
                        },
                    )
                    .child(div().flex().flex_wrap().gap(px(5.)).children(choices));
                if let Some(editor) = card.free_text.get(&question.id) {
                    if enabled {
                        group = group.child(editor.clone());
                    } else {
                        group = group.child(conversation_text(&editor.read(cx).text));
                    }
                }
                panel = panel.child(group);
            }
            actions = actions
                .child(button(
                    "answer",
                    "提交答案",
                    RequestAction::Answer,
                    enabled && card.response(cx).is_some(),
                    false,
                ))
                .when(request.cancel_supported, |actions| {
                    actions.child(
                        div()
                            .debug_selector(|| "conversation-question-cancel".into())
                            .child(button(
                                "cancel",
                                "取消回答",
                                RequestAction::CancelQuestion,
                                enabled,
                                false,
                            )),
                    )
                })
                .when(!request.cancel_supported && state == RequestState::Pending, |actions| {
                    actions.child(
                        div()
                            .debug_selector(|| "conversation-question-cancel-unavailable".into())
                            .text_size(px(11.))
                            .text_color(rgba(colors.muted))
                            .child("该问题不支持取消，请回答或等待"),
                    )
                });
        }
    }

    let panel = panel.capture_key_down(cx.listener({
        let id = id.clone();
        move |view, event: &KeyDownEvent, window, cx| {
            if event.keystroke.key == "escape"
                && let Some(controls) = view.request_controls.get_mut(&id)
                && controls
                    .editor
                    .as_ref()
                    .is_some_and(|editor| !editor.read(cx).composing())
            {
                controls.editor = None;
                controls.error = None;
                if let Some(focus) = controls.edit_focus.take() {
                    window.focus(&focus);
                }
                cx.stop_propagation();
                cx.notify();
            }
        }
    }));
    Some((panel, actions))
}

pub(super) fn describe_arguments(input: &Value) -> String {
    if let Some(arguments) = input.as_object() {
        return arguments
            .iter()
            .map(|(key, value)| {
                let name = if key == "path" { "路径" } else { key };
                let value = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string());
                format!("{name}  {value}")
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    input
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| input.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use matou_native_runtime::conversation::{
        ConversationEvent, EventEnvelope, ProviderId, QuestionOption, RequestOutcome,
    };
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    fn event(sequence: u64, event: ConversationEvent) -> EventEnvelope {
        EventEnvelope {
            meta: EventMeta {
                provider: ProviderId::Codex,
                card_id: "narrow-card".into(),
                session_id: "conversation".into(),
                generation: 1,
                sequence,
            },
            event,
        }
    }

    #[::core::prelude::v1::test]
    fn conversation_cards_keep_approval_actions_stable_and_send_exactly_once() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&commands);
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        request_id: "approval".into(),
                        tool: "读取工作目录".into(),
                        input: json!({"文件": "很长的目录/".repeat(12)}),
                        options: [
                            ("once", "允许一次", ApprovalOptionKind::Allow),
                            ("session", "本次会话内允许", ApprovalOptionKind::Allow),
                            ("deny", "拒绝", ApprovalOptionKind::Deny),
                            ("cancel", "取消", ApprovalOptionKind::Cancel),
                        ]
                        .into_iter()
                        .map(|(id, label, kind)| ApprovalOption {
                            id: id.into(),
                            label: label.into(),
                            kind,
                        })
                        .collect(),
                        supports_updated_input: true,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(320.), px(540.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let (before, id) = host
            .update(&mut cx, |view, _, cx| {
                let geometry = view.request_scroll.bounds();
                assert!(geometry.size.width <= px(320.) && geometry.size.height > px(90.));
                let id = view.timeline().items()[0].id.clone();
                view.apply(
                    event(
                        2,
                        ConversationEvent::MessageDelta {
                            turn_id: "turn".into(),
                            item_id: "text".into(),
                            text: "这是不断增长的消息。".repeat(30),
                        },
                    ),
                    cx,
                );
                (geometry, id)
            })
            .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        host.update(&mut cx, |view, window, cx| {
            assert_eq!(view.request_scroll.bounds(), before);
            act(view, &id, RequestAction::Edit, window, cx);
            let editor = view.request_controls[&id].editor.clone().unwrap();
            editor.update(cx, |editor, _| editor.text = r#"{"文件":"具体文件"}"#.into());
            act(view, &id, RequestAction::Option("session".into()), window, cx);
            act(view, &id, RequestAction::Option("once".into()), window, cx);
            let current = &commands.lock().unwrap()[..];
            assert!(matches!(current, [WorkerCommand::AnswerApproval {
                request_id, decision: ApprovalDecision::Allow { option_id, updated_input: Some(value) }, meta
            }] if request_id == "approval" && meta.sequence == 1 && option_id == "session"
                && *value == json!({"文件":"具体文件"})));
            view.apply(event(1, ConversationEvent::RequestResolved {
                request_id: "approval".into(), outcome: RequestOutcome::Expired,
            }), cx);
            act(view, &id, RequestAction::Option("deny".into()), window, cx);
            let state = request_state(&view.timeline.item(&id).unwrap().kind).unwrap();
            assert!(request_status(state).contains("失效"));
        }).unwrap();
        assert_eq!(commands.lock().unwrap().len(), 1);
    }

    #[::core::prelude::v1::test]
    fn conversation_cards_require_each_answer_and_preserve_provider_ids() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&commands);
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let choice = |id: &str| QuestionOption {
                id: id.into(),
                label: id.into(),
            };
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            view.apply(
                event(
                    1,
                    ConversationEvent::QuestionRequested {
                        cancel_supported: true,
                        request_id: "questions".into(),
                        questions: vec![
                            Question {
                                id: "one".into(),
                                prompt: "单选".into(),
                                options: vec![choice("a"), choice("b")],
                                multiple: false,
                                required: true,
                                allow_free_text: false,
                            },
                            Question {
                                id: "many".into(),
                                prompt: "多选".into(),
                                options: vec![choice("a"), choice("b")],
                                multiple: true,
                                required: true,
                                allow_free_text: false,
                            },
                            Question {
                                id: "free".into(),
                                prompt: "自填".into(),
                                options: vec![],
                                multiple: false,
                                required: true,
                                allow_free_text: true,
                            },
                        ],
                    },
                ),
                cx,
            );
            view
        });
        host.update(&mut cx, |view, window, cx| {
            let id = view.timeline.items()[0].id.clone();
            act(view, &id, RequestAction::Answer, window, cx);
            assert!(commands.lock().unwrap().is_empty());
            for question in ["one", "many"] {
                for option in ["a", "b"] {
                    act(
                        view,
                        &id,
                        RequestAction::Select {
                            question: question.into(),
                            option: option.into(),
                        },
                        window,
                        cx,
                    );
                }
            }
            view.request_controls[&id].free_text["free"]
                .update(cx, |editor, _| editor.text = "补充原文".into());
            act(view, &id, RequestAction::Answer, window, cx);
            let calls = commands.lock().unwrap();
            let [WorkerCommand::AnswerQuestion { answers, .. }] = &calls[..] else {
                panic!("expected one answer");
            };
            assert_eq!(answers[0].selected_option_ids, ["b"]);
            assert_eq!(answers[1].selected_option_ids, ["a", "b"]);
            assert_eq!(answers[2].free_text.as_deref(), Some("补充原文"));
            view.apply(
                event(
                    2,
                    ConversationEvent::RequestResolved {
                        request_id: "questions".into(),
                        outcome: RequestOutcome::Expired,
                    },
                ),
                cx,
            );
            assert_eq!(
                view.request_controls[&id].free_text["free"].read(cx).text,
                "补充原文"
            );
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_cards_escape_closes_parameter_editor_and_restores_focus_without_sending() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&commands);
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |command| {
                log.lock().unwrap().push(command);
                true
            }));
            view.apply(
                event(
                    1,
                    ConversationEvent::ApprovalRequested {
                        request_id: "edit".into(),
                        tool: "读取目录".into(),
                        input: json!({"路径":"报告"}),
                        options: vec![],
                        supports_updated_input: true,
                    },
                ),
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        host.update(&mut cx, |view, window, cx| {
            window.focus(view.focus());
            let id = view.timeline.items()[0].id.clone();
            act(view, &id, RequestAction::Edit, window, cx);
            assert!(view.request_controls[&id].editor.is_some());
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_keystrokes("escape");
        host.update(&mut cx, |view, window, _| {
            let id = &view.timeline.items()[0].id;
            assert!(view.request_controls[id].editor.is_none());
            assert!(view.focus().is_focused(window));
        })
        .unwrap();
        assert!(commands.lock().unwrap().is_empty());
    }
}
