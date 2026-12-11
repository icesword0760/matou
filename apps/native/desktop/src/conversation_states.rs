use crate::{
    card_context_menu::{CardMenu, CardMenuEvent, CardMenuItem, card_context_menu_with_selection},
    conversation_view::ConversationView,
    skin_engine::SurfaceRolePalette,
};
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
};
use matou_native_core::sessions::InterfaceLocale;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationStateView {
    LoadingHistory,
    UnsupportedTarget,
    NetworkInterrupted,
    StopUnconfirmed,
    SwitchStopUnconfirmed,
    RecoveryFailed,
    SwitchRecoveryFailed,
    BackfillFailed,
    ProviderRestoring,
    ProviderFailed,
    LaunchFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusAction {
    LoadedHistory,
    History,
    BackfillHistory,
    Settings,
    Restore,
    RetryRecovery,
    RestoreConversation,
    RetryCleanup,
    RetryTerminal,
    Details,
    RetryProvider,
    FreshCli,
    RetryLaunch,
    RemoveFailed,
}

impl Next {
    fn label(self, locale: InterfaceLocale) -> &'static str {
        use Next::*;
        let (zh, en) = match self {
            LoadedHistory => ("查看已加载历史", "View loaded history"),
            History => ("查看历史", "View history"),
            BackfillHistory => ("在会话界面查看完整历史", "View full conversation history"),
            Settings => ("打开设置", "Open settings"),
            Restore => ("手动恢复", "Restore"),
            RetryRecovery => ("重试恢复", "Retry recovery"),
            RestoreConversation => ("恢复会话", "Restore conversation"),
            RetryCleanup => ("重试清理", "Retry cleanup"),
            RetryTerminal => ("重试切回终端", "Retry terminal switch"),
            Details => ("详情", "Details"),
            RetryProvider => ("重试恢复", "Retry recovery"),
            FreshCli => ("新开 CLI", "Start fresh CLI"),
            RetryLaunch => ("重试启动", "Retry launch"),
            RemoveFailed => ("移除失败会话", "Remove failed session"),
        };
        locale.text(zh, en)
    }
}

pub(super) use StatusAction as Next;

enum Severity {
    Progress,
    Warning,
    Failure,
}
struct Copy {
    title: &'static str,
    reason: &'static str,
    actions: &'static [Next],
    severity: Severity,
}

impl ConversationStateView {
    fn copy(self, l: InterfaceLocale) -> Copy {
        use Next::*;
        use Severity::*;
        let (title, reason, actions, severity): (_, _, &'static [Next], _) = match self {
            Self::LoadingHistory => (
                l.text("正在准备会话", "Preparing session"),
                l.text("正在加载，可以继续编辑草稿。", "Loading. You can keep editing your draft."),
                &[LoadedHistory],
                Progress,
            ),
            Self::UnsupportedTarget => (
                l.text("当前目标不支持", "Unsupported target"),
                l.text("可在会话卡片设置里切回终端。", "Switch to the terminal in card settings."),
                &[Settings, History],
                Warning,
            ),
            Self::NetworkInterrupted => (
                l.text("连接断开", "Disconnected"),
                l.text("草稿已保留。检查连接后可以手动恢复。", "Your draft was kept. Check the connection and restore the session."),
                &[Restore, History],
                Failure,
            ),
            Self::StopUnconfirmed => (
                l.text("停止尚未确认", "Stop unconfirmed"),
                l.text("等待停止确认，暂时无法发送。", "Sending is paused until the stop is confirmed."),
                &[History],
                Warning,
            ),
            Self::SwitchStopUnconfirmed => (
                l.text("停止尚未确认", "Stop unconfirmed"),
                l.text("切换未完成，可重试清理。", "The switch is incomplete. Retry cleanup to continue."),
                &[RetryCleanup, History],
                Warning,
            ),
            Self::RecoveryFailed => (
                l.text("会话恢复失败", "Recovery failed"),
                l.text("草稿和已收到的对话仍可查看。", "Your draft and received messages are still available."),
                &[RetryRecovery, History],
                Failure,
            ),
            Self::SwitchRecoveryFailed => (
                l.text("会话恢复失败", "Recovery failed"),
                l.text("终端未就绪或身份未确认。可以恢复会话或重试切回终端。", "The terminal or its identity was not ready. Restore the conversation or retry the switch."),
                &[RestoreConversation, RetryTerminal, History],
                Failure,
            ),
            Self::LaunchFailed => (
                l.text("会话启动失败", "Launch failed"),
                l.text("可以重试启动或移除失败会话。", "Retry the launch or remove the failed session."),
                &[RetryLaunch, RemoveFailed],
                Failure,
            ),
            Self::ProviderFailed => (
                l.text("服务恢复失败", "Provider restore failed"),
                l.text("可重试恢复或新开 CLI。", "Retry recovery or start a fresh CLI."),
                &[RetryProvider, FreshCli],
                Warning,
            ),
            Self::ProviderRestoring => (
                l.text("正在恢复会话", "Restoring session"),
                l.text("等待服务确认。", "Waiting for the provider."),
                &[],
                Progress,
            ),
            Self::BackfillFailed => (
                l.text("部分历史未写回", "History partly restored"),
                l.text("可在会话历史中查看已保存的内容。", "View saved messages in conversation history."),
                &[BackfillHistory],
                Warning,
            ),
        };
        Copy {
            title,
            reason,
            actions,
            severity,
        }
    }
}

#[derive(PartialEq, Eq)]
pub struct HostStatus {
    pub state: ConversationStateView,
    pub reason: String,
    pub enabled: Vec<StatusAction>,
    pub revision: Option<u64>,
}
pub(super) struct StripControls {
    state: Option<ConversationStateView>,
    attempt: Option<u64>,
    expanded: bool,
    menu: Option<(Point<Pixels>, usize)>,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
}
impl StripControls {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            state: None,
            attempt: None,
            expanded: false,
            menu: None,
            focus: cx.focus_handle(),
            previous: None,
        }
    }
    pub(super) fn dismiss(&mut self, window: &mut Window) -> bool {
        if self.menu.is_none() {
            return false;
        }
        self.close(window);
        true
    }

    fn close(&mut self, window: &mut Window) {
        self.menu = None;
        if let Some(focus) = self.previous.take() {
            if self.focus.is_focused(window) {
                window.focus(&focus);
            }
        }
    }
    pub(super) fn sync(
        &mut self,
        state: Option<ConversationStateView>,
        attempt: Option<u64>,
        window: &mut Window,
    ) {
        if self.state != state || self.attempt != attempt {
            self.attempt = attempt;
            self.close(window);
            self.expanded = false;
            self.state = state;
        }
    }
}

fn available(action: Next, view: &ConversationView) -> bool {
    use Next::*;
    match action {
        History | BackfillHistory => !view.history_open,
        LoadedHistory => {
            !view.history_open && (view.send_action.is_some() || !view.timeline.items().is_empty())
        }
        Details => true,
        _ if view.strip_read_only => false,
        RetryLaunch | RemoveFailed | RetryProvider | FreshCli => {
            view.strip_commands.is_some()
                && view
                    .host_status
                    .as_ref()
                    .is_some_and(|s| s.enabled.contains(&action))
        }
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
        RetryLaunch | RemoveFailed | RetryProvider | FreshCli => {
            if let Some(send) = &view.strip_commands {
                send(next, window, cx);
            }
        }
        Details => view.strip.expanded = !view.strip.expanded,
    }
    cx.notify();
}

pub(super) fn render(
    state: ConversationStateView,
    colors: SurfaceRolePalette,
    view: &ConversationView,
    window: &Window,
    cx: &mut Context<ConversationView>,
) -> Div {
    let locale = view.strip_locale;
    let copy = state.copy(locale);
    let reason = view
        .host_status
        .as_ref()
        .filter(|s| s.state == state && !s.reason.is_empty())
        .map(|s| s.reason.as_str())
        .unwrap_or(copy.reason)
        .replace(['\n', '\r'], " ");
    let mut actions = copy.actions.iter().copied().filter_map(|a| {
        let enabled = available(a, view);
        // Provider retry and fresh launch have independent runtime gates.
        (enabled || (state == ConversationStateView::ProviderFailed && !view.strip_read_only))
            .then_some((a, enabled))
    });
    let primary = actions.next();
    let more: Vec<_> = actions.chain([(Next::Details, true)]).collect();
    StatusStrip {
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

/// The host resolves commands and their availability. The strip owns only
/// appearance, its disclosure and the keyboard interaction of its menu.
struct StatusStrip {
    state: ConversationStateView,
    locale: InterfaceLocale,
    reason: String,
    primary: Option<(Next, bool)>,
    more: Vec<(Next, bool)>,
    history_in_details: bool,
}

impl StatusStrip {
    fn render<V: 'static>(
        self,
        skin: &crate::skin_engine::ResolvedSkin,
        colors: SurfaceRolePalette,
        controls: &StripControls,
        strip: fn(&mut V) -> &mut StripControls,
        act: fn(Next, &mut V, &mut Window, &mut Context<V>),
        window: &Window,
        cx: &mut Context<V>,
    ) -> Div {
        let Self {
            state,
            locale,
            reason,
            primary,
            more,
            history_in_details,
        } = self;
        let copy = state.copy(locale);
        let dot = match copy.severity {
            Severity::Progress => colors.muted,
            Severity::Warning => colors.warning,
            Severity::Failure => colors.danger,
        };
        let overlay = controls.menu.and_then(|(origin, idx)| {
            let viewport = window.viewport_size();
            let owner = cx.weak_entity();
            let menu = CardMenu::actions(
                more.iter()
                    .map(|(a, enabled)| CardMenuItem {
                        action: *a,
                        label: a.label(locale).into(),
                        disabled_reason: (!enabled).then(|| {
                            locale
                                .text("当前不可用", "Currently unavailable")
                                .to_owned()
                        }),
                        show_readiness_hint: false,
                        danger: *a == Next::RemoveFailed,
                    })
                    .collect(),
            );
            let panel = card_context_menu_with_selection(
                &menu,
                origin,
                viewport,
                &controls.focus,
                !skin.card_header_is_dark(),
                Some(idx),
                Some(skin),
                move |event, window, cx| {
                    let _ = owner.update(cx, |view, cx| {
                        strip(view).close(window);
                        if strip(view).state == Some(state)
                            && let CardMenuEvent::Activate(action) = event
                        {
                            act(action, view, window, cx);
                        }
                        cx.notify();
                    });
                },
            )?;
            let items = more.clone();
            Some(deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("card-status-menu")
                        .w(viewport.width)
                        .h(viewport.height)
                        .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, c| {
                            let Some((_, index)) = strip(v).menu.as_mut() else {
                                return;
                            };
                            match e.keystroke.key.as_str() {
                                "down" | "tab" if !e.keystroke.modifiers.shift => {
                                    *index = (*index + 1) % items.len()
                                }
                                "up" | "tab" => *index = (*index + items.len() - 1) % items.len(),
                                "enter" => {
                                    let (a, enabled) = items[(*index).min(items.len() - 1)];
                                    if !enabled {
                                        c.stop_propagation();
                                        return;
                                    }
                                    strip(v).close(w);
                                    act(a, v, w, c);
                                }
                                _ => return,
                            }
                            c.stop_propagation();
                            c.notify();
                        }))
                        .child(panel),
                ),
            ))
        });
        let expanded = controls.expanded;
        let row = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(if expanded { 25. } else { 30. }))
            .min_w_0()
            .child(div().flex_none().size(px(7.)).rounded_full().bg(rgba(dot)))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .child(copy.title),
            )
            .child(
                div()
                    .debug_selector(|| "card-status-summary".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgba(colors.muted))
                    .when(!expanded, |d| d.child(reason.clone())),
            )
            .children(primary.map(|(a, enabled)| {
                Button::new(("card-status-primary", cx.entity_id()))
                    .debug_selector(|| "card-status-primary".into())
                    .disabled(!enabled)
                    .small()
                    .ghost()
                    .h(px(24.))
                    .label(a.label(locale))
                    .on_click(cx.listener(move |v, _, w, c| act(a, v, w, c)))
            }))
            .child(
                Button::new(("card-status-more", cx.entity_id()))
                    .debug_selector(|| "card-status-more".into())
                    .small()
                    .ghost()
                    .h(px(24.))
                    .label(locale.text("更多 ▾", "More ▾"))
                    .on_click(cx.listener(move |v, e: &ClickEvent, w, c| {
                        let controls = strip(v);
                        controls.previous = w.focused(c);
                        controls.menu = Some((e.position(), 0));
                        w.focus(&controls.focus);
                        c.notify();
                    })),
            );
        div()
            .debug_selector(|| "card-status-strip".into())
            .flex_none()
            .min_w_0()
            .px(px(10.))
            .h(px(if expanded { 44. } else { 32. }))
            .border_t_1()
            .border_color(rgba(colors.border))
            .text_color(rgba(
                crate::conversation_style::ConversationStyle::resolve(skin).secondary,
            ))
            .child(row)
            .when(expanded, |d| {
                let full_reason = reason.clone();
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .id("card-status-details")
                                .debug_selector(|| "card-status-details".into())
                                .tooltip(move |w, c| {
                                    gpui_component::tooltip::Tooltip::new(full_reason.clone())
                                        .build(w, c)
                                })
                                .truncate()
                                .line_height(px(16.))
                                .text_size(px(12.))
                                .text_color(rgba(colors.muted))
                                .child(reason.clone()),
                        )
                        .when(history_in_details, |row| {
                            row.child(
                                Button::new(("card-status-detail-history", cx.entity_id()))
                                    .small()
                                    .ghost()
                                    .h(px(17.))
                                    .label(Next::History.label(locale))
                                    .on_click(
                                        cx.listener(move |v, _, w, c| act(Next::History, v, w, c)),
                                    ),
                            )
                        }),
                )
            })
            .children(overlay)
    }
}
#[cfg(test)]
mod tests {
    use super::*;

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
        visual.simulate_resize(size(px(370.), px(350.)));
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
                < px(185.)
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
            v.host_status = Some(HostStatus {
                state: LaunchFailed,
                reason: String::new(),
                enabled: vec![RetryLaunch, RemoveFailed],
                revision: None,
            });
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
