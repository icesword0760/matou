use super::*;
use matou_native_core::sessions::InterfaceLocale;
use matou_native_runtime::protocol::{ConversationAction, RestoreReason, RestoreStatus};

pub(super) fn blocked_copy(
    reason: RestoreReason,
    locale: InterfaceLocale,
) -> (&'static str, &'static str) {
    use RestoreReason::*;
    let t = |zh, en| locale.text(zh, en);
    match reason {
        BaselineMissing => (
            t("无法核实原会话", "Session can't be verified"),
            t(
                "无法核实创建时的设置，草稿已保留",
                "The original settings could not be verified. Your draft is saved.",
            ),
        ),
        IdentityMismatch => (
            t("原会话身份不符", "Session identity differs"),
            t(
                "找到的不是创建时的那个会话，草稿已保留",
                "This is a different session. Your draft is saved.",
            ),
        ),
        RouteChanged => (
            t("账号或服务线路无法核实", "Account or service could not be verified"),
            t(
                "请检查是否仍使用原来的账号和服务地址。草稿已保留。",
                "Check the original account and service address. Your draft is saved.",
            ),
        ),
        PermissionWider => (
            t("权限与创建时不同", "Permissions differ"),
            t(
                "当前权限不能确认比创建时更严格，已暂停恢复，草稿已保留",
                "Permissions may be broader. Restore paused. Your draft is saved.",
            ),
        ),
        PermissionUnreadable => (
            t("权限无法核实", "Permissions can't be verified"),
            t(
                "这个 Agent 读不回权限，已暂停恢复，草稿已保留",
                "This agent can't report permissions. Restore paused. Your draft is saved.",
            ),
        ),
        UserDeclined => (
            t("已暂停恢复", "Restore paused"),
            t(
                "草稿已保留，可随时重试",
                "Your draft is saved. Retry anytime.",
            ),
        ),
        ModelUnreadable => (
            t("模型无法核实", "Model can't be verified"),
            t(
                "无法确认会话模型，草稿已保留",
                "The session model is unknown. Your draft is saved.",
            ),
        ),
        LegacyUnbound => (
            t("旧会话无法续接", "Previous session can't be resumed"),
            t(
                "这张旧终端卡片未保存可恢复的会话记录，草稿已保留。可查看历史记录或在原目录新开会话。",
                "This legacy terminal card has no resumable session ID saved. Your draft is saved. View history or start a new session here.",
            ),
        ),
        SessionMissing => (
            t("原会话记录已不存在", "Original session record not found"),
            t(
                "本机已找不到对应的对话记录文件，无法继续原会话，草稿已保留。可查看历史记录或在原目录新开会话。",
                "The local transcript file for this session is missing, so it can't be resumed. Your draft is saved. View history or start a new session here.",
            ),
        ),
    }
}

fn blocked(reason: RestoreReason, locale: InterfaceLocale) -> (&'static str, &'static str) {
    blocked_copy(reason, locale)
}

pub(super) fn status_copy(
    status: &RestoreStatus,
    locale: InterfaceLocale,
) -> Option<(&'static str, &'static str)> {
    use RestoreStatus::*;
    let t = |zh, en| locale.text(zh, en);
    match status {
        Checking => Some((
            t("正在核验原会话…", "Verifying session…"),
            t(
                "正在连接并核对原会话上下文，你的草稿已自动保留。",
                "Connecting and verifying the original session. Your draft is saved.",
            ),
        )),
        Confirm { .. } => Some((
            t(
                "设置与创建时不同",
                "Settings differ from when this session was created",
            ),
            t(
                "仅对本会话生效 · 创建时 → 现在",
                "This session only · Original → Current",
            ),
        )),
        Blocked(reason) => Some(blocked_copy(*reason, locale)),
        Restored => None,
    }
}

pub(super) fn render_confirm_diffs(
    status: &RestoreStatus,
    colors: SurfaceRolePalette,
    view: &ConversationView,
) -> Option<Div> {
    let RestoreStatus::Confirm {
        model,
        effort,
        permission,
        network_restricted,
        ..
    } = status
    else {
        return None;
    };
    let t = |zh, en| view.strip_locale.text(zh, en);
    let mut rows = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(5.))
        .text_size(px(12.))
        .line_height(px(17.));
    for (label, pair) in [
        (t("模型", "Model"), model),
        (t("推理强度", "Effort"), effort),
    ] {
        if let Some([old, new]) = pair {
            let value = |s: &String| {
                if s.is_empty() {
                    t("未设置", "Unset").to_owned()
                } else {
                    s.replace(['\n', '\r'], " ")
                }
            };
            let before = value(old);
            let after = value(new);
            let detail = format!("{label}\n{before} → {after}");
            let cell = |text| div().min_w_0().flex_1().truncate().child(text);
            rows = rows.child(
                div()
                    .id(SharedString::from(format!("confirm-diff-{label}")))
                    .w_full()
                    .flex()
                    .gap_1()
                    .text_color(rgba(colors.text))
                    .child(div().flex_none().text_color(rgba(colors.muted)).child(label))
                    .child(cell(before))
                    .child("→")
                    .child(cell(after))
                    .tooltip(move |w, cx| {
                        crate::conversation_input::wrapped_tooltip(
                            detail.clone(),
                            px(260.),
                            w,
                            cx,
                        )
                    }),
            );
        }
    }
    let stricter = |label: &str, before: &str, after: &str| {
        let line = match view.strip_locale {
            InterfaceLocale::Chinese => {
                format!("{label} · 创建时 {before} → 现在 {after}（更严格）")
            }
            InterfaceLocale::English => {
                format!("{label} · Original {before} → Now {after} (stricter)")
            }
        };
        div().w_full().text_color(rgba(colors.text)).child(line)
    };
    if let Some([before, after]) = permission {
        let label = |fact| {
            use matou_native_runtime::{conversation::ProviderId, protocol::PermissionFact};
            let provider = match fact {
                PermissionFact::Claude(_) => ProviderId::Claude,
                PermissionFact::Antigravity(_) => ProviderId::Antigravity,
                PermissionFact::Dsh { .. } => ProviderId::Dsh,
                PermissionFact::Codex { sandbox, .. } => {
                    use matou_native_runtime::protocol::SandboxScope;
                    match sandbox {
                        SandboxScope::Workspace {
                            extra_roots: false,
                            temp: true,
                        } => {
                            return t("工作区及临时目录", "Workspace + temp folders").to_owned();
                        }
                        SandboxScope::Workspace {
                            extra_roots: true,
                            temp: true,
                        } => {
                            return t(
                                "工作区、其他目录及临时目录",
                                "Workspace + other and temp folders",
                            )
                            .to_owned();
                        }
                        _ => ProviderId::Codex,
                    }
                }
            };
            crate::conversation_view::composer::permission_labels(
                provider,
                fact,
                view.strip_locale,
            )
            .expect("matching permission provider")
            .0
        };
        if let (Some(a), Some(b)) = (before.planning(), after.planning())
            && a != b
        {
            let mode = |active| if active { t("计划", "Plan") } else { t("普通", "Default") };
            rows = rows.child(div().w_full().text_color(rgba(colors.text)).child(format!(
                "{} · {} → {}",
                t("会话模式", "Session mode"),
                mode(a),
                mode(b)
            )));
            let mut same_mode = *before;
            match &mut same_mode {
                matou_native_runtime::protocol::PermissionFact::Codex { plan, .. }
                | matou_native_runtime::protocol::PermissionFact::Dsh { plan, .. } => *plan = b,
                _ => {}
            }
            if same_mode != *after {
                rows = rows.child(stricter(
                    t("权限", "Permissions"),
                    &label(same_mode),
                    &label(*after),
                ));
            }
        } else {
            rows = rows.child(stricter(
                t("权限", "Permissions"),
                &label(*before),
                &label(*after),
            ));
        }
    }
    if *network_restricted {
        rows = rows.child(stricter(
            t("网络访问", "Network access"),
            t("允许", "Allowed"),
            t("禁止", "Denied"),
        ));
    }
    Some(rows)
}

pub(super) fn decide_confirm(
    v: &mut ConversationView,
    nonce: &str,
    accept: bool,
    cx: &mut Context<ConversationView>,
) {
    if !v.strip_read_only
        && matches!(&v.restore_status, Some(RestoreStatus::Confirm { nonce: n, .. }) if n == nonce)
        && v.send_action.as_ref().is_some_and(|send| {
            send(ConversationAction::DecideRestore {
                nonce: nonce.to_owned(),
                accept,
            })
        })
    {
        v.restore_status = Some(RestoreStatus::Checking);
        cx.notify();
    }
}

pub(super) fn render(
    status: &RestoreStatus,
    colors: SurfaceRolePalette,
    view: &ConversationView,
    cx: &mut Context<ConversationView>,
) -> Div {
    use RestoreStatus::*;
    let t = |zh, en| view.strip_locale.text(zh, en);
    let (title, detail) = match status {
        Checking => (t("正在核验原会话…", "Verifying session…"), ""),
        Confirm { .. } => (
            t(
                "设置与创建时不同",
                "Settings differ from when this session was created",
            ),
            t(
                "仅对本会话生效 · 创建时 → 现在",
                "This session only · Original → Current",
            ),
        ),
        Blocked(reason) => blocked(*reason, view.strip_locale),
        Restored => return div(),
    };
    let mut panel = div()
        .debug_selector(|| "restore-panel".into())
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .flex_none()
        .gap_1()
        .px_3()
        .py_2()
        .border_t_1()
        .border_color(rgba(colors.border))
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(rgba(colors.muted))
        .child(
            div()
                .text_color(rgba(colors.text))
                .font_weight(FontWeight::MEDIUM)
                .child(title),
        )
        .when(!detail.is_empty(), |d| d.child(detail));
    let mut actions = div().flex().flex_wrap().gap_2().items_center();
    let button = |id: &'static str, label: &'static str| {
        div()
            .id(id)
            .debug_selector(move || id.into())
            .cursor_pointer()
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgba(colors.border))
            .text_color(rgba(colors.text))
            .hover(|d| d.bg(rgba(colors.border)))
            .child(label)
    };
    if let Confirm {
        nonce,
        model,
        effort,
        permission,
        network_restricted,
    } = status
    {
        for (label, pair) in [
            (t("模型", "Model"), model),
            (t("推理强度", "Effort"), effort),
        ] {
            if let Some([old, new]) = pair {
                let value = |s: &String| {
                    if s.is_empty() {
                        t("未设置", "Unset").to_owned()
                    } else {
                        s.replace(['\n', '\r'], " ")
                    }
                };
                let before = value(old);
                let after = value(new);
                let detail = format!("{label}\n{before} → {after}");
                let cell = |text| div().min_w_0().flex_1().truncate().child(text);
                panel = panel.child(
                    div()
                        .id(SharedString::from(label))
                        .w_full()
                        .flex()
                        .gap_1()
                        .text_color(rgba(colors.text))
                        .child(div().flex_none().child(label))
                        .child(cell(before))
                        .child("→")
                        .child(cell(after))
                        .tooltip(move |w, cx| {
                            crate::conversation_input::wrapped_tooltip(
                                detail.clone(),
                                px(260.),
                                w,
                                cx,
                            )
                        }),
                );
            }
        }
        let stricter = |label: &str, before: &str, after: &str| {
            let line = match view.strip_locale {
                InterfaceLocale::Chinese => {
                    format!("{label} · 创建时 {before} → 现在 {after}（更严格）")
                }
                InterfaceLocale::English => {
                    format!("{label} · Original {before} → Now {after} (stricter)")
                }
            };
            div().w_full().text_color(rgba(colors.text)).child(line)
        };
        if let Some([before, after]) = permission {
            let label = |fact| {
                use matou_native_runtime::{conversation::ProviderId, protocol::PermissionFact};
                let provider = match fact {
                    PermissionFact::Claude(_) => ProviderId::Claude,
                    PermissionFact::Antigravity(_) => ProviderId::Antigravity,
                    PermissionFact::Dsh { .. } => ProviderId::Dsh,
                    PermissionFact::Codex { sandbox, .. } => {
                        use matou_native_runtime::protocol::SandboxScope;
                        match sandbox {
                            SandboxScope::Workspace {
                                extra_roots: false,
                                temp: true,
                            } => {
                                return t("工作区及临时目录", "Workspace + temp folders").to_owned();
                            }
                            SandboxScope::Workspace {
                                extra_roots: true,
                                temp: true,
                            } => {
                                return t(
                                    "工作区、其他目录及临时目录",
                                    "Workspace + other and temp folders",
                                )
                                .to_owned();
                            }
                            _ => ProviderId::Codex,
                        }
                    }
                };
                crate::conversation_view::composer::permission_labels(
                    provider,
                    fact,
                    view.strip_locale,
                )
                .expect("matching permission provider")
                .0
            };
            if let (Some(a), Some(b)) = (before.planning(), after.planning()) && a != b {
                let mode = |active| if active { t("计划", "Plan") } else { t("普通", "Default") };
                panel = panel.child(div().w_full().text_color(rgba(colors.text)).child(
                    format!("{} · {} → {}", t("会话模式", "Session mode"), mode(a), mode(b))
                ));
                let mut same_mode = *before;
                match &mut same_mode {
                    matou_native_runtime::protocol::PermissionFact::Codex { plan, .. }
                    | matou_native_runtime::protocol::PermissionFact::Dsh { plan, .. } => *plan = b,
                    _ => {}
                }
                if same_mode != *after {
                    panel = panel.child(stricter(t("权限", "Permissions"), &label(same_mode), &label(*after)));
                }
            } else {
                panel = panel.child(stricter(t("权限", "Permissions"), &label(*before), &label(*after)));
            }
        }
        if *network_restricted {
            panel = panel.child(stricter(
                t("网络访问", "Network access"),
                t("允许", "Allowed"),
                t("禁止", "Denied"),
            ));
        }
        if !view.strip_read_only && view.send_action.is_some() {
            for (id, label, accept) in [
                (
                    "restore-continue",
                    t("使用新设置继续", "Continue with new settings"),
                    true,
                ),
                ("restore-pause", t("暂不恢复", "Not now"), false),
            ] {
                let nonce = nonce.clone();
                actions =
                    actions.child(button(id, label).on_click(cx.listener(move |v, _, _, cx| {
                        if !v.strip_read_only
                            && matches!(&v.restore_status,Some(Confirm{nonce:n,..}) if *n==nonce)
                            && v.send_action.as_ref().is_some_and(|send| {
                                send(ConversationAction::DecideRestore {
                                    nonce: nonce.clone(),
                                    accept,
                                })
                            })
                        {
                            v.restore_status = Some(Checking);
                            cx.notify();
                        }
                    })));
            }
        }
    }
    if let Blocked(reason) = status {
        if !reason.is_unrecoverable() && available(Next::RetryRecovery, view) {
            actions = actions.child(button("restore-retry", t("重试", "Retry")).on_click(
                cx.listener(|v, _, w, c| {
                    act(Next::RetryRecovery, v, w, c);
                    if v.retrying {
                        v.restore_status = Some(Checking);
                    }
                }),
            ));
        }
        if available(Next::History, view) {
            actions = actions.child(
                button("restore-history", t("查看历史", "View history"))
                    .on_click(cx.listener(|v, _, w, c| act(Next::History, v, w, c))),
            );
        }
    }
    panel.when(!matches!(status, Checking), |p| p.child(actions))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
    use matou_native_runtime::{conversation::EngineState, protocol::ConversationUpdate};
    use std::sync::{Arc, Mutex};
    #[::core::prelude::v1::test]
    fn restore_choices_and_blocked_actions_fit_narrow_cards() {
        let mut app = TestAppContext::single();
        let sent = Arc::new(Mutex::new(vec![]));
        let host = app.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            let record = sent.clone();
            view.send_action = Some(Arc::new(move |action| {
                if let ConversationAction::DecideRestore { nonce, accept } = action {
                    record.lock().unwrap().push((nonce, accept));
                }
                true
            }));
            view.retry = Some(Arc::new(|| true));
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(300.), px(440.)));
        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            for accept in [true, false] {
                host.update(&mut app, |v, _, cx| {
                    v.strip_locale = locale;
                    v.handle_runtime_update(
                        ConversationUpdate::Restore(RestoreStatus::Checking),
                        cx,
                    );
                    assert_eq!(v.engine, EngineState::Recovering);
                    v.handle_runtime_update(
                        ConversationUpdate::Restore(RestoreStatus::Confirm {
                            nonce: "verified".into(),
                            model: accept.then(|| ["model A".into(), "model B".into()]),
                            effort: accept.then(|| ["low".into(), "high".into()]),
                            permission: Some({
                                use matou_native_runtime::protocol::{
                                    ClaudeMode, PermissionFact::Claude,
                                };
                                [Claude(ClaudeMode::AcceptEdits), Claude(ClaudeMode::Plan)]
                            }),
                            network_restricted: false,
                        }),
                        cx,
                    );
                })
                .unwrap();
                visual.update(|w, c| w.draw(c).clear());
                let panel = visual.debug_bounds("restore-panel").unwrap();
                let yes = visual.debug_bounds("restore-continue").unwrap();
                let no = visual.debug_bounds("restore-pause").unwrap();
                for b in [yes, no] {
                    assert!(
                        b.left() >= panel.left()
                            && b.right() <= panel.right()
                            && b.bottom() <= panel.bottom()
                            && b.top() >= panel.top()
                    );
                }
                assert!(yes.right() <= no.left() || yes.bottom() <= no.top());
                visual.simulate_click(if accept { yes } else { no }.center(), Modifiers::none());
                assert_eq!(
                    sent.lock().unwrap().pop(),
                    Some(("verified".into(), accept))
                );
            }
            for reason in [
                RestoreReason::IdentityMismatch,
                RestoreReason::BaselineMissing,
                RestoreReason::PermissionUnreadable,
                RestoreReason::PermissionWider,
                RestoreReason::RouteChanged,
                RestoreReason::UserDeclined,
            ] {
                host.update(&mut app, |v, _, cx| {
                    v.handle_runtime_update(
                        ConversationUpdate::Restore(RestoreStatus::Blocked(reason)),
                        cx,
                    )
                })
                .unwrap();
                visual.update(|w, c| w.draw(c).clear());
                let retry = visual.debug_bounds("restore-retry").unwrap();
                let history = visual.debug_bounds("restore-history").unwrap();
                assert!(history.right() <= px(300.) && retry.right() <= history.left());
            }
            host.update(&mut app, |v, _, cx| {
                v.handle_runtime_update(ConversationUpdate::Restore(RestoreStatus::Restored), cx);
                v.set_engine(
                    EngineState::Ready {
                        idle: true,
                        root_running: false,
                        waiting: false,
                        background_tasks: 0,
                    },
                    cx,
                );
                assert!(v.restore_status.is_none() && v.state_surface.is_none());
            })
            .unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn unrecoverable_restore_reasons_hide_retry_and_preserve_blocked_on_detail_error() {
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut view = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            view.retry = Some(Arc::new(|| true));
            view.launchpad_action = Some(std::rc::Rc::new(|_, _| {}));
            view
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.simulate_resize(size(px(360.), px(440.)));

        for reason in [RestoreReason::LegacyUnbound, RestoreReason::SessionMissing] {
            host.update(&mut app, |v, _, cx| {
                v.strip_locale = InterfaceLocale::Chinese;
                v.handle_runtime_update(
                    ConversationUpdate::Restore(RestoreStatus::Blocked(reason)),
                    cx,
                );
                // Follow-up CONVERSATION_RESTORE_FAILED must store detail without clearing Blocked(reason).
                v.handle_runtime_update(
                    ConversationUpdate::Error {
                        code: "CONVERSATION_RESTORE_FAILED".into(),
                        message: "No conversation found with session ID: 20be8754".into(),
                    },
                    cx,
                );
                assert_eq!(v.restore_status, Some(RestoreStatus::Blocked(reason)));
                assert_eq!(
                    v.last_error_detail.as_deref(),
                    Some("No conversation found with session ID: 20be8754")
                );
            })
            .unwrap();
            visual.update(|w, c| w.draw(c).clear());
            assert!(
                visual.debug_bounds("restore-retry").is_none(),
                "unrecoverable reason {reason:?} must never show a doomed Retry button"
            );
            assert!(
                visual.debug_bounds("restore-history").is_some(),
                "unrecoverable reason {reason:?} must promote View History"
            );
            assert!(
                visual.debug_bounds("card-status-fresh-same-dir").is_some(),
                "unrecoverable reason {reason:?} must expose New Session Here"
            );
        }
    }
}
