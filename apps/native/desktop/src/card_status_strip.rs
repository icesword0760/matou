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
    RestoreUnverified,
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
    pub fn is_view_action(self) -> bool {
        self.is_history() || matches!(self, Self::PathHelp | Self::Details | Self::CloseNotice)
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
    pub fn blocks_other_repairs(self) -> bool {
        matches!(self, Self::PathUnavailable | Self::EgressPaused)
    }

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
                l.text("可重试恢复，或查看可用的历史记录。", "Retry recovery or check for available history."),
                &[RetryRecovery, History],
                Failure,
            ),
            Self::RestoreUnverified => (
                l.text("账号或权限未核实", "Access unverified"),
                l.text("恢复已暂停，草稿已保留。重试会重新核实原会话的账号、权限和模型。", "Recovery paused. Your draft was kept. Retry to verify the original account, permissions and model."),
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
    pub(crate) inspected: Option<ConversationStateView>,
    saved_expanded: bool,
    pub(crate) wrapped: bool,
    reading_reason: bool,
    origin: Point<Pixels>,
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
            inspected: None,
            saved_expanded: false,
            wrapped: false,
            reading_reason: false,
            origin: Point::default(),
            whole_menu: false,
            menu: None,
            focus: cx.focus_handle(),
            previous: None,
        }
    }
    pub(super) fn dismiss(&mut self, window: &mut Window) -> bool {
        if self.menu.is_none() && !self.reading_reason {
            return false;
        }
        self.close(window);
        true
    }

    pub(crate) fn open(&mut self, origin: Point<Pixels>, all: bool, window: &mut Window, cx: &App) {
        self.previous = window.focused(cx);
        self.reading_reason = false;
        self.origin = origin;
        self.whole_menu = all;
        self.menu = Some((origin, 0));
        window.focus(&self.focus);
    }
    fn close(&mut self, window: &mut Window) {
        self.menu = None;
        self.reading_reason = false;
        if let Some(focus) = self.previous.take() {
            if self.focus.is_focused(window) {
                window.focus(&focus);
            }
        }
    }
    pub(crate) fn validate_inspection(&mut self, states: &[ConversationStateView]) {
        if self.inspected.is_some_and(|state| !states.contains(&state)) {
            self.finish_inspection();
        }
    }

    fn finish_inspection(&mut self) {
        self.inspected = None;
        self.expanded = self.saved_expanded;
    }

    pub(crate) fn toggle_details(&mut self, window: &mut Window, cx: &App) {
        if self.wrapped {
            self.previous = window.focused(cx);
            self.reading_reason = true;
            window.focus(&self.focus);
        } else if self.inspected.is_some() {
            self.finish_inspection();
        } else {
            self.expanded = !self.expanded;
        }
    }

    pub(super) fn sync(
        &mut self,
        state: Option<ConversationStateView>,
        attempt: Option<u64>,
        window: &mut Window,
    ) {
        if self.state != state || self.attempt != attempt {
            self.inspected = None;
            self.attempt = attempt;
            self.close(window);
            self.expanded = false;
            self.state = state;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StripMenuItem {
    Action(Next),
    Inspect(ConversationStateView),
}

/// Both modes supply the ordered statuses and available commands for this card.
pub(crate) struct StatusStrip {
    pub(crate) statuses: Vec<ConversationStateView>,
    pub(crate) state: ConversationStateView,
    pub(crate) locale: InterfaceLocale,
    pub(crate) reason: String,
    pub(crate) primary: Option<(Next, bool)>,
    pub(crate) more: Vec<(Next, bool)>,
    pub(crate) history_in_details: bool,
    pub(crate) detached: bool,
}

fn reason_tooltip(reason: &str, window: &mut Window, cx: &mut App) -> AnyView {
    let width = (window.viewport_size().width - px(48.)).min(px(320.));
    let text = reason.to_owned();
    gpui_component::tooltip::Tooltip::element(move |_, _| {
        div().max_w(width).whitespace_normal().child(text.clone())
    })
    .build(window, cx)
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
            statuses,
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
            let winner = controls.state;
            let mut items: Vec<_> = primary
                .filter(|_| controls.whole_menu)
                .into_iter()
                .chain(more.iter().copied())
                .chain(
                    ((controls.whole_menu || controls.wrapped) && history_in_details)
                        .then_some((Next::History, true)),
                )
                .map(|(action, enabled)| (StripMenuItem::Action(action), enabled))
                .collect();
            let group_start = items.len();
            items.extend(
                statuses
                    .iter()
                    .filter(|s| **s != state)
                    .map(|s| (StripMenuItem::Inspect(*s), true)),
            );
            let select =
                move |item, view: &mut V, window: &mut Window, cx: &mut Context<V>| match item {
                    StripMenuItem::Action(a) => act(a, view, window, cx),
                    StripMenuItem::Inspect(s) => {
                        let controls = strip(view);
                        if controls.inspected.is_none() {
                            controls.saved_expanded = controls.expanded;
                        }
                        if Some(s) == winner {
                            controls.finish_inspection();
                        } else {
                            controls.inspected = Some(s);
                            controls.expanded = true;
                        }
                    }
                };
            let menu = CardMenu::actions(
                items
                    .iter()
                    .map(|(a, enabled)| CardMenuItem {
                        action: *a,
                        label: match a {
                            StripMenuItem::Action(a) => label(*a),
                            StripMenuItem::Inspect(s) => s.copy(locale).title,
                        }
                        .into(),
                        disabled_reason: (!enabled).then(|| {
                            locale
                                .text("当前不可用", "Currently unavailable")
                                .to_owned()
                        }),
                        show_readiness_hint: false,
                        danger: *a == StripMenuItem::Action(Next::RemoveFailed),
                    })
                    .collect(),
            );
            let menu = menu.with_section(group_start);
            let panel = card_context_menu_with_selection(
                &menu,
                origin,
                viewport,
                &controls.focus,
                !skin.card_header_is_dark(),
                Some(idx),
                Some(skin),
                8.,
                move |event, window, cx| {
                    let _ = owner.update(cx, |view, cx| {
                        strip(view).close(window);
                        if strip(view).inspected.or(strip(view).state) == Some(state)
                            && strip(view).state == winner
                            && strip(view).attempt == attempt
                            && let CardMenuEvent::Activate(action) = event
                        {
                            select(action, view, window, cx);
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
                                    select(a, v, w, c);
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
        let reason_panel = controls.reading_reason.then(|| {
            let viewport = window.viewport_size();
            let dismiss = move |v: &mut V, w: &mut Window, c: &mut Context<V>| {
                strip(v).close(w);
                c.notify();
            };
            deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("status-reason-overlay")
                        .w(viewport.width)
                        .h(viewport.height)
                        .occlude()
                        .track_focus(&controls.focus)
                        .on_any_mouse_down(cx.listener(move |v, _, w, c| {
                            c.stop_propagation();
                            dismiss(v, w, c);
                        }))
                        .on_key_down(cx.listener(move |v, e: &KeyDownEvent, w, c| {
                            if matches!(e.keystroke.key.as_str(), "escape" | "enter") {
                                c.stop_propagation();
                                dismiss(v, w, c);
                            }
                        }))
                        .child(
                            anchored()
                                .position(controls.origin)
                                .snap_to_window_with_margin(px(8.))
                                .child(
                                    div()
                                        .id("status-reason-text")
                                        .debug_selector(|| "card-status-full-reason".into())
                                        .w((viewport.width - px(32.)).min(px(320.)))
                                        .max_h(viewport.height - px(24.))
                                        .overflow_y_scroll()
                                        .bg(rgba(colors.background))
                                        .border_1()
                                        .border_color(rgba(colors.border))
                                        .rounded(px(6.))
                                        .shadow_md()
                                        .px(px(10.))
                                        .py(px(6.))
                                        .text_size(px(12.))
                                        .line_height(px(18.))
                                        .text_color(rgba(colors.text))
                                        .whitespace_normal()
                                        .child(reason.clone()),
                                ),
                        ),
                ),
            )
        });
        let expanded = controls.expanded;
        let wrapped = controls.wrapped;
        let owner = cx.weak_entity();
        let actions = div()
            .flex()
            .ml_auto()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .children(primary.map(|(a, enabled)| {
                Button::new(("card-status-primary", cx.entity_id()))
                    .debug_selector(|| "card-status-primary".into())
                    .disabled(!enabled)
                    .small()
                    .ghost()
                    .h(px(24.))
                    .label(if a == Next::PathHelp {
                        locale.text("查看恢复方法", "Recovery help")
                    } else {
                        label(a)
                    })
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
        // The layout engine wraps the action group as a unit using actual glyph
        // widths. The summary can give up all but an ellipsis before it wraps.
        let row = div()
            .flex()
            .flex_wrap()
            .flex_none()
            .items_center()
            .content_center()
            .gap_x(px(6.))
            .min_h(px(if expanded { 25. } else { 30. }))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .h(px(19.))
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(7.)).rounded_full().bg(rgba(dot)))
                    .child(
                        div()
                            .whitespace_nowrap()
                            .text_size(px(13.))
                            .line_height(px(19.))
                            .child(copy.title),
                    ),
            )
            .child(
                div()
                    .id("card-status-summary")
                    .debug_selector(|| "card-status-summary".into())
                    .flex_1()
                    .flex_basis(px(if reason.is_empty() { 0. } else { 12. }))
                    .min_w_0()
                    .h(px(19.))
                    .line_height(px(19.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(rgba(colors.muted))
                    .when(!expanded || wrapped, |d| d.child(reason.clone()))
                    .when(wrapped, |d| {
                        let text = reason.clone();
                        d.tooltip(move |w, c| reason_tooltip(&text, w, c))
                    }),
            )
            .child(actions)
            .on_children_prepainted(move |bounds, window, _| {
                let [title, _, actions] = bounds.as_slice() else {
                    return;
                };
                let next = actions.top() >= title.bottom();
                if next != wrapped {
                    let owner = owner.clone();
                    window.on_next_frame(move |_, cx| {
                        let _ = owner.update(cx, |view, c| {
                            strip(view).wrapped = next;
                            c.notify();
                        });
                    });
                }
            });
        div()
            .debug_selector(|| "card-status-strip".into())
            .flex_none()
            .min_w_0()
            .px(px(10.))
            .flex()
            .flex_col()
            .min_h(px(if expanded { 44. } else { 32. }))
            .max_h(px(44.))
            .border_t_1()
            .border_color(rgba(colors.border))
            .text_color(rgba(
                crate::conversation_style::ConversationStyle::resolve(skin).secondary,
            ))
            .child(row)
            .when(expanded && !wrapped, |d| {
                let full_reason = reason.clone();
                d.child(
                    div()
                        .flex()
                        .min_h_0()
                        .overflow_hidden()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .id("card-status-details")
                                .debug_selector(|| "card-status-details".into())
                                .tooltip(move |w, c| {
                                    reason_tooltip(&full_reason, w, c)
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
            .children(reason_panel)
    }
}

/// A terminal window owns the disclosure and focus for each card it presents.
pub struct TerminalStrip {
    controls: StripControls,
    pub header_focus: FocusHandle,
    pub header_origin: std::rc::Rc<std::cell::Cell<Point<Pixels>>>,
    host: Vec<HostStatus>,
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
            host: Vec::new(),
            skin,
            locale,
            read_only: false,
            dispatch: std::rc::Rc::new(dispatch),
        }
    }
    pub fn configure(
        &mut self,
        host: Vec<HostStatus>,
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
            let state = host.first().map(|x| x.state);
            let attempt = host.first().and_then(|x| x.revision);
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
            self.controls
                .validate_inspection(&host.iter().map(|h| h.state).collect::<Vec<_>>());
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
            if v.controls.wrapped {
                v.controls.origin = w.mouse_position();
                v.controls.toggle_details(w, c);
            } else {
                v.controls.expanded = true;
            }
            c.notify();
        } else if a == Next::Details {
            v.controls.toggle_details(w, c);
            c.notify();
        } else if v.host.iter().any(|h| h.enabled.contains(&a)) {
            (v.dispatch)(a, w, c);
        }
    }
}
impl Render for TerminalStrip {
    fn render(&mut self, w: &mut Window, c: &mut Context<Self>) -> impl IntoElement {
        let Some(h) = self
            .host
            .iter()
            .find(|h| Some(h.state) == self.controls.inspected)
            .or(self.host.first())
        else {
            return div();
        };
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
            statuses: self.host.iter().map(|s| s.state).collect(),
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
    fn detached_history_action_fits_the_minimum_window() {
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = TerminalStrip::new(
                crate::skin_engine::resolve_builtin_skin(crate::theme_tokens::AppTheme::Dark, 1),
                InterfaceLocale::English,
                true,
                |_, _, _| {},
                cx,
            );
            v.host.push(HostStatus {
                state: ConversationStateView::TerminalSwitchFailed,
                reason: String::new(),
                enabled: vec![Next::FullHistory],
                revision: None,
            });
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(360.), px(240.)));
        visual.update(|w, c| w.draw(c).clear());
        let strip = visual.debug_bounds("card-status-strip").unwrap();
        let more = visual.debug_bounds("card-status-more").unwrap();
        assert!(more.right() <= strip.right(), "{more:?} {strip:?}");
    }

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
