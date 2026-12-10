use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
};

use crate::{
    conversation_skin,
    conversation_view::{ConversationView, framed_panel},
    skin_engine::SurfaceRolePalette,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConversationStateView {
    Empty,
    LoadingHistory,
    UnsupportedTarget,
    NetworkInterrupted,
    StopUnconfirmed,
    SwitchStopUnconfirmed,
    RecoveryFailed,
    SwitchRecoveryFailed,
    BackfillFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    FocusComposer,
    Settings,
    Retry,
    RetryCleanup,
    History,
}

struct Copy {
    title: &'static str,
    reason: &'static str,
    next: Next,
    label: &'static str,
}

impl ConversationStateView {
    fn copy(self) -> Copy {
        let (title, reason, next, label) = match self {
            Self::Empty => (
                "还没有消息",
                "发送第一条消息开始会话。",
                Next::FocusComposer,
                "输入消息",
            ),
            Self::LoadingHistory => (
                "正在准备会话",
                "会话或历史正在加载。加载期间仍可编辑草稿。",
                Next::History,
                "查看已加载历史",
            ),
            Self::UnsupportedTarget => (
                "当前目标暂不支持会话界面",
                "这个会话目标尚未提供界面所需的交互。可在会话卡片设置里切回终端。",
                Next::Settings,
                "打开会话卡片设置",
            ),
            Self::NetworkInterrupted => (
                "会话连接已断开",
                "已收到的对话仍在卡片里。检查连接后可以手动恢复。",
                Next::Retry,
                "手动恢复",
            ),
            Self::StopUnconfirmed => (
                "停止尚未确认",
                "会话尚未确认退出，暂时无法发送。可先查看历史，等待停止确认。",
                Next::History,
                "查看历史",
            ),
            Self::SwitchStopUnconfirmed => (
                "停止尚未确认",
                "会话尚未确认退出。可以重试清理，也可以打开会话历史。",
                Next::RetryCleanup,
                "重试清理",
            ),
            Self::RecoveryFailed => (
                "会话恢复失败",
                "会话暂时无法恢复。草稿和已收到的对话仍可查看。",
                Next::Retry,
                "重试恢复",
            ),
            Self::SwitchRecoveryFailed => (
                "会话恢复失败",
                "终端未就绪或会话身份未确认。原会话和草稿仍可查看，可以重试切回终端。",
                Next::Retry,
                "恢复会话",
            ),
            Self::BackfillFailed => (
                "部分历史没能写回终端",
                "这一段对话仍保存在会话界面。",
                Next::History,
                "在会话界面查看完整历史",
            ),
        };
        Copy {
            title,
            reason,
            next,
            label,
        }
    }
}

fn act(
    next: Next,
    view: &mut ConversationView,
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) {
    match next {
        Next::FocusComposer => window.focus(&view.input.focus),
        Next::History => {
            view.history_open = true;
            view.set_follow_tail(false);
            cx.notify();
        }
        Next::Settings => {
            if let Some(open) = &view.open_settings {
                open(window, cx);
            }
        }
        Next::RetryCleanup => {
            if let Some(send) = &view.send_action {
                send(matou_native_runtime::protocol::ConversationAction::RetrySwitchCleanup);
            }
        }
        Next::Retry => {
            view.retrying = true;
            view.ignore_error_after_retry = false;
            view.state_surface = None;
            if let Some(retry) = &view.retry {
                retry();
            }
        }
    }
}

pub(super) fn render(
    state: ConversationStateView,
    colors: SurfaceRolePalette,
    view: &ConversationView,
    cx: &mut Context<ConversationView>,
) -> Div {
    let copy = state.copy();
    let key = format!("conversation-state:{:?}", cx.entity_id());
    let primary = Button::new(SharedString::from(format!("{key}:next")))
        .small()
        .primary()
        .child(conversation_skin::label(
            copy.label,
            conversation_skin::primary_button_foreground(),
        ))
        .text_color(conversation_skin::primary_button_text(colors))
        .on_click(cx.listener(move |view, _, window, cx| act(copy.next, view, window, cx)));
    let allow_next = match copy.next {
        Next::Settings => view.open_settings.is_some(),
        Next::RetryCleanup => view.send_action.is_some(),
        Next::Retry => {
            view.retry.is_some()
                && !matches!(
                    view.engine,
                    matou_native_runtime::conversation::EngineState::Stopping
                )
        }
        _ => true,
    };
    div().p(px(10.)).min_w_0().child(
        framed_panel(colors)
            .child(div().font_weight(FontWeight::SEMIBOLD).child(copy.title))
            .child(
                div()
                    .min_w_0()
                    .text_color(rgba(colors.muted))
                    .child(copy.reason),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .when(allow_next, |row| row.child(primary))
                    .when(
                        copy.next != Next::History && state != ConversationStateView::Empty,
                        |row| {
                            row.child(
                                Button::new(SharedString::from(format!("{key}:history")))
                                    .small()
                                    .child(conversation_skin::label(
                                        if state == ConversationStateView::SwitchRecoveryFailed {
                                            "重试切回终端"
                                        } else {
                                            "查看历史"
                                        },
                                        colors.text,
                                    ))
                                    .on_click(cx.listener(move |view, _, window, cx| {
                                        act(
                                            if state == ConversationStateView::SwitchRecoveryFailed {
                                                Next::RetryCleanup
                                            } else {
                                                Next::History
                                            },
                                            view,
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                        },
                    ),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn conversation_states_identify_the_failure_and_offer_a_next_step() {
        let states = [
            ConversationStateView::Empty,
            ConversationStateView::LoadingHistory,
            ConversationStateView::UnsupportedTarget,
            ConversationStateView::NetworkInterrupted,
            ConversationStateView::StopUnconfirmed,
            ConversationStateView::SwitchRecoveryFailed,
            ConversationStateView::RecoveryFailed,
            ConversationStateView::BackfillFailed,
        ];
        for state in states {
            let copy = state.copy();
            assert!(!copy.title.is_empty() && !copy.reason.is_empty() && !copy.label.is_empty());
        }
        assert_ne!(
            ConversationStateView::StopUnconfirmed.copy().reason,
            ConversationStateView::RecoveryFailed.copy().reason
        );
        assert_eq!(
            ConversationStateView::BackfillFailed.copy().next,
            Next::History
        );
        assert_eq!(
            ConversationStateView::SwitchRecoveryFailed.copy().next,
            Next::Retry
        );
    }

    #[::core::prelude::v1::test]
    fn conversation_switch_states_keep_their_user_facing_copy_and_action() {
        let expected = [
            (
                ConversationStateView::StopUnconfirmed,
                "停止尚未确认",
                "查看历史",
                Next::History,
            ),
            (
                ConversationStateView::SwitchStopUnconfirmed,
                "停止尚未确认",
                "重试清理",
                Next::RetryCleanup,
            ),
            (
                ConversationStateView::RecoveryFailed,
                "会话恢复失败",
                "重试恢复",
                Next::Retry,
            ),
            (
                ConversationStateView::SwitchRecoveryFailed,
                "会话恢复失败",
                "恢复会话",
                Next::Retry,
            ),
            (
                ConversationStateView::LoadingHistory,
                "正在准备会话",
                "查看已加载历史",
                Next::History,
            ),
        ];

        for (state, title, label, next) in expected {
            let copy = state.copy();
            assert_eq!(copy.title, title, "unexpected title for {state:?}");
            assert_eq!(copy.label, label, "unexpected action for {state:?}");
            assert_eq!(copy.next, next, "unexpected action kind for {state:?}");
            assert!(!copy.reason.is_empty(), "missing reason for {state:?}");
        }
    }

    #[::core::prelude::v1::test]
    fn conversation_states_backfill_history_does_not_request_engine_recovery() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = attempts.clone();
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            view.retry = Some(Arc::new(move || {
                observed.fetch_add(1, Ordering::Relaxed);
            }));
            view.state_surface = Some(ConversationStateView::BackfillFailed);
            view
        });
        host.update(&mut cx, |view, window, cx| {
            act(
                ConversationStateView::BackfillFailed.copy().next,
                view,
                window,
                cx,
            );
            assert!(view.history_open);
            assert_eq!(attempts.load(Ordering::Relaxed), 0);
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn empty_state_shows_its_copy_and_keeps_the_composer_actionable() {
        let copy = ConversationStateView::Empty.copy();
        assert_eq!(copy.title, "还没有消息");
        assert_eq!(copy.reason, "发送第一条消息开始会话。");
        assert_eq!(copy.label, "输入消息");
        assert_eq!(copy.next, Next::FocusComposer);

        use crate::conversation_view::ConversationView;
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use matou_native_runtime::{
            conversation::EngineState,
            protocol::{ConversationDraft, ConversationUpdate},
        };
        use std::sync::Arc;

        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 0), cx);
            view.send_action = Some(Arc::new(|_| true));
            view.handle_runtime_update(
                ConversationUpdate::Draft(ConversationDraft {
                    text: "可发送的草稿".into(),
                    generation: "generation".into(),
                    version: 1,
                }),
                cx,
            );
            view.set_engine(
                EngineState::Ready {
                    idle: true,
                    root_running: false,
                    waiting: false,
                    background_tasks: 0,
                },
                cx,
            );
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(360.)));
        visual.update(|window, cx| window.draw(cx).clear());
        let input = visual
            .debug_bounds("conversation-input")
            .expect("empty conversation keeps the input mounted");
        let send = visual
            .debug_bounds("conversation-send")
            .expect("draft makes the send action visible");
        assert!(input.size.height > px(0.) && send.size.height > px(0.));
        assert!(send.bottom() <= input.bottom());
    }

    #[::core::prelude::v1::test]
    fn retry_clears_old_disconnect_and_ignores_one_late_error_after_ready() {
        use matou_native_runtime::{
            conversation::EngineState,
            protocol::ConversationUpdate,
        };
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

        let attempts = Arc::new(AtomicUsize::new(0));
        let observed = attempts.clone();
        let mut cx = TestAppContext::single();
        let host = cx.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            view.retry = Some(Arc::new(move || {
                observed.fetch_add(1, Ordering::Relaxed);
            }));
            view.engine = EngineState::RecoveryFailed;
            view.state_surface = Some(ConversationStateView::NetworkInterrupted);
            view
        });
        host.update(&mut cx, |view, window, cx| {
            act(Next::Retry, view, window, cx);
            assert_eq!(attempts.load(Ordering::Relaxed), 1);
            assert_eq!(view.state_surface, None);
            view.set_engine(
                EngineState::Ready {
                    idle: true,
                    root_running: false,
                    waiting: false,
                    background_tasks: 0,
                },
                cx,
            );
            view.handle_runtime_update(
                ConversationUpdate::Error {
                    code: "STALE_WORKER".into(),
                    message: "stale worker error".into(),
                },
                cx,
            );
            assert_eq!(view.state_surface, None);
        })
        .unwrap();
    }
}
