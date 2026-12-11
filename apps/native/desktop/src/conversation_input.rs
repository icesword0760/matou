use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonCustomVariant, ButtonVariants},
};
use matou_native_runtime::conversation::{
    EngineState, SendDestination, SendInput, SendIntent, SendReceipt, WorkerCommand,
};

use matou_native_runtime::protocol::{ConversationAction, ConversationDraft};

use crate::{
    conversation_skin,
    conversation_style::{ConversationStyle, RADIUS_SM},
    conversation_view::ConversationView,
    rename_input::RenameInput,
    skin_engine::ResolvedSkin,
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
    pending_edit_version: Option<(String, u64)>,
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
            pending_edit_version: None,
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
            editor.set_inline_document_layout(px(4.));
            editor.set_document_typography(px(14.), px(24.));
            editor.set_composer_skin(skin);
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
        if let Some(current) = self
            .authority
            .as_ref()
            .filter(|current| draft.is_older_than(current))
        {
            // A delayed receipt for this edit can release the next edit. A
            // duplicate receipt for an earlier edit cannot release it twice.
            let acknowledges_pending = self.pending_edit_version.as_ref().is_some_and(|(generation, version)| {
                generation == &draft.generation && *version == draft.version
            });
            if edited == Some(false) {
                self.pending_edit_version = None;
                self.conflict = current.text != self.draft.read(cx).text;
            } else if edited == Some(true) && acknowledges_pending {
                self.pending_edit_version = None;
            }
            return;
        }
        let local = &self.draft.read(cx).text;
        let synchronized = self
            .authority
            .as_ref()
            .is_none_or(|previous| previous.text == *local);
        if let Some(accepted) = edited {
            self.pending_edit_version = None;
            self.conflict = !accepted && draft.text != *local;
        } else if self.pending_edit_version.is_none() && synchronized && !self.composing(cx) {
            if draft.text != *local {
                self.draft = Self::editor(draft.text.clone(), self.focus.clone(), skin, cx);
            }
            self.conflict = false;
        } else if self.pending_edit_version.is_none() && draft.text != *local {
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
            editor.set_composer_skin(skin);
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
            && self.pending_edit_version.is_none()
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
    if input.pending_edit_version.is_some() || input.conflict {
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
    let expected_version = authority
        .version
        .saturating_add(u64::from(text != authority.text));
    if send(ConversationAction::EditDraft {
        generation: authority.generation.clone(),
        version: authority.version,
        text,
        composing,
    }) {
        input.pending_edit_version = Some((authority.generation.clone(), expected_version));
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

pub(super) fn render(view: &ConversationView, cx: &mut Context<ConversationView>) -> Div {
    let text_inset = px(14.);
    let key = format!("conversation-input:{:?}", cx.entity_id());
    let style = ConversationStyle::resolve(&view.skin);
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
            .pb(px(6.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(rgba(style.secondary))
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
    let send_style = ButtonCustomVariant::new(cx)
        .color(rgba(style.send_bg).into())
        .foreground(rgba(style.send_fg).into())
        .border(rgba(0x00000000).into())
        .hover(rgba(style.send_hover).into())
        .active(rgba(style.send_hover).into())
        .shadow(false);
    let send_button = Button::new(SharedString::from(format!("{key}:send")))
        .with_size(px(34.))
        .w(px(34.))
        .h(px(34.))
        .rounded(px(999.))
        .custom(send_style)
        .tooltip(if intent == Some(SendIntent::SteerCurrent) {
            "补充到当前回合"
        } else {
            "发送"
        })
        .opacity(if send_enabled { 1.0 } else { 0.4 })
        .cursor(if send_enabled {
            CursorStyle::PointingHand
        } else {
            CursorStyle::Arrow
        })
        .child(
            div()
                .text_size(px(18.))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .child("↑"),
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            if send_enabled {
                send(view, cx);
            }
        }));
    let resume = (view.engine == EngineState::Stopped && view.retry.is_some()).then(|| {
        Button::new(("resume-conversation", cx.entity_id()))
            .debug_selector(|| "conversation-resume".into())
            .with_size(px(28.))
            .outline()
            .border_color(rgba(style.border_l3))
            .text_color(rgba(style.secondary))
            .child(conversation_skin::label("恢复会话", style.secondary))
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
        .with_size(px(28.))
        .outline()
        .border_color(rgba(style.border_l3))
        .text_color(rgba(if stop_enabled {
            style.secondary
        } else {
            style.caption
        }))
        .child(conversation_skin::label(
            if view.input.stopping {
                "正在停止"
            } else {
                "停止"
            },
            if stop_enabled {
                style.secondary
            } else {
                style.caption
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

    let usage = view
        .usage
        .map(|(input, output)| input.saturating_add(output))
        .filter(|total| *total > 0)
        .map(|total| {
            div()
                .id(("conversation-usage-pill", cx.entity_id()))
                .px(px(8.))
                .py(px(1.))
                .rounded(px(RADIUS_SM))
                .text_size(px(style.meta_size))
                .line_height(px(style.meta_line_height))
                .text_color(rgba(style.tertiary))
                .hover(|style_ref| style_ref.bg(rgba(style.hover)))
                .child(format!("{} tok", compact_tokens(total)))
        });

    div()
        .debug_selector(|| "conversation-input".into())
        .flex()
        .flex_col()
        .items_center()
        .min_w_0()
        .pb(px(4.))
        .px(px(crate::conversation_style::COMPOSER_GUTTER))
        .children(conflict)
        .child(
            div()
                .debug_selector(|| "conversation-input-card".into())
                .w_full()
                .max_w(px(style.composer_width))
                .flex()
                .flex_col()
                .gap(px(style.input_gap))
                .pt(px(style.input_top_padding))
                .rounded(px(style.input_radius))
                .border(px(0.5))
                .border_color(rgba(style.input_border))
                .bg(rgba(style.input_bg))
                .shadow(style.soft_shadow())
                .child(
                    div()
                        .relative()
                        .debug_selector(|| "conversation-draft-area".into())
                        .min_h(px(36.))
                        .max_h(px(crate::conversation_style::COMPOSER_TEXT_MAX_HEIGHT))
                        .w_full()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .pl(text_inset - px(4.))
                        .pr(px(4.))
                        .child(view.input.draft.clone())
                        .when(view.input.draft.read(cx).text.is_empty(), |editor| {
                            editor.child(
                                div()
                                    .absolute()
                                    .left(text_inset)
                                    .debug_selector(|| "conversation-placeholder".into())
                                    .top(px(4.))
                                    .text_size(px(14.))
                                    .line_height(px(24.))
                                    .text_color(rgba(style.caption))
                                    .child("输入消息…"),
                            )
                        })
                        .capture_key_down(cx.listener(
                            |view, event: &KeyDownEvent, window, cx| {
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
                            },
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .min_w_0()
                        .px(px(8.))
                        .pt(px(2.))
                        .pb(px(6.))
                        .map(|row| {
                            #[cfg(feature = "conversation-fake")]
                            let row = row.children(view.render_fixture_commands(
                                view.skin.surface(crate::skin_engine::SurfaceRole::Document),
                                cx,
                            ));
                            row
                        })
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(12.))
                                .line_height(px(18.))
                                .text_color(rgba(style.tertiary))
                                .children(view.input.notice.map(|notice| {
                                    div()
                                        .debug_selector(|| "conversation-input-notice".into())
                                        .child(notice)
                                }))
                                .children(busy_reason.map(|reason| {
                                    div()
                                        .debug_selector(|| {
                                            "conversation-active-input-reason".into()
                                        })
                                        .child(reason)
                                })),
                        )
                        .child(
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap(px(8.))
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
                ),
        )
        .child(
            div()
                .w_full()
                .max_w(px(style.composer_width))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .pt(px(4.))
                .child(
                    div()
                        .min_w_0()
                        .text_size(px(style.meta_size))
                        .line_height(px(style.meta_line_height))
                        .text_color(rgba(style.tertiary))
                        .child(hint),
                )
                .children(usage),
        )
}

#[cfg(test)]
mod style_tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};

    #[::core::prelude::v1::test]
    fn compact_token_labels_match_the_stats_pill_scale() {
        assert_eq!(compact_tokens(0), "0");
        assert_eq!(compact_tokens(999), "999");
        assert_eq!(compact_tokens(1000), "1.0K");
        assert_eq!(compact_tokens(25_100), "25.1K");
    }

    #[::core::prelude::v1::test]
    fn composer_card_stays_within_the_reference_width_and_send_is_a_34px_circle() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.engine = EngineState::Ready {
                idle: true,
                root_running: false,
                waiting: false,
                background_tasks: 0,
            };
            view.input.sync_engine(view.engine);
            view.input
                .draft
                .update(cx, |editor, _| editor.text = "测试发送按钮".into());
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(900.), px(700.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let card = visual.debug_bounds("conversation-input-card").unwrap();
        assert!(card.size.width <= px(780.));
        assert!(card.size.width >= px(700.));
        assert!(
            card.size.height >= px(96.) && card.size.height <= px(104.),
            "docked composer settles near the reference 98px height"
        );
        let send = visual.debug_bounds("conversation-send").unwrap();
        assert_eq!(send.size.width, px(34.));
        assert_eq!(send.size.height, px(34.));

        visual.simulate_resize(size(px(440.), px(700.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let narrow = visual.debug_bounds("conversation-input-card").unwrap();
        assert_eq!(narrow.left(), px(16.));
        assert_eq!(narrow.right(), px(424.));
        host.update(&mut cx, |view, window, cx| {
            window.focus(&view.input.focus);
            view.input.draft.update(cx, |editor, cx| editor.clear(cx));
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        let placeholder = visual.debug_bounds("conversation-placeholder").unwrap();
        let text = host
            .update(&mut cx, |view, _, cx| {
                view.input.draft.read(cx).document_viewport().unwrap().0
            })
            .unwrap();
        assert!((placeholder.left() - narrow.left() - px(14.)).abs() <= px(1.));
        assert!((text.left() - placeholder.left()).abs() <= px(1.));
    }
}

fn compact_tokens(total: u64) -> String {
    if total >= 1000 {
        format!("{:.1}K", total as f64 / 1000.)
    } else {
        total.to_string()
    }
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
    fn draft_versions_protect_local_edits_and_acknowledgements_flush_the_latest_text() {
        use matou_native_runtime::protocol::ConversationUpdate;
        let mut cx = TestAppContext::single();
        let actions = Arc::new(Mutex::new(Vec::new()));
        let sent = actions.clone();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(move |action| {
                sent.lock().unwrap().push(action);
                true
            }));
            view
        });
        let draft = |text: &str, version| ConversationDraft {
            generation: "g".into(),
            text: text.into(),
            version,
        };
        let receipt = |text, version, accepted| ConversationUpdate::DraftEdited {
            draft: draft(text, version),
            accepted,
        };
        host.update(&mut cx, |view, window, cx| {
            view.handle_runtime_update(ConversationUpdate::Draft(draft("A", 3)), cx);
            view.input.draft.update(cx, |editor, cx| editor.clear(cx));
            sync_editor(view, cx);
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "B", window, cx);
            });
            view.handle_runtime_update(ConversationUpdate::Draft(draft("old", 2)), cx);
            assert_eq!(view.input.draft.read(cx).text, "B");
            assert!(!view.input.conflict);
            view.handle_runtime_update(receipt("old", 2, true), cx);
            assert_eq!(actions.lock().unwrap().len(), 1);
            view.handle_runtime_update(receipt("", 4, true), cx);
            assert!(matches!(
                &actions.lock().unwrap()[1],
                ConversationAction::EditDraft { version: 4, text, .. } if text == "B"
            ));
            view.handle_runtime_update(receipt("B", 5, true), cx);
            view.handle_runtime_update(ConversationUpdate::Draft(draft("A", 3)), cx);
            assert_eq!(view.input.draft.read(cx).text, "B");
            assert!(!view.input.conflict);
            assert_eq!(view.input.authority.as_ref().unwrap().version, 5);
            view.handle_runtime_update(ConversationUpdate::Draft(draft("new", 6)), cx);
            assert_eq!(view.input.draft.read(cx).text, "new");
            view.input.draft.update(cx, |editor, cx| editor.clear(cx));
            sync_editor(view, cx);
            view.handle_runtime_update(receipt("remote", 7, false), cx);
            assert!(view.input.conflict);
            assert_eq!(view.input.draft.read(cx).text, "");
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn composer_grows_with_wrapped_text_and_scrolls_the_caret_into_view() {
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx)
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(440.), px(700.)));
        for (text, expected) in [
            (String::new(), 36.),
            ("one".into(), 36.),
            ("a\nb\nc".into(), 84.),
            ("long word ".repeat(700), 336.),
            ("short again".into(), 36.),
        ] {
            host.update(&mut cx, |view, window, cx| {
                view.input.draft.update(cx, |editor, cx| {
                    editor.clear(cx);
                    editor.replace_text_in_range(None, &text, window, cx);
                });
            })
            .unwrap();
            visual.update(|window, cx| window.draw(cx).clear());
            let area = visual.debug_bounds("conversation-draft-area").unwrap();
            assert_eq!(area.size.height, px(expected));
            host.update(&mut cx, |view, window, cx| {
                assert!(view.timeline_viewport().size.height >= px(48.));
                view.input.draft.update(cx, |editor, cx| {
                    let (bounds, offset, max_offset) = editor.document_viewport().unwrap();
                    let end = text.encode_utf16().count();
                    let caret = editor
                        .bounds_for_range(end..end, bounds, window, cx)
                        .unwrap();
                    assert!(
                        bounds.top() >= area.top() && bounds.bottom() <= area.bottom(),
                        "{bounds:?} outside {area:?}"
                    );
                    assert!(caret.top() >= bounds.top() && caret.bottom() <= bounds.bottom());
                    if expected == 336. {
                        assert!(offset > px(0.) && offset == max_offset);
                    }
                });
            })
            .unwrap();
        }
    }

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
