pub(crate) use crate::card_status_strip::*;
use crate::{conversation_view::ConversationView, skin_engine::SurfaceRolePalette};
use gpui::{prelude::*, *};
#[cfg(test)]
use matou_native_core::sessions::InterfaceLocale;
fn available(action: Next, view: &ConversationView) -> bool {
    use Next::*;
    if !action.is_view_action()
        && view.strip.inspected.is_some()
        && view
            .host_statuses
            .first()
            .is_some_and(|s| s.state.blocks_other_repairs())
    {
        return false;
    }
    match action {
        History | BackfillHistory => !view.history_open,
        LoadedHistory => {
            !view.history_open && (view.send_action.is_some() || !view.timeline.items().is_empty())
        }
        Details | PathHelp => true,
        _ if view.strip_read_only => false,
        Recheck | Continue | RetryLaunch | RemoveFailed | RetryProvider | FreshCli => {
            view.strip_commands.is_some()
                && view
                    .host_statuses
                    .iter()
                    .any(|s| s.enabled.contains(&action))
        }
        FullHistory | Records | CloseNotice | RetrySurface => false,
        Settings => view.open_settings.is_some(),
        RetryTerminal | RetryCleanup => view.send_action.is_some(),
        Restore | RetryRecovery | RestoreConversation => {
            view.retry.is_some()
                && view.engine != matou_native_runtime::conversation::EngineState::Stopping
        }
    }
}

fn act(
    next: Next,
    view: &mut ConversationView,
    window: &mut Window,
    cx: &mut Context<ConversationView>,
) {
    if !available(next, view) {
        return;
    }
    use Next::*;
    match next {
        LoadedHistory | History | BackfillHistory => view.history_open = true,
        Settings => {
            if let Some(open) = &view.open_settings {
                open(window, cx);
            }
        }
        RetryCleanup | RetryTerminal => {
            if let Some(send) = &view.send_action {
                send(matou_native_runtime::protocol::ConversationAction::RetrySwitchCleanup);
            }
        }
        Restore | RetryRecovery | RestoreConversation => {
            if view.retry.as_ref().is_some_and(|retry| retry()) {
                view.retrying = true;
                view.state_surface = None;
            }
        }
        Recheck | Continue | RetryLaunch | RemoveFailed | RetryProvider | FreshCli => {
            if let Some(send) = &view.strip_commands {
                send(next, window, cx);
            }
        }
        PathHelp if view.strip.wrapped => view.strip.toggle_details(window, cx),
        PathHelp => view.strip.expanded = true,
        FullHistory | Records | CloseNotice | RetrySurface => return,
        Details => view.strip.toggle_details(window, cx),
    }
    cx.notify();
}

pub(super) fn render(
    state: ConversationStateView,
    statuses: Vec<ConversationStateView>,
    colors: SurfaceRolePalette,
    view: &ConversationView,
    window: &Window,
    cx: &mut Context<ConversationView>,
) -> Div {
    if state == ConversationStateView::RestoreUnverified
        && let Some(status) = &view.restore_status
    {
        return restore::render(status, colors, view, cx);
    }
    let locale = view.strip_locale;
    let copy = state.copy(locale);
    let reason = if state == ConversationStateView::RestoreUnverified {
        // Only localized copy belongs here, never provider diagnostics.
        copy.reason.to_owned()
    } else {
        view.host_statuses
            .iter()
            .find(|s| s.state == state && !s.reason.is_empty())
            .map(|s| s.reason.as_str())
            .unwrap_or(copy.reason)
            .replace(['\n', '\r'], " ")
    };
    let mut actions = copy.actions.iter().copied().filter_map(|a| {
        let enabled = available(a, view);
        // Provider retry and fresh launch have independent runtime gates.
        (enabled || (state == ConversationStateView::ProviderFailed && !view.strip_read_only))
            .then_some((a, enabled))
    });
    let primary = actions.next();
    let more: Vec<_> = actions.chain([(Next::Details, true)]).collect();
    StatusStrip {
        statuses,
        detached: false,
        state,
        locale,
        reason,
        primary,
        more,
        history_in_details: state == ConversationStateView::ProviderFailed && !view.history_open,
    }
    .render(
        &view.skin,
        colors,
        &view.strip,
        |v| &mut v.strip,
        act,
        window,
        cx,
    )
}

mod restore;

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn localized_actions_stay_visible_when_the_status_row_wraps() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 1), cx);
            v.strip_locale = InterfaceLocale::English;
            v.host_statuses.push(HostStatus {
                state: ConversationStateView::PathUnavailable,
                reason: "/review/workspace".into(),
                enabled: vec![Next::PathHelp],
                revision: None,
            });
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            host.update(&mut app, |v, _, c| {
                v.strip_locale = locale;
                c.notify();
            })
            .unwrap();
            for width in [300., 360., 442., 580.] {
                visual.simulate_resize(size(px(width), px(400.)));
                visual.update(|w, c| w.draw(c).clear());
                let strip = visual.debug_bounds("card-status-strip").unwrap();
                let primary = visual.debug_bounds("card-status-primary").unwrap();
                let more = visual.debug_bounds("card-status-more").unwrap();
                assert!(
                    primary.right() <= more.left()
                        && more.right() <= strip.right()
                        && primary.top() >= strip.top()
                        && more.bottom() <= strip.bottom(),
                    "{width}: primary={primary:?} more={more:?} strip={strip:?}"
                );
                assert!([px(32.), px(44.)].contains(&strip.size.height));
                if width == 580. || (width == 360. && locale == InterfaceLocale::Chinese) {
                    assert_eq!(strip.size.height, px(32.));
                }
                if width == 300. && locale == InterfaceLocale::English {
                    assert_eq!(strip.size.height, px(44.));
                }
            }
        }
    }

    #[::core::prelude::v1::test]
    fn clicking_empty_message_space_focuses_the_draft() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 1), cx);
            v.engine = matou_native_runtime::conversation::EngineState::Ready {
                idle: true,
                waiting: false,
                root_running: false,
                background_tasks: 0,
            };
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.update(|w, c| w.draw(c).clear());
        visual.simulate_click(point(px(40.), px(40.)), Modifiers::none());
        host.update(&mut app, |v, w, _| assert!(v.input.focus.is_focused(w)))
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn strip_menu_keyboard_expands_details_and_returns_to_the_input() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Dark, 1), cx);
            v.engine = matou_native_runtime::conversation::EngineState::RecoveryFailed;
            v.retry = Some(std::sync::Arc::new(|| true));
            v.strip_locale = InterfaceLocale::English;
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(485.), px(350.)));
        host.update(&mut app, |v, w, _| w.focus(&v.input.focus))
            .unwrap();
        visual.update(|w, c| w.draw(c).clear());
        let bounds = visual.debug_bounds("card-status-strip").unwrap();
        assert_eq!(bounds.size.height, px(32.));
        assert!(
            visual
                .debug_bounds("card-status-summary")
                .unwrap()
                .size
                .width
                < px(300.)
        );
        host.update(&mut app, |v, w, _| assert!(v.input.focus.is_focused(w)))
            .unwrap();
        let more = visual.debug_bounds("card-status-more").unwrap().center();
        visual.simulate_click(more, Modifiers::none());
        visual.simulate_keystrokes("down enter");
        visual.update(|w, c| w.draw(c).clear());
        assert_eq!(
            visual
                .debug_bounds("card-status-strip")
                .unwrap()
                .size
                .height,
            px(44.)
        );
        assert!(visual.debug_bounds("card-status-details").is_some());
        visual.simulate_click(more, Modifiers::none());
        visual.simulate_keystrokes("escape");
        host.update(&mut app, |v, _, _| assert!(v.strip.menu.is_none()))
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn strip_actions_preserve_their_sources_in_both_languages_and_read_only() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use ConversationStateView::*;
        use Next::*;
        use matou_native_runtime::protocol::ConversationAction;
        use std::{
            cell::RefCell,
            rc::Rc,
            sync::{Arc, Mutex},
        };
        let sent = Arc::new(Mutex::new(Vec::new()));
        let host_actions = Rc::new(RefCell::new(Vec::new()));
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            let sent = sent.clone();
            v.send_action = Some(Arc::new(move |a| {
                sent.lock().unwrap().push(a);
                true
            }));
            let observed = host_actions.clone();
            v.strip_commands = Some(Rc::new(move |a, _, _| observed.borrow_mut().push(a)));
            v
        });
        host.update(&mut app, |v, w, c| {
            for (state, expected) in [
                (StopUnconfirmed, &[History][..]),
                (SwitchStopUnconfirmed, &[RetryCleanup, History]),
                (RecoveryFailed, &[RetryRecovery, History]),
                (RestoreUnverified, &[RetryRecovery, History]),
                (
                    SwitchRecoveryFailed,
                    &[RestoreConversation, RetryTerminal, History],
                ),
                (UnsupportedTarget, &[Settings, History]),
                (NetworkInterrupted, &[Restore, History]),
                (LaunchFailed, &[RetryLaunch, RemoveFailed]),
                (ProviderFailed, &[RetryProvider, FreshCli]),
                (BackfillFailed, &[BackfillHistory]),
                (LoadingHistory, &[LoadedHistory]),
            ] {
                let en = state.copy(InterfaceLocale::English);
                assert_eq!(en.actions, expected);
                assert!(en.title.is_ascii() && en.reason.is_ascii());
                for &a in expected {
                    assert_ne!(
                        a.label(InterfaceLocale::English),
                        a.label(InterfaceLocale::Chinese)
                    );
                }
            }
            v.host_statuses = vec![HostStatus {
                state: LaunchFailed,
                reason: String::new(),
                enabled: vec![RetryLaunch, RemoveFailed],
                revision: None,
            }];
            act(RetryLaunch, v, w, c);
            act(RemoveFailed, v, w, c);
            assert_eq!(
                host_actions.borrow().as_slice(),
                &[RetryLaunch, RemoveFailed]
            );
            act(RetryCleanup, v, w, c);
            act(RetryTerminal, v, w, c);
            assert!(matches!(
                sent.lock().unwrap().as_slice(),
                [
                    ConversationAction::RetrySwitchCleanup,
                    ConversationAction::RetrySwitchCleanup
                ]
            ));
            v.strip_read_only = true;
            for a in [
                RetryCleanup,
                RetryTerminal,
                RetryLaunch,
                RemoveFailed,
                Restore,
                RetryProvider,
                FreshCli,
                Settings,
            ] {
                assert!(!available(a, v));
                act(a, v, w, c);
            }
            assert_eq!(sent.lock().unwrap().len(), 2);
            assert_eq!(host_actions.borrow().len(), 2);
            assert!(available(History, v));
        })
        .unwrap();
    }

    #[::core::prelude::v1::test]
    fn conversation_states_identify_the_failure_and_offer_a_next_step() {
        let states = [
            ConversationStateView::SwitchStopUnconfirmed,
            ConversationStateView::LoadingHistory,
            ConversationStateView::UnsupportedTarget,
            ConversationStateView::NetworkInterrupted,
            ConversationStateView::StopUnconfirmed,
            ConversationStateView::SwitchRecoveryFailed,
            ConversationStateView::RecoveryFailed,
            ConversationStateView::BackfillFailed,
        ];
        for state in states {
            let copy = state.copy(InterfaceLocale::Chinese);
            assert!(
                !copy.title.is_empty()
                    && !copy.reason.is_empty()
                    && !copy.actions[0].label(InterfaceLocale::Chinese).is_empty()
            );
        }
        assert_ne!(
            ConversationStateView::StopUnconfirmed
                .copy(InterfaceLocale::Chinese)
                .reason,
            ConversationStateView::RecoveryFailed
                .copy(InterfaceLocale::Chinese)
                .reason
        );
        assert_eq!(
            ConversationStateView::BackfillFailed
                .copy(InterfaceLocale::Chinese)
                .actions[0],
            Next::BackfillHistory
        );
        assert_eq!(
            ConversationStateView::SwitchRecoveryFailed
                .copy(InterfaceLocale::Chinese)
                .actions[0],
            Next::RestoreConversation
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
                Next::RetryRecovery,
            ),
            (
                ConversationStateView::SwitchRecoveryFailed,
                "会话恢复失败",
                "恢复会话",
                Next::RestoreConversation,
            ),
            (
                ConversationStateView::LoadingHistory,
                "正在准备会话",
                "查看已加载历史",
                Next::LoadedHistory,
            ),
        ];

        for (state, title, label, next) in expected {
            let copy = state.copy(InterfaceLocale::Chinese);
            assert_eq!(copy.title, title, "unexpected title for {state:?}");
            assert_eq!(
                copy.actions[0].label(InterfaceLocale::Chinese),
                label,
                "unexpected action for {state:?}"
            );
            assert_eq!(
                copy.actions[0], next,
                "unexpected action kind for {state:?}"
            );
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
                true
            }));
            view.state_surface = Some(ConversationStateView::BackfillFailed);
            view
        });
        host.update(&mut cx, |view, window, cx| {
            act(
                ConversationStateView::BackfillFailed
                    .copy(InterfaceLocale::Chinese)
                    .actions[0],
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
    fn empty_state_leaves_the_composer_actionable_without_a_strip() {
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
                    view: Default::default(),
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
        assert!(visual.debug_bounds("card-status-strip").is_none());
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
    fn unverified_restore_keeps_retry_and_history_in_both_languages() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use matou_native_runtime::{
            conversation::EngineState, owner::UNVERIFIED_RESTORE_MESSAGE, protocol::ConversationUpdate,
        };
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            v.retry = Some(std::sync::Arc::new(|| true));
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            let copy = ConversationStateView::RestoreUnverified.copy(locale);
            assert!(copy.reason.contains(locale.text("草稿", "draft")));
            assert!(copy.reason.contains(locale.text("重新核实", "verify")));
            assert!(!copy.reason.contains(UNVERIFIED_RESTORE_MESSAGE));
            host.update(&mut app, |v, _, c| {
                v.strip_locale = locale;
                v.set_engine(EngineState::RecoveryFailed, c);
                v.handle_runtime_update(
                    ConversationUpdate::Error {
                        code: "CONVERSATION_RESTORE_FAILED".into(),
                        message: UNVERIFIED_RESTORE_MESSAGE.into(),
                    },
                    c,
                );
            })
            .unwrap();
            for width in [300., 495.] {
                visual.simulate_resize(size(px(width), px(400.)));
                visual.update(|w, c| w.draw(c).clear());
                let strip = visual.debug_bounds("card-status-strip").unwrap();
                let primary = visual.debug_bounds("card-status-primary").unwrap();
                let more = visual.debug_bounds("card-status-more").unwrap();
                assert!(primary.right() <= more.left() && more.right() <= strip.right());
                assert!(more.bottom() <= strip.bottom());
            }
            let retry = visual.debug_bounds("card-status-primary").unwrap().center();
            visual.simulate_click(retry, Modifiers::none());
            host.update(&mut app, |v, _, _| {
                assert!(v.retrying && v.state_surface.is_none());
            })
            .unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn retry_clears_old_disconnect_and_ignores_stale_worker_after_ready() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use matou_native_runtime::{conversation::EngineState, protocol::ConversationUpdate};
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
                true
            }));
            view.engine = EngineState::RecoveryFailed;
            view.state_surface = Some(ConversationStateView::NetworkInterrupted);
            view
        });
        host.update(&mut cx, |view, window, cx| {
            act(Next::RetryRecovery, view, window, cx);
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
