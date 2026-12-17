//! Reuse the card's active provider, usage readback and project settings.
use super::*;
use crate::{
    conversation_input::Usage, conversation_style::ConversationStyle,
    conversation_view::AgentCardAction,
};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
};

#[derive(Default)]
pub(super) struct Details {
    pub title: String,
    pub workspace: Option<String>,
    pub limits: Vec<String>,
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
                    v.close_sheet();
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
                                v.close_sheet();
                                v.direct_history_command("restart", cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(section(l.text("目录", "Directories")));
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
