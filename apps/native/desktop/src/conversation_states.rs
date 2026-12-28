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
                view.last_error_detail = None;
            }
        }
        Recheck | Continue | RetryLaunch | RemoveFailed | RetryProvider | FreshCli => {
            if let Some(send) = &view.strip_commands {
                send(next, window, cx);
            }
        }
        PathHelp | Details => {
            view.strip.expanded = !view.strip.expanded;
        }
        FullHistory | Records | CloseNotice | RetrySurface => return,
    }
    cx.notify();
}

#[derive(Clone, Copy)]
enum Tone {
    Loading,
    Warning,
    Error,
}

fn tone_for(state: ConversationStateView, view: &ConversationView) -> Tone {
    use ConversationStateView::*;
    if state == RestoreUnverified
        && let Some(status) = &view.restore_status
    {
        return match status {
            matou_native_runtime::protocol::RestoreStatus::Checking => Tone::Loading,
            matou_native_runtime::protocol::RestoreStatus::Confirm { .. } => Tone::Warning,
            matou_native_runtime::protocol::RestoreStatus::Blocked(reason)
                if reason.is_unrecoverable() =>
            {
                Tone::Warning
            }
            matou_native_runtime::protocol::RestoreStatus::Blocked(_) => Tone::Error,
            matou_native_runtime::protocol::RestoreStatus::Restored => Tone::Loading,
        };
    }
    match state {
        LoadingHistory | ProviderRestoring | Switching => Tone::Loading,
        TasksStopped
        | MissingHistory
        | CorruptHistory
        | EgressPaused
        | UnsupportedTarget
        | StopUnconfirmed
        | SwitchStopUnconfirmed
        | ProviderFailed
        | BackfillFailed => Tone::Warning,
        TerminalSwitchFailed
        | TerminalRecoveryFailed
        | PathUnavailable
        | NetworkInterrupted
        | RecoveryFailed
        | RestoreUnverified
        | SwitchRecoveryFailed
        | LaunchFailed => Tone::Error,
    }
}

fn can_start_fresh_in_same_dir(state: ConversationStateView, view: &ConversationView) -> bool {
    if view.launchpad_action.is_none() || view.strip_read_only {
        return false;
    }
    if state == ConversationStateView::RestoreUnverified
        && matches!(
            view.restore_status,
            Some(matou_native_runtime::protocol::RestoreStatus::Confirm { .. })
        )
    {
        return false;
    }
    matches!(
        state,
        ConversationStateView::RecoveryFailed
            | ConversationStateView::RestoreUnverified
            | ConversationStateView::NetworkInterrupted
            | ConversationStateView::SwitchRecoveryFailed
            | ConversationStateView::LaunchFailed
            | ConversationStateView::LoadingHistory
    )
}

fn resolve_copy_and_detail(
    state: ConversationStateView,
    view: &ConversationView,
) -> (String, String, String, Vec<Next>) {
    let locale = view.strip_locale;
    if state == ConversationStateView::RestoreUnverified
        && let Some(status) = &view.restore_status
        && let Some((title, desc)) = restore::status_copy(status, locale)
    {
        let detail = view
            .last_error_detail
            .clone()
            .unwrap_or_else(|| desc.to_owned());
        let actions: Vec<Next> = match status {
            matou_native_runtime::protocol::RestoreStatus::Blocked(reason)
                if reason.is_unrecoverable() =>
            {
                [Next::History]
                    .into_iter()
                    .filter(|a| available(*a, view))
                    .collect()
            }
            matou_native_runtime::protocol::RestoreStatus::Blocked(_) => {
                [Next::RetryRecovery, Next::History]
                    .into_iter()
                    .filter(|a| available(*a, view))
                    .collect()
            }
            _ => Vec::new(),
        };
        return (title.to_owned(), desc.to_owned(), detail, actions);
    }
    let copy = state.copy(locale);
    let fresh_launch_failure = state == ConversationStateView::RecoveryFailed
        && !view.has_history_binding()
        && view.timeline.items().is_empty()
        && view.restore_status.is_none();
    let default_title = if fresh_launch_failure {
        locale.text("会话启动失败", "Session failed to start")
    } else {
        copy.title
    };
    let default_reason = if fresh_launch_failure {
        locale.text(
            "未能启动该助手，请检查配置或重试。",
            "Could not start this agent. Check settings or retry.",
        )
    } else {
        copy.reason
    };
    let host_reason = view
        .host_statuses
        .iter()
        .find(|s| s.state == state && !s.reason.is_empty())
        .map(|s| s.reason.replace(['\n', '\r'], " "));
    let desc = if state == ConversationStateView::RestoreUnverified {
        default_reason.to_owned()
    } else {
        host_reason.clone().unwrap_or_else(|| default_reason.to_owned())
    };
    let detail = view
        .last_error_detail
        .clone()
        .or(host_reason)
        .unwrap_or_else(|| default_reason.to_owned());
    let actions: Vec<Next> = copy
        .actions
        .iter()
        .copied()
        .filter(|a| available(*a, view))
        .collect();
    (default_title.to_owned(), desc, detail, actions)
}

fn cwd_short_label(view: &ConversationView) -> Option<String> {
    let raw = view.agent_directory.as_deref().filter(|s| !s.is_empty())?;
    let path = std::path::Path::new(raw);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(raw);
    (!name.is_empty()).then(|| name.to_owned())
}

fn tone_colors(tone: Tone, dark: bool) -> (u32, u32) {
    match (tone, dark) {
        (Tone::Error, false) => (0xc83e2fff, 0xd8524124),
        (Tone::Error, true) => (0xef6c5cff, 0xef6c5c26),
        (Tone::Loading, false) => (0x2b6be0ff, 0x3478f620),
        (Tone::Loading, true) => (0x5b9de9ff, 0x5b9de924),
        (Tone::Warning, false) => (0xb86e06ff, 0xf59e0b24),
        (Tone::Warning, true) => (0xf59e0bff, 0xf59e0b24),
    }
}

fn tone_badge_glyph(tone: Tone) -> &'static str {
    match tone {
        Tone::Error => "!",
        Tone::Loading => "↻",
        Tone::Warning => "▲",
    }
}

fn primary_action_btn(
    id: &'static str,
    selector: &'static str,
    label: String,
    primary_bg: u32,
    primary_fg: u32,
    compact: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .debug_selector(move || selector.into())
        .cursor_pointer()
        .rounded(px(if compact { 7. } else { 8. }))
        .px(px(if compact { 9. } else { 10. }))
        .py(px(if compact { 4. } else { 5. }))
        .bg(rgba(primary_bg))
        .text_color(rgba(primary_fg))
        .text_size(px(if compact { 12. } else { 12.5 }))
        .font_weight(FontWeight::SEMIBOLD)
        .whitespace_nowrap()
        .hover(|d| d.opacity(0.9))
        .child(label)
}

fn secondary_action_btn(
    id: &'static str,
    selector: Option<&'static str>,
    label: String,
    surface: u32,
    border: u32,
    text: u32,
    compact: bool,
) -> Stateful<Div> {
    let mut el = div()
        .id(id)
        .cursor_pointer()
        .rounded(px(if compact { 7. } else { 8. }))
        .px(px(if compact { 9. } else { 10. }))
        .py(px(if compact { 4. } else { 5. }))
        .bg(rgba(surface))
        .border_1()
        .border_color(rgba(border))
        .text_color(rgba(text))
        .text_size(px(if compact { 12. } else { 12.5 }))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .hover(|d| d.opacity(0.86))
        .child(label);
    if let Some(sel) = selector {
        el = el.debug_selector(move || sel.into());
    }
    el
}

/// Scheme 1 (Empty Card): Centered recovery card inside the main timeline area.
/// Eliminates the blank-body + corner-strip mismatch and keeps all details inline.
pub(super) fn render_centered(
    state: ConversationStateView,
    colors: SurfaceRolePalette,
    view: &ConversationView,
    _window: &Window,
    cx: &mut Context<ConversationView>,
) -> Stateful<Div> {
    let locale = view.strip_locale;
    let dark = view.skin.settings_is_dark();
    let style = crate::conversation_style::ConversationStyle::resolve(&view.skin);
    let tone = tone_for(state, view);
    let (accent, accent_soft) = tone_colors(tone, dark);
    let card_bg = if dark { 0x1d1f25ff } else { style.input_bg };
    let soft_bg = if dark { 0xffffff0f } else { 0x7c5c4414 };
    let border = colors.border;
    let primary_bg = if dark { 0x4f8fe8ff } else { style.text };
    let primary_fg = if dark { 0xffffffff } else { style.background };
    let (title, desc, detail, actions) = resolve_copy_and_detail(state, view);
    let is_confirm_status = state == ConversationStateView::RestoreUnverified
        && matches!(
            view.restore_status,
            Some(matou_native_runtime::protocol::RestoreStatus::Confirm { .. })
        );
    let is_restore_panel =
        state == ConversationStateView::RestoreUnverified && view.restore_status.is_some();

    let mut card = div()
        .id(("recovery-center-card", cx.entity_id()))
        .debug_selector(move || {
            if is_restore_panel {
                "restore-panel".into()
            } else {
                "card-status-strip".into()
            }
        })
        .occlude()
        .flex_none()
        .w_full()
        .max_w(px(410.))
        .min_w_0()
        .rounded(px(14.))
        .bg(rgba(card_bg))
        .border_1()
        .border_color(rgba(border))
        .shadow_md()
        .p(px(14.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .child(
            div()
                .w_full()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .child(
                    div()
                        .size(px(24.))
                        .flex_none()
                        .rounded(px(7.))
                        .bg(rgba(accent_soft))
                        .text_color(rgba(accent))
                        .text_size(px(12.5))
                        .font_weight(FontWeight::BOLD)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(tone_badge_glyph(tone)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(14.))
                        .line_height(px(19.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(colors.text))
                        .whitespace_normal()
                        .child(title),
                ),
        )
        .child(
            div()
                .w_full()
                .flex_none()
                .text_size(px(12.))
                .line_height(px(17.))
                .text_color(rgba(colors.muted))
                .whitespace_normal()
                .child(desc),
        );

    if is_confirm_status
        && let Some(status) = &view.restore_status
        && let Some(diff_rows) = restore::render_confirm_diffs(status, colors, view)
    {
        card = card.child(
            div()
                .w_full()
                .rounded(px(9.))
                .bg(rgba(soft_bg))
                .border_1()
                .border_color(rgba(border))
                .px(px(11.))
                .py(px(9.))
                .child(diff_rows),
        );
    }

    if view.strip.expanded {
        let mut detail_text = detail;
        if let Some(cwd) = view.agent_directory.as_deref().filter(|s| !s.is_empty()) {
            detail_text = format!("{detail_text}\ncwd={cwd}");
        }
        card = card.child(
            div()
                .id(("card-status-details", cx.entity_id()))
                .debug_selector(|| "card-status-details".into())
                .w_full()
                .max_h(px(96.))
                .overflow_y_scroll()
                .rounded(px(8.))
                .bg(rgba(soft_bg))
                .border_1()
                .border_color(rgba(border))
                .px(px(10.))
                .py(px(8.))
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(rgba(colors.muted))
                .whitespace_normal()
                .child(detail_text),
        );
    }

    let mut action_row = div()
        .w_full()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.));
    let mut has_any_action = false;
    if is_confirm_status
        && let Some(matou_native_runtime::protocol::RestoreStatus::Confirm { nonce, .. }) =
            &view.restore_status
        && !view.strip_read_only
        && view.send_action.is_some()
    {
        has_any_action = true;
        let accept_nonce = nonce.clone();
        let pause_nonce = nonce.clone();
        action_row = action_row
            .child(
                primary_action_btn(
                    "restore-continue",
                    "restore-continue",
                    locale
                        .text("使用新设置继续", "Continue with new settings")
                        .to_owned(),
                    primary_bg,
                    primary_fg,
                    false,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    restore::decide_confirm(v, &accept_nonce, true, cx);
                })),
            )
            .child(
                secondary_action_btn(
                    "restore-pause",
                    Some("restore-pause"),
                    locale.text("暂不恢复", "Not now").to_owned(),
                    soft_bg,
                    border,
                    colors.text,
                    false,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    restore::decide_confirm(v, &pause_nonce, false, cx);
                })),
            );
    } else {
        for (idx, action) in actions.iter().copied().enumerate() {
            has_any_action = true;
            if idx == 0 {
                let sel = if is_restore_panel && action == Next::RetryRecovery {
                    "restore-retry"
                } else if is_restore_panel && action == Next::History {
                    "restore-history"
                } else {
                    "card-status-primary"
                };
                let label = if is_restore_panel && action == Next::RetryRecovery {
                    locale.text("重试", "Retry").to_owned()
                } else {
                    action.label(locale).to_owned()
                };
                action_row = action_row.child(
                    primary_action_btn(
                        "card-status-primary",
                        sel,
                        label,
                        primary_bg,
                        primary_fg,
                        false,
                    )
                    .on_click(cx.listener(move |v, _, w, c| {
                        act(action, v, w, c);
                        if is_restore_panel && action == Next::RetryRecovery && v.retrying {
                            v.restore_status =
                                Some(matou_native_runtime::protocol::RestoreStatus::Checking);
                        }
                    })),
                );
            } else {
                let sel = if is_restore_panel && action == Next::History {
                    Some("restore-history")
                } else {
                    None
                };
                action_row = action_row.child(
                    secondary_action_btn(
                        if action.is_history() {
                            "card-status-history"
                        } else {
                            "card-status-secondary"
                        },
                        sel,
                        action.label(locale).to_owned(),
                        soft_bg,
                        border,
                        colors.text,
                        false,
                    )
                    .on_click(cx.listener(move |v, _, w, c| act(action, v, w, c))),
                );
            }
        }
        if can_start_fresh_in_same_dir(state, view) {
            let fresh_as_primary = !has_any_action;
            has_any_action = true;
            let fresh_btn = if fresh_as_primary {
                primary_action_btn(
                    "card-status-fresh-same-dir",
                    "card-status-fresh-same-dir",
                    locale.text("原目录新开会话", "New session here").to_owned(),
                    primary_bg,
                    primary_fg,
                    false,
                )
            } else {
                secondary_action_btn(
                    "card-status-fresh-same-dir",
                    Some("card-status-fresh-same-dir"),
                    locale.text("原目录新开会话", "New session here").to_owned(),
                    soft_bg,
                    border,
                    colors.text,
                    false,
                )
            };
            action_row = action_row.child(fresh_btn.on_click(cx.listener(|v, _, _, cx| {
                if let Some(cb) = v.launchpad_action.clone() {
                    cb(
                        crate::conversation_view::launchpad::LaunchpadAction::StartFreshInSameDir,
                        cx,
                    );
                }
            })));
        }
    }
    if has_any_action {
        card = card.child(action_row);
    }

    let cwd_hint = cwd_short_label(view).map(|name| {
        format!(
            "{}{name}",
            locale.text("原目录：", "Directory: ")
        )
    });
    card = card.child(
        div()
            .w_full()
            .flex_none()
            .pt(px(6.))
            .border_t_1()
            .border_color(rgba(border))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .text_size(px(11.5))
            .line_height(px(16.))
            .text_color(rgba(colors.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .children(cwd_hint),
            )
            .child(
                div()
                    .id(("card-status-details-toggle", cx.entity_id()))
                    .debug_selector(|| "card-status-details-toggle".into())
                    .flex_none()
                    .cursor_pointer()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .hover(|d| d.bg(rgba(soft_bg)))
                    .child(if view.strip.expanded {
                        locale.text("收起技术详情", "Hide details")
                    } else {
                        locale.text("技术详情 ▾", "Details ▾")
                    })
                    .on_click(cx.listener(|v, _, w, c| act(Next::Details, v, w, c))),
            ),
    );

    div()
        .id(("recovery-center-stage", cx.entity_id()))
        .absolute()
        .inset_0()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px(px(14.))
        .py(px(12.))
        .child(card)
}

/// Scheme 1 (Non-Empty Card): Clean in-card rounded strip directly above the composer.
/// Keeps conversation history unobstructed above and never pops menus outside the card.
pub(super) fn render_inline(
    state: ConversationStateView,
    colors: SurfaceRolePalette,
    view: &ConversationView,
    _window: &Window,
    cx: &mut Context<ConversationView>,
) -> Stateful<Div> {
    let locale = view.strip_locale;
    let dark = view.skin.settings_is_dark();
    let style = crate::conversation_style::ConversationStyle::resolve(&view.skin);
    let tone = tone_for(state, view);
    let (accent, _) = tone_colors(tone, dark);
    let card_bg = if dark { 0x1d1f25ff } else { style.input_bg };
    let soft_bg = if dark { 0xffffff0f } else { 0x7c5c4414 };
    let border = colors.border;
    let primary_bg = if dark { 0x4f8fe8ff } else { style.text };
    let primary_fg = if dark { 0xffffffff } else { style.background };
    let (title, desc, detail, actions) = resolve_copy_and_detail(state, view);
    let is_confirm_status = state == ConversationStateView::RestoreUnverified
        && matches!(
            view.restore_status,
            Some(matou_native_runtime::protocol::RestoreStatus::Confirm { .. })
        );
    let is_restore_panel =
        state == ConversationStateView::RestoreUnverified && view.restore_status.is_some();

    let mut right_actions = div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(5.));
    if is_confirm_status
        && let Some(matou_native_runtime::protocol::RestoreStatus::Confirm { nonce, .. }) =
            &view.restore_status
        && !view.strip_read_only
        && view.send_action.is_some()
    {
        let accept_nonce = nonce.clone();
        let pause_nonce = nonce.clone();
        right_actions = right_actions
            .child(
                primary_action_btn(
                    "restore-continue",
                    "restore-continue",
                    locale
                        .text("使用新设置继续", "Continue with new settings")
                        .to_owned(),
                    primary_bg,
                    primary_fg,
                    true,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    restore::decide_confirm(v, &accept_nonce, true, cx);
                })),
            )
            .child(
                secondary_action_btn(
                    "restore-pause",
                    Some("restore-pause"),
                    locale.text("暂不恢复", "Not now").to_owned(),
                    soft_bg,
                    border,
                    colors.text,
                    true,
                )
                .on_click(cx.listener(move |v, _, _, cx| {
                    restore::decide_confirm(v, &pause_nonce, false, cx);
                })),
            );
    } else {
        if let Some(&primary) = actions.first() {
            let sel = if is_restore_panel && primary == Next::RetryRecovery {
                "restore-retry"
            } else if is_restore_panel && primary == Next::History {
                "restore-history"
            } else {
                "card-status-primary"
            };
            right_actions = right_actions.child(
                primary_action_btn(
                    "card-status-primary",
                    sel,
                    primary.label(locale).to_owned(),
                    primary_bg,
                    primary_fg,
                    true,
                )
                .on_click(cx.listener(move |v, _, w, c| {
                    act(primary, v, w, c);
                    if is_restore_panel && primary == Next::RetryRecovery && v.retrying {
                        v.restore_status =
                            Some(matou_native_runtime::protocol::RestoreStatus::Checking);
                    }
                })),
            );
        }
        if can_start_fresh_in_same_dir(state, view) {
            let fresh_btn = if actions.is_empty() {
                primary_action_btn(
                    "card-status-fresh-same-dir",
                    "card-status-fresh-same-dir",
                    locale.text("原目录新开", "New here").to_owned(),
                    primary_bg,
                    primary_fg,
                    true,
                )
            } else {
                secondary_action_btn(
                    "card-status-fresh-same-dir",
                    Some("card-status-fresh-same-dir"),
                    locale.text("原目录新开", "New here").to_owned(),
                    soft_bg,
                    border,
                    colors.text,
                    true,
                )
            };
            right_actions = right_actions.child(fresh_btn.on_click(cx.listener(|v, _, _, cx| {
                if let Some(cb) = v.launchpad_action.clone() {
                    cb(
                        crate::conversation_view::launchpad::LaunchpadAction::StartFreshInSameDir,
                        cx,
                    );
                }
            })));
        } else if let Some(&secondary) = actions.get(1) {
            let sel = if is_restore_panel && secondary == Next::History {
                Some("restore-history")
            } else {
                None
            };
            right_actions = right_actions.child(
                secondary_action_btn(
                    "card-status-secondary",
                    sel,
                    secondary.label(locale).to_owned(),
                    soft_bg,
                    border,
                    colors.text,
                    true,
                )
                .on_click(cx.listener(move |v, _, w, c| act(secondary, v, w, c))),
            );
        }
        right_actions = right_actions.child(
            div()
                .id(("card-status-details-toggle", cx.entity_id()))
                .debug_selector(|| "card-status-details-toggle".into())
                .cursor_pointer()
                .px(px(6.))
                .py(px(3.))
                .rounded(px(6.))
                .text_size(px(12.))
                .text_color(rgba(colors.muted))
                .hover(|d| d.bg(rgba(soft_bg)).text_color(rgba(colors.text)))
                .child(if view.strip.expanded {
                    locale.text("收起", "Hide")
                } else {
                    locale.text("详情", "Details")
                })
                .on_click(cx.listener(|v, _, w, c| act(Next::Details, v, w, c))),
        );
    }

    let mut strip = div()
        .id(("card-status-strip", cx.entity_id()))
        .debug_selector(move || {
            if is_restore_panel {
                "restore-panel".into()
            } else {
                "card-status-strip".into()
            }
        })
        .flex_none()
        .min_w_0()
        .mx(px(12.))
        .mb(px(8.))
        .px(px(11.))
        .py(px(8.))
        .rounded(px(10.))
        .bg(rgba(card_bg))
        .border_1()
        .border_color(rgba(border))
        .flex()
        .flex_col()
        .gap(px(7.))
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap_x(px(8.))
                .gap_y(px(6.))
                .min_w_0()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .flex_1()
                        .min_w_0()
                        .child(div().size(px(7.)).flex_none().rounded_full().bg(rgba(accent)))
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgba(colors.text))
                                .whitespace_nowrap()
                                .child(title),
                        )
                        .child(
                            div()
                                .id(("card-status-summary", cx.entity_id()))
                                .debug_selector(|| "card-status-summary".into())
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(12.))
                                .text_color(rgba(colors.muted))
                                .child(desc),
                        ),
                )
                .child(right_actions),
        );

    if is_confirm_status
        && let Some(status) = &view.restore_status
        && let Some(diff_rows) = restore::render_confirm_diffs(status, colors, view)
    {
        strip = strip.child(
            div()
                .w_full()
                .rounded(px(8.))
                .bg(rgba(soft_bg))
                .border_1()
                .border_color(rgba(border))
                .px(px(10.))
                .py(px(7.))
                .child(diff_rows),
        );
    }

    if view.strip.expanded {
        strip = strip.child(
            div()
                .id(("card-status-details", cx.entity_id()))
                .debug_selector(|| "card-status-details".into())
                .w_full()
                .rounded(px(8.))
                .bg(rgba(soft_bg))
                .border_1()
                .border_color(rgba(border))
                .px(px(10.))
                .py(px(7.))
                .text_size(px(11.5))
                .line_height(px(17.))
                .text_color(rgba(colors.muted))
                .whitespace_normal()
                .child(detail),
        );
    }

    strip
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
                let toggle = visual.debug_bounds("card-status-details-toggle").unwrap();
                assert!(
                    primary.left() >= strip.left()
                        && primary.right() <= strip.right()
                        && toggle.right() <= strip.right()
                        && primary.top() >= strip.top()
                        && toggle.bottom() <= strip.bottom(),
                    "{width}: primary={primary:?} toggle={toggle:?} strip={strip:?}"
                );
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
            v.last_error_detail = Some("Google OAuth login unconfirmed".into());
            v.retry = Some(std::sync::Arc::new(|| true));
            v.strip_locale = InterfaceLocale::English;
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(485.), px(420.)));
        visual.update(|w, c| w.draw(c).clear());
        let strip = visual.debug_bounds("card-status-strip").unwrap();
        assert!(strip.size.width <= px(453.), "centered card fits inside card: {strip:?}");
        assert!(visual.debug_bounds("card-status-details").is_none());
        let toggle = visual.debug_bounds("card-status-details-toggle").unwrap().center();
        visual.simulate_click(toggle, Modifiers::none());
        visual.update(|w, c| w.draw(c).clear());
        let details = visual.debug_bounds("card-status-details").unwrap();
        let expanded_strip = visual.debug_bounds("card-status-strip").unwrap();
        assert!(
            details.left() >= expanded_strip.left() && details.right() <= expanded_strip.right(),
            "details stay strictly inside the card without overflowing: details={details:?} strip={expanded_strip:?}"
        );
        let toggle = visual.debug_bounds("card-status-details-toggle").unwrap().center();
        visual.simulate_click(toggle, Modifiers::none());
        host.update(&mut app, |v, _, _| {
            assert!(!v.strip.expanded, "second click should collapse details");
        })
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
                let toggle = visual.debug_bounds("card-status-details-toggle").unwrap();
                assert!(primary.right() <= strip.right() && toggle.right() <= strip.right());
                assert!(
                    toggle.bottom() <= strip.bottom(),
                    "locale={locale:?} width={width} toggle={toggle:?} strip={strip:?}"
                );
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
