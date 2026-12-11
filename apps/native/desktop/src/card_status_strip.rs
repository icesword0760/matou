use crate::{
    card_context_menu::{CardMenu, CardMenuEvent, CardMenuItem, card_context_menu_with_selection},
    skin_engine::SurfaceRolePalette,
    skin_engine::{ResolvedSkin, SurfaceRole},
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
    Switching,
    TerminalSwitchFailed,
    TasksStopped,
    MissingHistory,
    CorruptHistory,
    TerminalRecoveryFailed,
    PathUnavailable,
    EgressPaused,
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
    PathHelp,
    FullHistory,
    Records,
    CloseNotice,
    RetrySurface,
    Recheck,
    Continue,
}

impl Next {
    pub fn is_history(self) -> bool {
        matches!(
            self,
            Self::History
                | Self::FullHistory
                | Self::BackfillHistory
                | Self::Records
                | Self::LoadedHistory
        )
    }
    pub(crate) fn label(self, locale: InterfaceLocale) -> &'static str {
        use Next::*;
        let (zh, en) = match self {
            LoadedHistory => ("查看已加载历史", "View loaded history"),
            History => ("查看历史", "View history"),
            BackfillHistory => ("查看会话历史", "View conversation history"),
            Settings => ("打开设置", "Open settings"),
            Restore => ("手动恢复", "Restore"),
            RetryRecovery => ("重试恢复", "Retry recovery"),
            RestoreConversation => ("恢复会话", "Restore conversation"),
            RetryCleanup => ("重试清理", "Retry cleanup"),
            RetryTerminal => ("重试切回终端", "Retry terminal switch"),
            PathHelp => ("查看恢复方法", "View recovery instructions"),
            FullHistory => ("查看完整历史", "View full history"),
            Records => ("查看会话记录", "View session records"),
            CloseNotice => ("关闭提示", "Dismiss notice"),
            RetrySurface => ("重试恢复", "Retry recovery"),
            Recheck => ("重查", "Recheck"),
            Continue => ("继续", "Continue"),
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
pub(crate) struct Copy {
    pub(crate) title: &'static str,
    pub(crate) reason: &'static str,
    pub(crate) actions: &'static [Next],
    severity: Severity,
}

impl ConversationStateView {
    pub(crate) fn copy(self, l: InterfaceLocale) -> Copy {
        use Next::*;
        use Severity::*;
        let (title, reason, actions, severity): (_, _, &'static [Next], _) = match self {
            Self::TasksStopped => (
                l.text("部分任务已停止","Some tasks stopped"),
                l.text("已回到原界面，可以手动继续任务。","The original view is ready. Resume stopped tasks manually."),
                &[],Warning,
            ),
            Self::Switching => (l.text("正在切换","Switching"),l.text("正在等待目标界面就绪。","Waiting for the target interface."), &[], Progress),
            Self::TerminalSwitchFailed => (l.text("切换恢复失败","Switch recovery failed"),l.text("可以查看已保存的会话记录。","Saved conversation history is available."), &[FullHistory], Failure),
            Self::MissingHistory => (l.text("终端记录缺失","Terminal records missing"),l.text("部分终端记录文件缺失。","Some terminal history files are missing."), &[Records,CloseNotice], Warning),
            Self::CorruptHistory => (l.text("终端记录损坏","Terminal records damaged"),l.text("部分终端记录无法读取。","Some terminal records could not be read."), &[Records,CloseNotice], Warning),
            Self::TerminalRecoveryFailed => (l.text("终端恢复失败","Terminal recovery failed"),l.text("可以再次恢复此终端。","Retry recovery for this terminal."), &[RetrySurface], Failure),
            Self::PathUnavailable => (l.text("工作区路径不可用","Workspace path unavailable"),l.text("请恢复工作区目录。","Restore the workspace directory."), &[PathHelp], Failure),
            Self::EgressPaused => (l.text("出口保护已暂停会话","Session paused by egress protection"),l.text("请检查连接后继续。","Check the connection before continuing."), &[Recheck,Continue], Warning),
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

#[derive(Clone, PartialEq, Eq)]
pub struct HostStatus {
    pub state: ConversationStateView,
    pub reason: String,
    pub enabled: Vec<StatusAction>,
    pub revision: Option<u64>,
}
pub(super) struct StripControls {
    pub(crate) state: Option<ConversationStateView>,
    attempt: Option<u64>,
    pub(crate) expanded: bool,
    whole_menu: bool,
    pub(crate) menu: Option<(Point<Pixels>, usize)>,
    focus: FocusHandle,
    previous: Option<FocusHandle>,
}
impl StripControls {
    pub(super) fn new(cx: &App) -> Self {
        Self {
            state: None,
            attempt: None,
            expanded: false,
            whole_menu: false,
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

    pub(crate) fn open(&mut self, origin: Point<Pixels>, all: bool, window: &mut Window, cx: &App) {
        self.previous = window.focused(cx);
        self.whole_menu = all;
        self.menu = Some((origin, 0));
        window.focus(&self.focus);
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

/// The host resolves commands and their availability. The strip owns only
/// appearance, its disclosure and the keyboard interaction of its menu.
pub(crate) struct StatusStrip {
    pub(crate) state: ConversationStateView,
    pub(crate) locale: InterfaceLocale,
    pub(crate) reason: String,
    pub(crate) primary: Option<(Next, bool)>,
    pub(crate) more: Vec<(Next, bool)>,
    pub(crate) history_in_details: bool,
    pub(crate) detached: bool,
}

impl StatusStrip {
    pub(crate) fn render<V: 'static>(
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
            detached,
        } = self;
        let copy = state.copy(locale);
        let label = |a: Next| {
            if detached && a.is_history() {
                locale.text(
                    "返回主工作台查看历史",
                    "Return to workspace to view history",
                )
            } else {
                a.label(locale)
            }
        };
        let dot = match copy.severity {
            Severity::Progress => colors.muted,
            Severity::Warning => colors.warning,
            Severity::Failure => colors.danger,
        };
        let overlay = controls.menu.and_then(|(origin, idx)| {
            let attempt = controls.attempt;
            let viewport = window.viewport_size();
            let owner = cx.weak_entity();
            let items: Vec<_> = primary
                .filter(|_| controls.whole_menu)
                .into_iter()
                .chain(more.iter().copied())
                .chain((controls.whole_menu && history_in_details).then_some((Next::History, true)))
                .collect();
            let menu = CardMenu::actions(
                items
                    .iter()
                    .map(|(a, enabled)| CardMenuItem {
                        action: *a,
                        label: label(*a).into(),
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
                            && strip(view).attempt == attempt
                            && let CardMenuEvent::Activate(action) = event
                        {
                            act(action, view, window, cx);
                        }
                        cx.notify();
                    });
                },
            )?;

            Some(deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("card-status-menu")
                        .debug_selector(|| "card-status-menu".into())
                        .key_context("CardStatusMenu")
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
                                "escape" => strip(v).close(w),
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
                    .label(label(a))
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
                        controls.open(e.position(), false, w, c);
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
                                    .label(label(Next::History))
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

/// A terminal window owns the disclosure and focus for each card it presents.
pub struct TerminalStrip {
    controls: StripControls,
    pub header_focus: FocusHandle,
    pub header_origin: std::rc::Rc<std::cell::Cell<Point<Pixels>>>,
    host: Option<HostStatus>,
    locale: InterfaceLocale,
    skin: std::sync::Arc<ResolvedSkin>,
    read_only: bool,
    detached: bool,
    dispatch: std::rc::Rc<dyn Fn(Next, &mut Window, &mut App)>,
}
impl TerminalStrip {
    pub fn new(
        skin: std::sync::Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        detached: bool,
        dispatch: impl Fn(Next, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Self {
        Self {
            detached,
            controls: StripControls::new(cx),
            header_origin: Default::default(),
            header_focus: cx.focus_handle().tab_stop(true),
            host: None,
            skin,
            locale,
            read_only: false,
            dispatch: std::rc::Rc::new(dispatch),
        }
    }
    pub fn configure(
        &mut self,
        host: Option<HostStatus>,
        skin: std::sync::Arc<ResolvedSkin>,
        locale: InterfaceLocale,
        read_only: bool,
        terminal_focus: Option<FocusHandle>,
        w: &mut Window,
        c: &mut Context<Self>,
    ) {
        if self.host != host
            || self.locale != locale
            || !std::sync::Arc::ptr_eq(&self.skin, &skin)
            || self.read_only != read_only
        {
            let state = host.as_ref().map(|x| x.state);
            let attempt = host.as_ref().and_then(|x| x.revision);
            let changed = state != self.controls.state || attempt != self.controls.attempt;
            self.controls.sync(state, attempt, w);
            if state.is_none()
                && self.header_focus.is_focused(w)
                && let Some(focus) = terminal_focus
            {
                w.focus(&focus);
            }
            if changed {
                self.controls.expanded = matches!(
                    state,
                    Some(
                        ConversationStateView::LaunchFailed
                            | ConversationStateView::ProviderFailed
                            | ConversationStateView::TerminalRecoveryFailed
                            | ConversationStateView::TerminalSwitchFailed
                            | ConversationStateView::EgressPaused
                    )
                );
            }
            self.host = host;
            self.locale = locale;
            self.skin = skin;
            self.read_only = read_only;
            c.notify();
        }
    }
    pub fn dismiss_menu(&mut self, w: &mut Window, c: &mut Context<Self>) {
        if self.controls.dismiss(w) {
            c.notify();
        }
    }
    pub fn keyboard_entry(entity: Entity<Self>, event: &KeyDownEvent, w: &mut Window, c: &mut App) {
        let k = &event.keystroke;
        if k.key == "f10"
            && k.modifiers
                == (Modifiers {
                    shift: true,
                    ..Default::default()
                })
        {
            entity.update(c, |v, c| v.open_menu(v.header_origin.get(), w, c));
            c.stop_propagation();
        }
    }
    pub fn open_menu(&mut self, p: Point<Pixels>, w: &mut Window, c: &mut Context<Self>) {
        self.controls.open(p, true, w, c);
        c.notify();
    }
    fn activate(a: Next, v: &mut Self, w: &mut Window, c: &mut Context<Self>) {
        if a == Next::PathHelp {
            v.controls.expanded = true;
            c.notify();
        } else if a == Next::Details {
            v.controls.expanded = !v.controls.expanded;
            c.notify();
        } else if v.host.as_ref().is_some_and(|h| h.enabled.contains(&a)) {
            (v.dispatch)(a, w, c);
        }
    }
}
impl Render for TerminalStrip {
    fn render(&mut self, w: &mut Window, c: &mut Context<Self>) -> impl IntoElement {
        let Some(h) = &self.host else { return div() };
        crate::conversation_skin::mount(&self.skin, c);
        let copy = h.state.copy(self.locale);
        let mut actions = copy.actions.iter().copied().filter_map(|a| {
            let enabled = h.enabled.contains(&a);
            (enabled || (!self.read_only && h.state == ConversationStateView::ProviderFailed))
                .then_some((a, enabled))
        });
        let primary = if matches!(
            h.state,
            ConversationStateView::MissingHistory | ConversationStateView::CorruptHistory
        ) && !h.enabled.contains(&Next::Records)
        {
            None
        } else {
            actions.next()
        };
        StatusStrip {
            detached: self.detached,
            state: h.state,
            locale: self.locale,
            reason: if h.reason.is_empty() {
                copy.reason.into()
            } else {
                h.reason.replace(['\n', '\r'], " ")
            },
            primary,
            more: actions.chain([(Next::Details, true)]).collect(),
            history_in_details: h.state == ConversationStateView::ProviderFailed
                && h.enabled.contains(&Next::History),
        }
        .render(
            &self.skin,
            self.skin.surface(SurfaceRole::Document),
            &self.controls,
            |v| &mut v.controls,
            Self::activate,
            w,
            c,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn terminal_status_actions_and_localized_copy_match_the_source() {
        use ConversationStateView::*;
        use StatusAction::*;
        for (state, actions) in [
            (PathUnavailable, &[PathHelp][..]),
            (EgressPaused, &[Recheck, Continue]),
            (ProviderRestoring, &[]),
            (ProviderFailed, &[RetryProvider, FreshCli]),
            (Switching, &[]),
            (TasksStopped, &[]),
            (SwitchStopUnconfirmed, &[RetryCleanup, History]),
            (TerminalSwitchFailed, &[FullHistory]),
            (MissingHistory, &[Records, CloseNotice]),
            (CorruptHistory, &[Records, CloseNotice]),
            (BackfillFailed, &[BackfillHistory]),
            (TerminalRecoveryFailed, &[RetrySurface]),
            (LaunchFailed, &[RetryLaunch, RemoveFailed]),
        ] {
            let english = state.copy(InterfaceLocale::English);
            let chinese = state.copy(InterfaceLocale::Chinese);
            assert_eq!(english.actions, actions);
            assert_eq!(chinese.actions, actions);
            assert!(english.title.is_ascii() && english.reason.is_ascii());
            assert_ne!(english.title, chinese.title);
            for action in actions {
                assert_ne!(
                    action.label(InterfaceLocale::English),
                    action.label(InterfaceLocale::Chinese)
                );
            }
        }
        assert!(
            !BackfillHistory
                .label(InterfaceLocale::English)
                .contains("full")
        );
    }
}
