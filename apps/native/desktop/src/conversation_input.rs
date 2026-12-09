use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
};
use matou_native_runtime::conversation::{
    EngineState, SendDestination, SendInput, SendIntent, SendReceipt, WorkerCommand,
};

use matou_native_runtime::protocol::{ConversationAction, ConversationDraft};

use crate::{
    conversation_skin,
    conversation_view::ConversationView,
    rename_input::RenameInput,
    skin_engine::{ResolvedSkin, SurfaceRolePalette},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputState {
    Idle,
    Sending,
    Running,
    WaitingAnswer,
    Stopped,
    DeliveryUnknown,
}

pub(super) struct ConversationInput {
    pub(super) draft: Entity<RenameInput>,
    pub(super) focus: FocusHandle,
    pub(super) state: InputState,
    pending: Option<String>,
    notice: Option<&'static str>,
    stopping: bool,
    authority: Option<ConversationDraft>,
    edit_in_flight: bool,
    conflict: bool,
    reported_composing: bool,
}

impl ConversationInput {
    pub(super) fn new(skin: &ResolvedSkin, cx: &mut Context<ConversationView>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let draft = Self::editor(String::new(), focus.clone(), skin, cx);
        Self {
            draft,
            focus,
            state: InputState::Stopped,
            pending: None,
            notice: None,
            stopping: false,
            authority: None,
            edit_in_flight: false,
            conflict: false,
            reported_composing: false,
        }
    }

    fn editor(
        text: String,
        focus: FocusHandle,
        skin: &ResolvedSkin,
        cx: &mut Context<ConversationView>,
    ) -> Entity<RenameInput> {
        let draft = cx.new(|cx| {
            let mut editor = RenameInput::instructions(text, focus, cx);
            editor.set_inline_document_layout(px(8.));
            editor.set_popover_skin(skin);
            editor
        });
        cx.observe(&draft, |view, editor, cx| {
            if view.input.draft == editor {
                sync_editor(view, cx);
                cx.notify();
            }
        })
        .detach();
        draft
    }

    pub(super) fn accept_draft(
        &mut self,
        draft: ConversationDraft,
        edited: Option<bool>,
        skin: &ResolvedSkin,
        cx: &mut Context<ConversationView>,
    ) {
        let local = &self.draft.read(cx).text;
        let synchronized = self
            .authority
            .as_ref()
            .is_none_or(|previous| previous.text == *local);
        if let Some(accepted) = edited {
            self.edit_in_flight = false;
            self.conflict = !accepted && draft.text != *local;
        } else if !self.edit_in_flight && synchronized && !self.composing(cx) {
            if draft.text != *local {
                self.draft = Self::editor(draft.text.clone(), self.focus.clone(), skin, cx);
            }
            self.conflict = false;
        } else if !self.edit_in_flight && draft.text != *local {
            self.conflict = true;
        }
        if self
            .authority
            .as_ref()
            .is_some_and(|previous| previous.generation != draft.generation)
        {
            self.reported_composing = false;
        }
        self.authority = Some(draft);
    }

    pub(super) fn set_skin(&self, skin: &ResolvedSkin, cx: &mut App) {
        self.draft.update(cx, |editor, cx| {
            editor.set_popover_skin(skin);
            cx.notify();
        });
    }

    pub(super) fn awaiting_receipt(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn composing(&self, cx: &App) -> bool {
        self.draft.read(cx).composing()
    }

    fn available(&self, engine: EngineState, cx: &App) -> bool {
        self.pending.is_none()
            && !self.edit_in_flight
            && !self.conflict
            && self
                .authority
                .as_ref()
                .is_none_or(|draft| draft.text == self.draft.read(cx).text)
            && !self.stopping
            && matches!(engine, EngineState::Ready { .. })
            && !self.composing(cx)
            && !self.draft.read(cx).text.trim().is_empty()
    }

    pub(super) fn sync_engine(&mut self, engine: EngineState) {
        self.stopping = engine == EngineState::Stopping;
        self.state = if self.pending.is_some() {
            InputState::Sending
        } else if matches!(engine, EngineState::Ready { .. }) && self.notice == Some("送达未确认")
        {
            InputState::DeliveryUnknown
        } else {
            match engine {
                EngineState::Ready { waiting: true, .. } => InputState::WaitingAnswer,
                EngineState::Ready { idle: false, .. } => InputState::Running,
                EngineState::Ready { idle: true, .. } => InputState::Idle,
                _ => InputState::Stopped,
            }
        };
    }

    pub(super) fn receipt(&mut self, receipt: SendReceipt, engine: EngineState, cx: &mut App) {
        let Some(sent) = self.pending.take() else {
            return;
        };
        self.notice = match (receipt.accepted, receipt.destination) {
            (false, _) => Some("送达未确认"),
            (true, SendDestination::NextTurn) => Some("已排队到下一回合"),
            (true, SendDestination::CurrentTurn) => Some("已插话"),
            (true, SendDestination::NewTurn) => None,
        };
        if self.authority.is_none()
            && receipt.accepted
            && self.draft.read(cx).text == sent
            && !self.composing(cx)
        {
            self.draft.update(cx, |editor, cx| editor.clear(cx));
        }
        self.sync_engine(engine);
    }

    pub(super) fn fail_send(&mut self, engine: EngineState, notice: Option<&'static str>) -> bool {
        if self.pending.take().is_none() {
            return false;
        }
        self.notice = Some(notice.unwrap_or("送达未确认"));
        self.sync_engine(engine);
        true
    }
}

pub(super) fn sync_editor(view: &mut ConversationView, cx: &mut Context<ConversationView>) {
    let input = &mut view.input;
    let (Some(send), Some(authority)) = (&view.send_action, &input.authority) else {
        return;
    };
    if input.edit_in_flight || input.conflict {
        return;
    }
    let composing = input.composing(cx);
    let text = if composing {
        authority.text.clone()
    } else {
        input.draft.read(cx).text.clone()
    };
    if text == authority.text && composing == input.reported_composing {
        return;
    }
    if send(ConversationAction::EditDraft {
        generation: authority.generation.clone(),
        version: authority.version,
        text,
        composing,
    }) {
        input.edit_in_flight = true;
        input.reported_composing = composing;
    } else {
        input.notice = Some("会话已断开，草稿已保留");
    }
}

fn active_intent(view: &ConversationView) -> Option<SendIntent> {
    let running = matches!(
        view.engine,
        EngineState::Ready {
            root_running: true,
            ..
        }
    );
    if let Some(profile) = view.provider {
        profile.send_intent(running).ok()
    } else {
        Some(if running {
            SendIntent::QueueNext
        } else {
            SendIntent::NewTurn
        })
    }
}

pub(super) fn send(view: &mut ConversationView, cx: &mut Context<ConversationView>) {
    let engine = view.engine;
    if !view.input.available(engine, cx) || view.request_in_flight.is_some() {
        return;
    }
    let text = view.input.draft.read(cx).text.clone();
    let Some(intent) = active_intent(view) else {
        return;
    };
    if view.provider.is_some() && matches!(engine, EngineState::Ready { waiting: true, .. }) {
        return;
    }
    let sent = if let Some(send) = &view.send_action {
        view.input.authority.as_ref().is_some_and(|draft| {
            send(ConversationAction::SubmitDraft {
                generation: draft.generation.clone(),
                version: draft.version,
            })
        })
    } else {
        view.send_command.as_ref().is_some_and(|send| {
            send(WorkerCommand::Send(SendInput {
                text: text.clone(),
                attachments: Vec::new(),
                intent,
            }))
        })
    };
    if sent {
        view.input.pending = Some(text);
        view.input.notice = None;
        view.input.sync_engine(engine);
    } else {
        view.input.notice = Some("会话已断开，草稿已保留");
    }
    cx.notify();
}

pub(super) fn render(
    view: &ConversationView,
    colors: SurfaceRolePalette,
    cx: &mut Context<ConversationView>,
) -> Div {
    let key = format!("conversation-input:{:?}", cx.entity_id());
    let intent = active_intent(view);
    let waiting =
        view.provider.is_some() && matches!(view.engine, EngineState::Ready { waiting: true, .. });
    let send_enabled = intent.is_some()
        && !waiting
        && view.input.available(view.engine, cx)
        && view.request_in_flight.is_none();
    let busy_reason = view
        .provider
        .filter(|_| {
            matches!(
                view.engine,
                EngineState::Ready {
                    root_running: true,
                    waiting: false,
                    ..
                }
            )
        })
        .map(|profile| {
            if profile.active_input.is_none() {
                format!("{} {}", profile.active_input_reason, profile.queue_reason)
            } else {
                profile.queue_reason.to_owned()
            }
        });
    let engine_busy = matches!(view.engine, EngineState::Ready { idle: false, .. });
    let stop_enabled = engine_busy && !view.input.stopping;
    let conflict = view.input.conflict.then(|| {
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child("同一张卡的草稿刚刚更新")
            .child(
                Button::new(("conversation-draft-keep", cx.entity_id()))
                    .small()
                    .child("保留我的输入")
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.input.conflict = false;
                        sync_editor(view, cx);
                        cx.notify();
                    })),
            )
            .child(
                Button::new(("conversation-draft-received", cx.entity_id()))
                    .small()
                    .child("使用收到的草稿")
                    .on_click(cx.listener(|view, _, _, cx| {
                        if let Some(draft) = &view.input.authority {
                            view.input.draft = ConversationInput::editor(
                                draft.text.clone(),
                                view.input.focus.clone(),
                                &view.skin,
                                cx,
                            );
                        }
                        view.input.conflict = false;
                        cx.notify();
                    })),
            )
    });
    let hint = view.input.notice.unwrap_or(match view.input.state {
        InputState::WaitingAnswer => "等待回答",
        InputState::Running => "正在处理",
        InputState::Sending => "正在发送…",
        InputState::Stopped if view.input.stopping => "正在停止…",
        InputState::Stopped => "会话已停止，草稿仍可编辑",
        _ => "Enter 发送 · Shift+Enter 换行",
    });
    let send_button = Button::new(SharedString::from(format!("{key}:send")))
        .small()
        .primary()
        .child(conversation_skin::label(
            if intent == Some(SendIntent::SteerCurrent) {
                "补充到当前回合"
            } else {
                "发送"
            },
            if send_enabled {
                conversation_skin::primary_button_foreground()
            } else {
                colors.muted
            },
        ))
        .disabled(!send_enabled)
        .text_color(conversation_skin::primary_button_text(colors))
        .on_click(cx.listener(|view, _, _, cx| send(view, cx)));
    let resume = (view.engine == EngineState::Stopped && view.retry.is_some()).then(|| {
        Button::new(("resume-conversation", cx.entity_id()))
            .debug_selector(|| "conversation-resume".into())
            .small()
            .child(conversation_skin::label("恢复会话", colors.text))
            .on_click(cx.listener(|view, _, _, _| {
                if view.engine == EngineState::Stopped
                    && let Some(retry) = &view.retry
                {
                    retry();
                }
            }))
    });
    let stop_button = Button::new(SharedString::from(format!("{key}:stop")))
        .debug_selector(|| "conversation-stop".into())
        .small()
        .child(conversation_skin::label(
            if view.input.stopping {
                "正在停止"
            } else {
                "停止"
            },
            if stop_enabled {
                colors.text
            } else {
                colors.muted
            },
        ))
        .disabled(!stop_enabled)
        .on_click(cx.listener(|view, _, _, cx| {
            if view.input.stopping || !matches!(view.engine, EngineState::Ready { idle: false, .. })
            {
                return;
            }
            if view
                .send_command
                .as_ref()
                .is_some_and(|send| send(WorkerCommand::Stop))
            {
                view.input.stopping = true;
            }
            cx.notify();
        }));

    div()
        .debug_selector(|| "conversation-input".into())
        .flex_none()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(6.))
        .p(px(10.))
        .border_t_1()
        .border_color(rgba(colors.border))
        .bg(rgba(colors.background))
        .children(conflict)
        .child(
            div()
                .h(px(57.))
                .w_full()
                .flex()
                .flex_col()
                .relative()
                .bg(rgba(colors.input_bg))
                .border_1()
                .border_color(rgba(colors.input_border))
                .rounded(px(colors.radius_sm))
                .child(view.input.draft.clone())
                .when(view.input.draft.read(cx).text.is_empty(), |editor| {
                    editor.child(
                        div()
                            .absolute()
                            .left(px(9.))
                            .top(px(8.))
                            .text_color(rgba(colors.muted))
                            .child("输入消息…"),
                    )
                })
                .capture_key_down(cx.listener(|view, event: &KeyDownEvent, window, cx| {
                    if event.keystroke.key != "enter" {
                        return;
                    }
                    if view.input.composing(cx) {
                        // Native input methods have already received the key. Do not
                        // let a fallback key event replace the marked text with a newline.
                        window.prevent_default();
                        cx.stop_propagation();
                        return;
                    }
                    if event.keystroke.modifiers.shift {
                        return;
                    }
                    // Keep a disabled send from falling through to the document editor's newline.
                    window.prevent_default();
                    cx.stop_propagation();
                    if !event.is_held {
                        send(view, cx);
                    }
                })),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(11.))
                        .text_color(rgba(colors.muted))
                        .child(hint)
                        .children(busy_reason.map(|reason| {
                            div()
                                .debug_selector(|| "conversation-active-input-reason".into())
                                .child(reason)
                        })),
                )
                .child(
                    div()
                        .flex_none()
                        .flex()
                        .gap(px(6.))
                        .when(engine_busy || view.input.stopping, |row| {
                            row.child(stop_button)
                        })
                        .children(resume)
                        .when(intent.is_some(), |row| {
                            row.child(
                                div()
                                    .debug_selector(|| {
                                        if intent == Some(SendIntent::SteerCurrent) {
                                            "conversation-steer"
                                        } else {
                                            "conversation-send"
                                        }
                                        .into()
                                    })
                                    .child(send_button),
                            )
                        }),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use std::sync::{Arc, Mutex};

    const IDLE: EngineState = EngineState::Ready {
        idle: true,
        root_running: false,
        waiting: false,
        background_tasks: 0,
    };

    #[::core::prelude::v1::test]
    fn conversation_input_uses_the_native_editor_and_requires_a_separate_send_enter() {
        let commands = Arc::new(Mutex::new(Vec::new()));
        let log = commands.clone();
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_command = Some(Arc::new(move |cmd| {
                log.lock().unwrap().push(cmd);
                true
            }));
            view.engine = IDLE;
            view.input.sync_engine(IDLE);
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        host.update(&mut cx, |view, window, cx| {
            window.focus(&view.input.focus);
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_and_mark_text_in_range(None, "zhong", Some(5..5), window, cx);
            });
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.simulate_keystrokes("enter");
        assert!(commands.lock().unwrap().is_empty());

        host.update(&mut cx, |view, window, cx| {
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "中", window, cx);
            });
        })
        .unwrap();
        visual.simulate_keystrokes("shift-enter escape");
        host.update(&mut cx, |view, _, cx| {
            assert_eq!(view.input.draft.read(cx).text, "中\n");
        })
        .unwrap();
        visual.simulate_keystrokes("enter enter");
        assert!(
            matches!(&commands.lock().unwrap()[..], [WorkerCommand::Send(input)] if input.text == "中\n")
        );
        host.update(&mut cx, |view, _, cx| {
            view.input.receipt(
                SendReceipt {
                    accepted: false,
                    destination: SendDestination::NewTurn,
                },
                IDLE,
                cx,
            );
            assert_eq!(view.input.draft.read(cx).text, "中\n");
            assert_eq!(view.input.notice, Some("送达未确认"));
            view.engine = EngineState::Stopped;
            view.input.sync_engine(view.engine);
        })
        .unwrap();
        visual.simulate_keystrokes("shift-enter enter");
        assert_eq!(commands.lock().unwrap().len(), 1);
        host.update(&mut cx, |view, _, cx| {
            assert_eq!(view.input.draft.read(cx).text, "中\n\n");
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_input_receipts_have_distinct_feedback_and_preserve_edits_made_after_send() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        host.update(&mut cx, |view, _, cx| {
            for (destination, copy) in [
                (SendDestination::NextTurn, "已排队到下一回合"),
                (SendDestination::CurrentTurn, "已插话"),
            ] {
                view.input.pending = Some("已发送".into());
                view.input
                    .draft
                    .update(cx, |editor, _| editor.text = "稍后发送".into());
                view.input.receipt(
                    SendReceipt {
                        accepted: true,
                        destination,
                    },
                    IDLE,
                    cx,
                );
                assert_eq!(view.input.notice, Some(copy));
                assert_eq!(view.input.draft.read(cx).text, "稍后发送");
            }
        })
        .unwrap();
    }
}
