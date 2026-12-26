//! Reuse the card's active provider, usage readback and project settings.
use super::*;
use crate::{
    conversation_input::Usage, conversation_style::ConversationStyle,
    conversation_view::AgentCardAction,
};
use gpui_component::{
    Disableable, Sizable,
    button::{Button, ButtonVariants},
};

#[derive(Default)]
pub(super) struct Details {
    pub reading: Option<u64>,
    pub inventory: Option<Option<Vec<matou_native_runtime::protocol::McpServer>>>,
    pub title: String,
    pub workspace: Option<String>,
    pub limits: Vec<String>,
    pub accounts: bool,
    pub related: Vec<String>,
}

impl ConversationView {
    pub(super) fn details_body(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        use AgentCardAction::*;
        let l = self.strip_locale;
        let s = ConversationStyle::resolve(&self.skin);
        let detail = &self.composer.inspector;
        let catalog = self.composer.catalog.as_ref();
        let controls = catalog.map(|c| &c.control);
        let info = |label: &'static str, value: String| {
            div()
                .flex_none()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(s.secondary))
                        .child(label),
                )
                .child(div().text_size(px(13.)).line_height(px(19.)).child(value))
        };
        let section = |title: &'static str| {
            div()
                .flex_none()
                .mt(px(6.))
                .pt(px(8.))
                .border_t_1()
                .border_color(rgba(s.border_l1))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title)
        };
        let action = |id: &'static str, text: &'static str, op: AgentCardAction| {
            Button::new(id)
                .ghost()
                .small()
                .label(text)
                .on_click(cx.listener(move |v, _, w, cx| {
                    v.dismiss_drawer(cx);
                    if let Some(open) = v.agent_card_action.clone() {
                        open(op.clone(), w, cx);
                    }
                    cx.notify();
                }))
        };
        let actions = || {
            div()
                .flex_none()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(4.))
        };
        let model = controls.and_then(|c| c.model.as_deref().or(c.confirmed_model.as_deref()));
        let mut body = div()
            .id("conversation-details")
            .min_h_0()
            .flex_1()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .pb(px(14.))
            .child(info(
                l.text("当前卡片", "Current card"),
                detail.title.clone(),
            ));
        if detail.accounts {
            let agent = match catalog.map(|c| c.provider) {
                Some(ProviderId::Claude) => "Claude Code",
                Some(ProviderId::Codex) => "Codex",
                Some(ProviderId::Antigravity) => "Antigravity",
                Some(ProviderId::Dsh) => "DSH",
                None => "Agent",
            };
            body=body.child(info(l.text("本画布使用同一 Agent 的卡片","Cards using the same agent on this canvas"),
                if detail.related.len()==1 {
                    format!("{} · {}",agent,l.text("仅当前卡片","This card only"))
                }else {
                    format!("{} · {} · {}",agent,detail.related.len(),detail.related.join("、"))
                }))
                .child(div().text_size(px(12.)).text_color(rgba(s.secondary)).child(l.text(
                "这些卡片可能使用不同账号。解除码头的服务商绑定不会退出原客户端。厂商登录可能影响共用配置的其它项目，打开本页不会改变登录状态。",
                "These cards may use different accounts. Removing a Matou provider does not sign out the CLI. Native sign-in can affect other projects sharing its profile. No account has changed.")));
        }
        if let Some(value) = model {
            body = body.child(info(
                l.text("模型与推理", "Model and effort"),
                value.to_owned(),
            ));
        }
        if let Some(mode) = controls.and_then(|c| c.permission.clone()) {
            body = body.child(info(l.text("会话权限", "Permissions"), mode));
        }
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
        body = body
            .child(info(
                l.text("当前会话 · Agent 回执", "Session · Reported by agent"),
                usage,
            ))
            .child(info(
                l.text("账号剩余额度与重置时间", "Account remaining and reset"),
                if detail.limits.is_empty() {
                    l.text("当前连接未提供账号额度", "Not reported by this connection")
                        .into()
                } else {
                    detail.limits.join("\n")
                },
            ))
            .child(
                actions()
                    .child(action(
                        "details-agents",
                        l.text("账号与服务商", "Providers"),
                        AgentSettings,
                    ))
                    .when(!detail.accounts, |bar| {
                        bar.child(action(
                            "details-scope",
                            l.text("账号范围", "Account scope"),
                            AccountScope,
                        ))
                    })
                    .child(action(
                        "details-diagnose",
                        l.text("连接诊断", "Diagnostics"),
                        Diagnostics,
                    ))
                    .child(
                        Button::new("details-reconnect")
                            .small()
                            .ghost()
                            .label(l.text("重连", "Reconnect"))
                            .on_click(cx.listener(|v, _, _, cx| {
                                v.dismiss_drawer(cx);
                                v.direct_history_command("restart", cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(actions().child(action(
                "details-matou-feedback",
                l.text("反馈给码头", "Feedback to Matou"),
                MatouFeedback,
            )));
        if let Some(c) = catalog {
            let mut tools = actions();
            let inspect = matches!(c.provider, ProviderId::Claude | ProviderId::Codex);
            let mut available = false;
            if inspect {
                available = true;
                let idle = matches!(
                    self.engine,
                    EngineState::Ready {
                        idle: true,
                        waiting: false,
                        ..
                    }
                );
                let label = if !idle {
                    l.text("空闲后可检查", "Check when idle")
                } else if detail.reading.is_some() {
                    l.text("正在检查…", "Checking…")
                } else {
                    l.text("检查连接", "Check connections")
                };
                let scope = c.scope;
                tools = tools.child(
                    Button::new("inspect-mcp")
                        .ghost()
                        .small()
                        .label(label)
                        .disabled(!idle || detail.reading.is_some())
                        .on_click(cx.listener(move |v, _, _, cx| {
                            let request_id = super::events::sequence();
                            if v.composer.dispatch(
                                v.strip_locale,
                                ComposerRequest::McpInventory { scope, request_id },
                            ) {
                                v.drawer_next(request_id, String::new());
                                v.composer.inspector.reading = Some(request_id);
                                v.composer.inspector.inventory = None;
                            }
                            cx.notify();
                        })),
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
                        .ghost()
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
                        let label = match peer.state {
                            Configured => l.text("已配置，未连接", "Configured, not connected"),
                            Connecting => l.text("正在连接", "Connecting"),
                            Connected => l.text("已连接", "Connected"),
                            SignIn => l.text("需要认证", "Sign-in required"),
                            Failed => l.text("连接或读取失败", "Unavailable"),
                            Disabled => l.text("未启用", "Disabled"),
                            Unknown => l.text("未确认连接", "Connection unverified"),
                        };
                        let mut line = format!("{} · {label}", peer.name);
                        if let Some(n) = peer.tools {
                            line.push_str(&format!(" · {n} {}", l.text("项工具", "tools")));
                        }
                        body = body.child(div().flex_none().text_size(px(13.)).child(line));
                    }
                } else {
                    body = body.child(div().flex_none().text_size(px(12.)).child(
                        if inventory.is_none() {
                            l.text(
                                "未能读取当前会话的连接状态。",
                                "Connection status unavailable.",
                            )
                        } else {
                            l.text(
                                "当前会话没有报告外接服务。",
                                "No servers reported for this session.",
                            )
                        },
                    ));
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
            body = body.child(info(title, path.clone())).child(
                actions()
                    .child(
                        Button::new(("copy-dir", i))
                            .small()
                            .ghost()
                            .label(if i == 0 {
                                l.text("复制卡片路径", "Copy card path")
                            } else {
                                l.text("复制工作空间路径", "Copy workspace path")
                            })
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                            })),
                    )
                    .child(
                        Button::new(("reveal-dir", i))
                            .small()
                            .ghost()
                            .label(l.text("打开目录", "Show folder"))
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
                    .text_size(px(12.))
                    .text_color(rgba(s.secondary))
                    .child(self.preferences.hint(l)),
            )
            .child(
                actions()
                    .child(action(
                        "details-options",
                        l.text("会话偏好", "Preferences"),
                        Preferences,
                    ))
                    .child(action(
                        "details-style",
                        l.text("外观", "Appearance"),
                        Appearance,
                    ))
                    .child(action(
                        "details-language",
                        l.text("语言", "Language"),
                        Language,
                    )),
            )
            .child(section(
                l.text("本卡活动 · 点击定位", "Activity · Click to locate"),
            ));
        self.session_activity(body, "trace", cx)
    }
}
