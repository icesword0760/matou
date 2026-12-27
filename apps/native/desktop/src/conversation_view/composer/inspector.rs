//! The card's provider, usage readback and project settings in a compact drawer.
use super::*;
use crate::{conversation_input::Usage, conversation_view::AgentCardAction};
use gpui_component::{Disableable, Sizable, button::{Button, ButtonVariants}};

type Inventory = Option<Option<Vec<matou_native_runtime::protocol::McpServer>>>;

/// A return route belongs to the exact details drawer that initiated it.
/// Request IDs may change while an MCP request is cancelled; drawer identity may not.
#[derive(Clone)]
pub(super) struct DetailsReturnSnapshot {
    pub origin: (String, u64, u64),
    pub activity_filter: activity::Filter,
    pub inventory: Inventory,
}

#[derive(Default)]
pub(super) struct Details {
    pub reading: Option<u64>,
    pub inventory: Inventory,
    pub title: String,
    pub workspace: Option<String>,
    pub limits: Vec<String>,
    pub accounts: bool,
    pub related: Vec<String>,
    pub pending_return: Option<DetailsReturnSnapshot>,
    pub return_snapshot: Option<DetailsReturnSnapshot>,
}

impl Details {
    pub(super) fn take_account_return(
        &mut self,
        accounts: bool,
        token: Option<&DrawerAsyncToken>,
    ) -> Option<DetailsReturnSnapshot> {
        let pending = self.pending_return.take()?;
        let token = token?;
        (accounts
            && token.kind == DrawerKind::Details
            && pending.origin == (token.card_id.clone(), token.drawer_generation, token.scope))
            .then_some(pending)
    }
}

fn icon(path: &'static str, size: f32, color: u32) -> Svg {
    svg()
        .path(path)
        .size(px(size))
        .flex_none()
        .text_color(rgba(color))
}

impl ConversationView {
    pub(super) fn open_details_account_scope(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(lease) = self
            .drawer_token()
            .filter(|t| t.kind == DrawerKind::Details)
        else {
            return;
        };
        if self.composer.inspector.reading.take().is_some() {
            self.drawer_next(events::sequence(), String::new());
        }
        self.composer.inspector.pending_return = Some(DetailsReturnSnapshot {
            origin: (lease.card_id, lease.drawer_generation, lease.scope),
            activity_filter: self.composer.activity_filter,
            inventory: self.composer.inspector.inventory.clone(),
        });
        if let Some(open) = self.agent_card_action.clone() {
            open(AgentCardAction::AccountScope, w, cx);
        }
        cx.notify();
    }

    pub(super) fn return_to_details(&mut self, cx: &mut Context<Self>) {
        let Some(snapshot) = self.composer.inspector.return_snapshot.take() else {
            return;
        };
        self.drawer_next(events::sequence(), String::new());
        self.composer.activity_filter = snapshot.activity_filter;
        let detail = &mut self.composer.inspector;
        detail.accounts = false;
        detail.reading = None;
        detail.inventory = snapshot.inventory;
        detail.pending_return = None;
        cx.notify();
    }

    pub(super) fn details_body(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        use AgentCardAction::*;
        let l = self.strip_locale;
        let p = crate::right_drawer::DrawerPalette::for_skin(&self.skin);
        let detail = &self.composer.inspector;
        let catalog = self.composer.catalog.as_ref();
        let controls = catalog.map(|c| &c.control);
        let info = |label: &'static str, value: String| {
            div()
                .flex_none()
                .min_w_0()
                .min_h(px(30.))
                .px(px(12.))
                .py(px(5.))
                .flex()
                .items_start()
                .gap(px(10.))
                .border_b_1()
                .border_color(rgba(p.border))
                .child(
                    div()
                        .flex_none()
                        .w(px(100.))
                        .text_size(px(12.))
                        .line_height(px(20.))
                        .text_color(rgba(p.secondary))
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .line_height(px(20.))
                        .text_color(rgba(p.text))
                        .child(value),
                )
        };
        let section = |title: &'static str| {
            div()
                .flex_none()
                .px(px(12.))
                .pt(px(14.))
                .pb(px(7.))
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgba(p.secondary))
                .child(title)
        };
        let action =
            |id: &'static str, text: &'static str, path: &'static str, op: AgentCardAction| {
                // Three equal settings columns leave room for the full English labels
                // at 320pt when they use centered text without a leading icon.
                let settings = matches!(op, Preferences | Appearance | Language);
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .flex_1()
                    .min_w_0()
                    .h(px(30.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(rgba(p.border))
                    .px(px(7.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgba(p.muted_bg)))
                    .when(settings, |d| {
                        d.px(px(3.))
                            .justify_center()
                            .text_size(px(11.5))
                            .child(text)
                    })
                    .when(!settings, |d| {
                        d.child(icon(path, 13., p.secondary))
                            .child(div().flex_1().min_w_0().truncate().child(text))
                    })
                    .on_click(cx.listener(move |v, _, w, cx| {
                        if matches!(op, AccountScope) {
                            v.open_details_account_scope(w, cx);
                            return;
                        }
                        v.dismiss_drawer(cx);
                        if let Some(open) = v.agent_card_action.clone() {
                            open(op.clone(), w, cx);
                        }
                        cx.notify();
                    }))
            };
        let pair = || div().flex().min_w_0().gap(px(6.));
        let model = self.composer.active_model_summary();
        let usage = match self.usage {
            Some(Usage::Tokens(input, output)) => format!(
                "{} {input} · {} {output} tok",
                l.text("输入", "Input"),
                l.text("输出", "Output")
            ),
            Some(Usage::Context(used, size)) => {
                format!("{} {used} / {size} tok", l.text("上下文", "Context"))
            }
            _ => l.text("暂无用量回执", "No usage reported yet").to_owned(),
        };
        let kpi = match self.usage {
            Some(Usage::Context(used, size)) if size > 0 => {
                format!("{:.0}% · {}", used as f64 / size as f64 * 100., used)
            }
            Some(Usage::Tokens(input, output)) => format!("{} tok", input.saturating_add(output)),
            _ => l.text("暂无回执", "No readback").to_owned(),
        };
        let provider_icon = match catalog.map(|c| c.provider) {
            Some(ProviderId::Claude) => "icons/provider-claude.svg",
            Some(ProviderId::Codex) => "icons/provider-codex.svg",
            Some(ProviderId::Antigravity) => "icons/provider-antigravity.png",
            Some(ProviderId::Dsh) => "icons/layers.svg",
            None => "icons/layers.svg",
        };
        let mut body = div()
            .id("conversation-details")
            .min_h_0()
            .min_w_0()
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .pb(px(14.))
            .text_color(rgba(p.text))
            .when(detail.accounts && detail.return_snapshot.is_some(), |b| {
                b.child(
                    div()
                        .id("details-back")
                        .debug_selector(|| "details-back".into())
                        .h(px(36.))
                        .flex_none()
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .text_size(px(12.))
                        .text_color(rgba(p.accent))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgba(p.accent_soft)))
                        .child(l.text("‹ 返回会话详情", "‹ Back to session details"))
                        .on_click(cx.listener(|v, _, _, cx| v.return_to_details(cx))),
                )
            })
            .child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(10.))
                    .bg(rgba(p.muted_bg))
                    .border_b_1()
                    .border_color(rgba(p.border))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(if provider_icon.ends_with(".png") {
                        img(provider_icon)
                            .size(px(16.))
                            .flex_none()
                            .into_any_element()
                    } else {
                        icon(provider_icon, 16., p.text).into_any_element()
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(model.as_deref().unwrap_or("Agent").to_owned()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(120.))
                            .truncate()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(5.))
                            .bg(rgba(p.accent_soft))
                            .text_color(rgba(p.accent))
                            .font_family("Menlo")
                            .text_size(px(11.))
                            .child(kpi),
                    ),
            )
            .child(info(
                l.text("当前卡片", "Current card"),
                detail.title.clone(),
            ));
        if detail.accounts {
            body = body.child(info(l.text("同 Agent 卡片", "Same agent cards"),
                format!("{} · {}", detail.related.len(), detail.related.join("、"))))
                .child(div().flex_none().mx(px(12.)).my(px(8.)).p(px(10.)).rounded(px(8.))
                    .bg(rgba(p.muted_bg)).border_1().border_color(rgba(p.border)).text_size(px(12.))
                    .line_height(px(18.)).text_color(rgba(p.secondary)).child(l.text(
                        "这些卡片可能使用不同账号。解除码头的服务商绑定不会退出原客户端。厂商登录可能影响共用配置的其它项目，打开本页不会改变登录状态。",
                        "These cards may use different accounts. Removing a Matou provider does not sign out the CLI. Native sign-in can affect other projects sharing its profile. No account has changed.")));
        }
        if let Some(value) = model {
            body = body.child(info(
                l.text("模型与推理", "Model / effort"),
                value.to_owned(),
            ));
        }
        if let Some(mode) = controls.and_then(|c| c.permission.clone()) {
            let warning = controls.is_some_and(|c| c.permission_unrestricted)
                || [
                    "no-sandbox",
                    "no sandbox",
                    "unrestricted",
                    "bypass",
                    "full-access",
                    "无沙箱",
                    "无限制",
                ]
                .iter()
                .any(|word| mode.to_lowercase().contains(word));
            body = body.child(
                div()
                    .flex_none()
                    .min_h(px(30.))
                    .px(px(12.))
                    .py(px(5.))
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .border_b_1()
                    .border_color(rgba(p.border))
                    .child(
                        div()
                            .w(px(100.))
                            .flex_none()
                            .text_size(px(12.))
                            .line_height(px(20.))
                            .text_color(rgba(p.secondary))
                            .child(l.text("会话权限", "Permissions")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .line_height(px(20.))
                            .px(px(6.))
                            .rounded(px(5.))
                            .bg(rgba(if warning { p.warning_bg } else { p.accent_soft }))
                            .text_color(rgba(if warning { p.warning_text } else { p.accent }))
                            .child(mode),
                    ),
            );
        }
        body = body
            .child(info(l.text("会话回执", "Session usage"), usage))
            .child(info(
                l.text("账号额度与重置", "Account limits"),
                if detail.limits.is_empty() {
                    l.text("当前连接未提供账号额度", "Not reported by this connection")
                        .into()
                } else {
                    detail.limits.join("\n")
                },
            ));
        let reconnect = div()
            .id("details-reconnect")
            .debug_selector(|| "details-reconnect".into())
            .flex_1()
            .min_w_0()
            .h(px(30.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(p.border))
            .px(px(7.))
            .flex()
            .items_center()
            .gap(px(5.))
            .text_size(px(12.))
            .cursor_pointer()
            .hover(|s| s.bg(rgba(p.muted_bg)))
            .child(icon("icons/history.svg", 13., p.secondary))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .child(l.text("重新连接", "Reconnect")),
            )
            .on_click(cx.listener(|v, _, _, cx| {
                v.dismiss_drawer(cx);
                v.direct_history_command("restart", cx);
                cx.notify();
            }));
        body = body.child(
            div()
                .flex_none()
                .p(px(12.))
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    pair()
                        .child(action(
                            "details-agents",
                            l.text("账号与服务商", "Providers"),
                            "icons/settings-2.svg",
                            AgentSettings,
                        ))
                        .when(!detail.accounts, |b| {
                            b.child(action(
                                "details-scope",
                                l.text("账号范围", "Account scope"),
                                "icons/layers.svg",
                                AccountScope,
                            ))
                        })
                        .when(detail.accounts, |b| b.child(div().flex_1().min_w_0())),
                )
                .child(
                    pair()
                        .child(action(
                            "details-diagnose",
                            l.text("连接诊断", "Diagnostics"),
                            "icons/network.svg",
                            Diagnostics,
                        ))
                        .child(reconnect),
                )
                .child(
                    pair()
                        .child(action(
                            "details-matou-feedback",
                            l.text("反馈给码头", "Feedback to Matou"),
                            "icons/message-circle.svg",
                            MatouFeedback,
                        ))
                        .child(div().flex_1().min_w_0()),
                ),
        );
        if let Some(c) = catalog {
            let inspect = matches!(c.provider, ProviderId::Claude | ProviderId::Codex);
            let mut tools = div().flex_none().px(px(12.)).flex().flex_wrap().gap(px(6.));
            let mut available = inspect;
            if inspect {
                let idle = matches!(
                    self.engine,
                    EngineState::Ready {
                        idle: true,
                        waiting: false,
                        ..
                    }
                );
                let label = if detail.reading.is_some() {
                    l.text("正在检查…", "Checking…")
                } else if !idle {
                    l.text("空闲后可检查", "Check when idle")
                } else {
                    l.text("检查连接", "Check connections")
                };
                let scope = c.scope;
                tools = tools.child(
                    div()
                        .flex_none()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(rgba(p.border))
                        .child(
                            Button::new("inspect-mcp")
                                .debug_selector(|| "inspect-mcp".into())
                                .ghost()
                                .small()
                                .label(label)
                                .disabled(!idle || detail.reading.is_some())
                                .on_click(cx.listener(move |v, _, _, cx| {
                                    let request_id = events::sequence();
                                    if v.composer.dispatch(
                                        v.strip_locale,
                                        ComposerRequest::McpInventory { scope, request_id },
                                    ) {
                                        v.drawer_next(request_id, String::new());
                                        v.composer.inspector.reading = Some(request_id);
                                    }
                                    cx.notify();
                                })),
                        ),
                );
            }
            for (index, e) in c.entries.iter().enumerate() {
                if e.disabled.is_some()
                    || e.id != "agent-panel"
                    || !self.composer.commands.can_open_panel(&e.native)
                {
                    continue;
                }
                let title = match e.native.as_str() {
                    "plugin" | "plugins" => l.text("管理插件", "Plugins"),
                    "mcp" => l.text("MCP 设置", "MCP settings"),
                    "hooks" => l.text("钩子", "Hooks"),
                    _ => continue,
                };
                available = true;
                let key = self.composer.key(index);
                tools = tools.child(
                    Button::new(("external-settings", index))
                        .small()
                        .label(title)
                        .on_click(cx.listener(move |v, _, w, cx| {
                            v.dismiss_drawer(cx);
                            w.focus(v.focus());
                            v.open_agent_panel(key.clone(), cx);
                        })),
                );
            }
            if available {
                body = body
                    .child(section(l.text("本卡外接工具", "Session tools")))
                    .child(tools);
            }
            if let Some(inventory) = &detail.inventory {
                use matou_native_runtime::protocol::McpState::*;
                if let Some(servers) = inventory.as_ref().filter(|s| !s.is_empty()) {
                    for peer in servers {
                        let (label, color) = match peer.state {
                            Connected => (l.text("已连接", "Connected"), p.added_bar),
                            Connecting => (l.text("正在连接", "Connecting"), p.connecting_dot),
                            SignIn => (l.text("需要认证", "Sign-in required"), p.warning_text),
                            Failed => (l.text("连接或读取失败", "Unavailable"), p.removed_bar),
                            Configured => (l.text("已配置，未连接", "Configured"), p.secondary),
                            Disabled => (l.text("未启用", "Disabled"), p.secondary),
                            Unknown => (l.text("未确认连接", "Unverified"), p.secondary),
                        };
                        body = body.child(
                            div()
                                .flex_none()
                                .min_w_0()
                                .mx(px(12.))
                                .py(px(7.))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_size(px(12.))
                                .child(
                                    div()
                                        .flex_none()
                                        .size(px(7.))
                                        .rounded_full()
                                        .bg(rgba(color)),
                                )
                                .child(div().flex_1().min_w_0().truncate().child(peer.name.clone()))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(px(11.))
                                        .text_color(rgba(p.secondary))
                                        .child(label),
                                )
                                .when_some(peer.tools, |b, n| {
                                    b.child(
                                        div()
                                            .flex_none()
                                            .px(px(5.))
                                            .py(px(2.))
                                            .rounded(px(5.))
                                            .bg(rgba(p.muted_bg))
                                            .text_color(rgba(p.secondary))
                                            .text_size(px(10.5))
                                            .child(format!("{n} {}", l.text("项工具", "tools"))),
                                    )
                                }),
                        );
                    }
                } else {
                    body = body.child(
                        div()
                            .flex_none()
                            .px(px(12.))
                            .py(px(8.))
                            .text_size(px(12.))
                            .text_color(rgba(if inventory.is_none() {
                                p.warning_text
                            } else {
                                p.secondary
                            }))
                            .child(if inventory.is_none() {
                                l.text(
                                    "未能读取当前会话的连接状态。",
                                    "Connection status unavailable.",
                                )
                            } else {
                                l.text(
                                    "当前会话没有报告外接服务。",
                                    "No servers reported for this session.",
                                )
                            }),
                    );
                }
            }
        }
        body = body.child(section(l.text("目录", "Directories")));
        for (i, title, path) in [
            (
                0usize,
                l.text("当前卡片", "Card directory"),
                &self.agent_directory,
            ),
            (1, l.text("工作空间", "Workspace"), &detail.workspace),
        ] {
            let Some(path) = path.clone() else { continue };
            let copy = path.clone();
            body = body.child(
                div()
                    .flex_none()
                    .min_w_0()
                    .px(px(12.))
                    .py(px(6.))
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(rgba(p.secondary))
                                    .child(title),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family("Menlo")
                                    .text_size(px(11.))
                                    .text_color(rgba(p.text))
                                    .child(path.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id(("copy-dir", i))
                            .debug_selector(move || format!("copy-dir-{i}"))
                            .flex_none()
                            .size(px(26.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgba(p.border))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(p.muted_bg)))
                            .tooltip(move |w, cx| {
                                gpui_component::tooltip::Tooltip::new(
                                    l.text("复制路径", "Copy path"),
                                )
                                .build(w, cx)
                            })
                            .child(icon("icons/copy.svg", 13., p.secondary))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            })),
                    )
                    .child(
                        div()
                            .id(("reveal-dir", i))
                            .debug_selector(move || format!("reveal-dir-{i}"))
                            .flex_none()
                            .size(px(26.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(rgba(p.border))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(p.muted_bg)))
                            .tooltip(move |w, cx| {
                                gpui_component::tooltip::Tooltip::new(
                                    l.text("打开目录", "Show folder"),
                                )
                                .build(w, cx)
                            })
                            .child(icon("icons/folder.svg", 13., p.secondary))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                let folder = std::path::Path::new(&path);
                                if folder.is_absolute() && folder.is_dir() {
                                    cx.open_with_system(folder);
                                }
                            })),
                    ),
            );
        }
        body = body
            .child(section(l.text("显示与输入", "View and input")))
            .child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .pb(px(6.))
                    .text_size(px(12.))
                    .text_color(rgba(p.secondary))
                    .child(self.preferences.hint(l)),
            )
            .child(
                div().flex_none().px(px(12.)).child(
                    pair()
                        .child(action(
                            "details-options",
                            l.text("会话偏好", "Preferences"),
                            "icons/settings-2.svg",
                            Preferences,
                        ))
                        .child(action(
                            "details-style",
                            l.text("外观", "Appearance"),
                            "icons/palette.svg",
                            Appearance,
                        ))
                        .child(action(
                            "details-language",
                            l.text("语言", "Language"),
                            "icons/layers.svg",
                            Language,
                        )),
                ),
            )
            .child(section(
                l.text("本卡活动 · 点击定位", "Activity · Click to locate"),
            ));
        self.session_activity(body, "trace", cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token() -> DrawerAsyncToken {
        DrawerAsyncToken {
            card_id: "card".into(),
            scope: 7,
            connection: 1,
            drawer_generation: 10,
            kind: DrawerKind::Details,
            request_id: 4,
            source_version: String::new(),
        }
    }
    fn pending() -> Details {
        Details {
            pending_return: Some(DetailsReturnSnapshot {
                origin: ("card".into(), 10, 7),
                activity_filter: activity::Filter::Attention,
                inventory: Some(Some(vec![])),
            }),
            ..Default::default()
        }
    }
    #[::core::prelude::v1::test]
    fn scope_return_requires_exact_details_identity_and_is_single_use() {
        let mut details = pending();
        let mut lease = token();
        lease.request_id += 1; // MCP cancellation changes the request, not the drawer.
        let snapshot = details.take_account_return(true, Some(&lease)).unwrap();
        assert!(snapshot.activity_filter == activity::Filter::Attention);
        assert!(matches!(snapshot.inventory, Some(Some(ref rows)) if rows.is_empty()));
        assert!(details.take_account_return(true, Some(&lease)).is_none());
        for changed in 0..4 {
            let mut details = pending();
            let mut lease = token();
            match changed {
                0 => lease.card_id = "other".into(),
                1 => lease.scope += 1,
                2 => lease.drawer_generation += 1,
                _ => lease.kind = DrawerKind::Files,
            }
            assert!(details.take_account_return(true, Some(&lease)).is_none());
            assert!(details.pending_return.is_none());
        }
    }
    #[::core::prelude::v1::test]
    fn external_details_and_closed_drawer_discard_pending_return() {
        let mut details = pending();
        assert!(details.take_account_return(false, Some(&token())).is_none());
        assert!(details.pending_return.is_none());
        let mut details = pending();
        assert!(details.take_account_return(true, None).is_none());
        assert!(details.pending_return.is_none());
    }
}
