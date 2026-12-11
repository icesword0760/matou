use super::*;

fn handoff_paragraph(message: &str) -> Div {
    div()
        .w_full()
        .min_w_0()
        .flex_none()
        .whitespace_normal()
        // The trigger uses nowrap. Explicitly restore unlimited wrapping on
        // both platforms, including when a parent supplies a line clamp.
        .line_clamp(usize::MAX)
        .child(ui_text(message.to_owned()).pre_line())
}

fn handoff_scroll_body(height: Pixels) -> Stateful<Div> {
    div()
        .id("footer-handoff-body")
        .debug_selector(|| "handoff-scroll".into())
        .min_h_0()
        .flex_1()
        .max_h((height - px(110.)).max(px(120.)))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(8.))
}

fn handoff_brief_ready(
    brief: &Value,
    request: Option<u64>,
    snapshot: Option<&(String, String)>,
    target_kind: &str,
    supplement: &str,
) -> bool {
    request.is_none()
        && brief["markdown"].as_str().is_some()
        && snapshot.is_some_and(|snapshot| {
            snapshot.0 == target_kind && snapshot.1 == supplement
        })
}
use matou_native_core::skin_pack::{MIN_CONTRAST, contrast_ratio};

impl Workspace {
    pub(super) fn footer_handoff_trigger(
        &self,
        session: &str,
        attention: bool,
        popup: Option<&FooterPopover>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.popover_workspace_palette();
        let (background, border, text) = if attention {
            let tone = CacheTone::Warm.color(self.skin());
            (
                rgba((tone & 0xffffff00) | 0x18),
                rgba((tone & 0xffffff00) | 0x48),
                rgba(tone),
            )
        } else {
            (rgba(palette.panel_muted), rgba(palette.line), rgba(palette.muted))
        };
        let busy = self.context_rescue_requests.contains_key(session);
        let label = if busy {
            self.locale.text("正在交接…", "Handing off…")
        } else {
            self.locale.text("交接 ↗", "Handoff ↗")
        };
        let button = div()
            .id("footer-handoff")
            .flex_none()
            .px(px(6.))
            .py(px(2.))
            .rounded(px(5.))
            .border_1()
            .border_color(border)
            .bg(background)
            .text_size(px(10.))
            .font_weight(FontWeight(600.))
            .text_color(text)
            .whitespace_nowrap()
            .when(busy, |button| button.opacity(0.62))
            .children(footer_bounds_probe("handoff"))
            .child(ui_text(label));
        self.footer_menu_trigger(button, FooterMenu::Handoff, popup, window, cx)
    }
}

use super::codex_hud::{
    CacheDrop, CacheHeat, CacheTone, cache_percent, cache_time, cache_tokens,
};

pub(super) enum CacheWarmFeedback {
    Pending(u64),
    Finished {
        refreshed: bool,
        detail: Option<String>,
        used: bool,
    },
}

pub(super) fn cache_pill(heat: CacheHeat, skin: &ResolvedSkin, label: Option<&str>) -> Div {
    let tone = heat.tone();
    let mark = tone.mark();
    let colors = if skin.is_custom {
        skin.footer_ext
    } else {
        let color = tone.color(skin);
        matou_native_desktop::skin_engine::FooterExtendedStyles {
            cache_pill_bg: (color & 0xffffff00) | 0x11,
            cache_pill_border: (color & 0xffffff00) | 0x26,
            cache_pill_text: color,
            cache_pill_dot: color,
            ..skin.footer_ext
        }
    };
    let pill = div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(5.))
        .border_1()
        .border_color(rgba(colors.cache_pill_border))
        .bg(rgba(colors.cache_pill_bg))
        .text_color(rgba(colors.cache_pill_text))
        .text_size(px(10.))
        .whitespace_nowrap();
    if skin.is_custom {
        let marker = if matches!(tone, CacheTone::Warm | CacheTone::Quiet) {
            div()
                .size(px(5.))
                .rounded_full()
                .bg(rgba(colors.cache_pill_dot))
        } else {
            div()
                .text_color(rgba(colors.cache_pill_dot))
                .child(ui_text(mark))
        };
        pill.flex()
            .items_center()
            .gap(px(4.))
            .child(marker.flex_none())
            .children(label.map(|label| ui_text(label.to_owned())))
    } else {
        pill.child(ui_text(match label {
            Some(label) => format!("{mark} {label}"),
            None => mark.to_owned(),
        }))
    }
}

impl Workspace {
    fn cache_action(
        &self,
        id: String,
        label: impl Into<SharedString>,
        primary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let palette = self.popover_workspace_palette();
        let focus = window
            .use_keyed_state(SharedString::from(id.clone()), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        self.button(
            div()
                .id(SharedString::from(id.clone()))
                .relative()
                .flex_none()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(5.))
                .border_1()
                .border_color(rgba(if primary {
                    palette.accent_line
                } else {
                    palette.line
                }))
                .bg(rgba(if primary {
                    palette.accent_soft
                } else {
                    palette.panel
                }))
                .text_color(rgba(if primary {
                    palette.accent
                } else {
                    palette.text
                }))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .cursor_pointer()
                .hover(move |style| {
                    style.bg(rgba(if primary {
                        palette.accent_soft
                    } else {
                        palette.panel_muted
                    }))
                })
                .children(workspace_wiring::wiring_probe_bounds(id))
                .child(ui_text(label)),
            &focus,
            activate,
            cx,
        )
    }

    pub(super) fn render_handoff_source(
        &self,
        session: &str,
        node: &Value,
        action_bounds: &CardActionBounds,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let source = &node["handoffSource"];
        let title = source["sourceTitle"]
            .as_str()?
            .replace(['\r', '\n', '\t'], " ");
        if self.dismissed_handoff_source.contains(session) {
            return None;
        }
        let locale = self.locale;
        let size = source["sourceUsedTokens"].as_u64().map(cache_tokens);
        let percent = source["sourceContextPercent"].as_f64().map(cache_percent);
        let context = match (size, percent) {
            (Some(size), Some(percent)) => Some(format!("{size} ({percent})")),
            (size, percent) => size.or(percent),
        };
        let text = match (locale, context) {
            (InterfaceLocale::Chinese, Some(context)) => {
                format!("✓ 已从「{title}」接力 · 从 {context} 换成约 4K 摘要，原卡保留在左侧")
            }
            (InterfaceLocale::Chinese, None) => format!("✓ 已从「{title}」接力 · 原卡保留在左侧"),
            (InterfaceLocale::English, Some(context)) => format!(
                "✓ Continued from “{title}” · From {context} to a summary of about 4K. Original card stays on the left."
            ),
            (InterfaceLocale::English, None) => {
                format!("✓ Continued from “{title}” · Original card stays on the left.")
            }
        };
        let id = session.to_owned();
        let close = self.cache_action(
            format!("card-handoff-dismiss-{session}"),
            "×",
            false,
            window,
            cx,
            move |this, _, cx| {
                this.dismissed_handoff_source.insert(id.clone());
                cx.notify();
            },
        );
        let color = CacheTone::Warm.color(self.skin());
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(7.))
                .mx(px(8.))
                .my(px(4.))
                .px(px(8.))
                .py(px(4.))
                .rounded(px(6.))
                .border_1()
                .border_color(rgba((color & 0xffffff00) | 0x38))
                .bg(rgba((color & 0xffffff00) | 0x12))
                .text_color(rgba(color))
                .text_size(px(11.))
                .line_height(px(15.))
                .children(workspace_wiring::wiring_probe_bounds(format!(
                    "card-handoff-source-{session}"
                )))
                .child(div().flex_1().min_w_0().child(ui_text(text)))
                .child(measure_card_action(close, action_bounds)),
        )
    }
}

impl Workspace {
    pub(super) fn cache_panel(
        &self,
        session: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let node = self.hud_node(session).unwrap_or(&Value::Null);
        let live = self.live_agent_hud(session).unwrap_or(&node["codexHud"]);
        let cache = &live["contextGuard"]["cache"];
        let Some(heat) = CacheHeat::from_value(cache) else {
            return div();
        };
        let locale = self.locale;
        let colors = self.popover_workspace_palette();
        let skin = self.skin();
        let tone = heat.tone().color(skin);
        let lifetime_color = if skin.is_custom
            && contrast_ratio(tone, colors.panel | 0xff) < MIN_CONTRAST
        {
            colors.text
        } else {
            tone
        };
        let width = (window.viewport_size().width - px(24.)).clamp(px(180.), px(360.));
        let height = (window.viewport_size().height - px(62.)).clamp(px(120.), px(540.));
        let stat = |label, value: Option<String>| {
            div()
                .flex()
                .flex_1()
                .flex_col()
                .min_w_0()
                .gap(px(1.))
                .px(px(7.))
                .py(px(4.))
                .rounded(px(5.))
                .bg(rgba(colors.panel_muted))
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(rgba(colors.muted))
                        .child(ui_text(label)),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(ui_text(value.unwrap_or_else(|| "—".into()))),
                )
        };
        let lifetime = match (heat.estimate, heat.remaining) {
            (true, Some(remaining)) => format!(
                "{} · {}",
                cache_time(remaining),
                locale.text("剩余时间为估算", "Remaining time is estimated")
            ),
            (true, None) if heat.cold_since.is_some() => locale
                .text("按估算时效已过期", "Expired based on estimated lifetime")
                .into(),
            (_, Some(remaining)) => cache_time(remaining),
            _ => heat.hot_label(locale),
        };

        let mut panel = div()
            .id("cache-popover-body")
            .w(width)
            .max_h(height)
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(8.))
            .border_1()
            .border_color(rgba(colors.line))
            .bg(rgba(colors.panel))
            .text_color(rgba(colors.text))
            .text_size(px(11.))
            .line_height(px(16.))
            .shadow(vec![skin_popover_colors(self.skin()).menu_shadow()])
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(ui_text(locale.text("本轮缓存", "Cache on this turn"))),
                    )
                    .child(
                        div()
                            .text_color(rgba(lifetime_color))
                            .child(ui_text(lifetime)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .gap(px(5.))
                    .child(stat(
                        locale.text("复用", "Reused"),
                        cache["cacheReadTokens"].as_u64().map(cache_tokens),
                    ))
                    .child(stat(
                        locale.text("新读", "New read"),
                        cache["newInputTokens"].as_u64().map(cache_tokens),
                    ))
                    .child(stat(
                        locale.text("省下重读", "Rereading saved"),
                        cache["savedReadPercent"].as_f64().map(cache_percent),
                    )),
            );
        if cache["manualWarmSupported"] == true
            && cache["manualWarmEnabled"] == true
            && self.read_only.is_none()
        {
            panel = panel.children(self.manual_warm_panel(session, heat, cache, window, cx));
        }
        if heat.drop != CacheDrop::None {
            let detail = match heat.drop {
                CacheDrop::Expired => {
                    let reason = locale.text("上次请求的缓存已过期。", "The previous request’s cache expired.");
                    cache["expiredAgoSec"].as_u64().filter(|secs| *secs > 0).map_or_else(
                        || reason.to_owned(),
                        |secs| match locale {
                            InterfaceLocale::Chinese => format!("{reason} 距上次请求约 {}。", cache_time(secs).trim_start_matches('~')),
                            InterfaceLocale::English => format!("{reason} Last request {} ago.", cache_time(secs)),
                        },
                    )
                }
                CacheDrop::Switched => locale.text(
                    "模型或账号线路已切换，原缓存无法复用。随后几轮用量会重新建立缓存。",
                    "The model or account route changed. Subsequent turns can build a new cache.",
                ).into(),
                CacheDrop::Prefix => locale.text(
                    "连续至少两轮命中低于 50%。线路、插件或 MCP 可能改写了缓存前缀。",
                    "At least two consecutive turns hit below 50%. The route, a plugin, or MCP may have changed the cache prefix.",
                ).into(),
                CacheDrop::None => unreachable!(),
            };
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .pt(px(5.))
                    .border_t_1()
                    .border_color(rgba(colors.line))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(ui_text(
                        locale.text("缓存变化原因", "Why the cache changed"),
                    )))
                    .child(div().text_color(rgba(colors.muted)).child(ui_text(detail)))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgba(colors.muted & 0xffffff55))
                            .child(ui_text(locale.text(
                                "需要换新卡或换 Agent 时，点底栏「交接 ↗」",
                                "Use “Handoff ↗” in the footer to start a new card or switch agents.",
                            ))),
                    ),
            );
        }
        div().child(panel)
    }

    fn handoff_agent(kind: &str, locale: InterfaceLocale) -> (&'static str, &'static str, u32) {
        match kind {
            "codex" => (locale.text("Codex", "Codex"), "codex", 0x10a37fff),
            "antigravity" => (locale.text("Antigravity", "Antigravity"), "antigravity", 0x3a63e8ff),
            "dsh" => (locale.text("DSH", "DSH"), "dsh", 0x7c5cffff),
            _ => (locale.text("Claude Code", "Claude Code"), "claude-code", 0xd97757ff),
        }
    }

    fn handoff_chars(value: u64) -> String {
        if value >= 1_000_000 {
            format!("{:.1}M", value as f64 / 1_000_000.)
        } else if value >= 1_000 {
            format!("{:.1}K", value as f64 / 1_000.)
        } else {
            value.to_string()
        }
    }

    pub(super) fn handoff_panel(
        &self,
        popup: &FooterPopover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        self.render_handoff_menu(&popup.session, popup.handoff.as_ref().expect("handoff menu state"), window, cx)
    }

    fn render_handoff_menu(
        &self,
        source_session: &str,
        handoff: &footer_controls::HandoffMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.locale;
        let colors = self.popover_workspace_palette();
        let skin = self.skin();
        let brief = handoff.brief.as_ref().unwrap_or(&Value::Null);
        let source_kind = brief["sourceKind"]
            .as_str()
            .or_else(|| self.hud_node(source_session).and_then(|node| node["currentMode"].as_str()))
            .unwrap_or("claude-code");
        let target_kind = handoff.target_kind.as_str();
        let (source_label, _, source_color) = Self::handoff_agent(source_kind, locale);
        let redaction_count = brief["redactionCount"].as_u64().unwrap_or_default();
        let source_busy = brief["sourceBusy"] == true;
        let messages = |key: &str| brief[key].as_array().into_iter().flatten().filter_map(Value::as_str);
        let width = (window.viewport_size().width - px(28.)).clamp(px(310.), px(430.));
        let height = (window.viewport_size().height - px(72.)).clamp(px(250.), px(610.));
        let source_turns = brief["turnCount"]
            .as_u64()
            .filter(|turns| *turns > 0)
            .map(|turns| format!("{turns} {}", locale.text("轮", "turns")));
        let context = brief["contextPercent"]
            .as_f64()
            .map(|percent| format!("{percent:.0}%"));

        let mut body = handoff_scroll_body(height)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(7.)).rounded_full().bg(rgb(source_color)))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(ui_text(source_label)))
                    .children(source_turns.map(|turns| {
                        div().text_color(rgba(colors.muted)).child(ui_text(turns))
                    }))
                    .children(context.map(|context| {
                        div().text_color(rgba(colors.muted)).child(ui_text(context))
                    })),
            )
            .child(
                div()
                    .text_size(px(10.))
                    .text_color(rgba(colors.muted))
                    .child(ui_text(locale.text("交给哪家 Agent？", "Choose the next agent"))),
            );

        let source_kind_owned = source_kind.to_owned();
        let target_row = ["codex", "antigravity", "dsh", "claude-code"]
            .into_iter()
            .map(|kind| {
                let (label, _, color) = Self::handoff_agent(kind, locale);
                let selected = target_kind == kind;
                let same = source_kind_owned == kind;
                let session = source_session.to_owned();
                self.cache_action(
                    format!("footer-handoff-target-{kind}"),
                    label,
                    selected,
                    window,
                    cx,
                    move |this, window, cx| {
                        if let Some(popup) = this
                            .footer_popovers
                            .get_mut(&window.window_handle())
                            .filter(|popup| popup.menu == FooterMenu::Handoff && popup.session == session)
                            && let Some(handoff) = popup.handoff.as_mut()
                        {
                            handoff.target_kind = kind.to_owned();
                            handoff.brief = None;
                            handoff.brief_snapshot = None;
                        }
                        this.schedule_footer_handoff_brief(window, cx);
                    },
                )
                .text_color(rgba(if selected { color } else { colors.text }))
                .children(same.then(|| {
                    div()
                        .text_size(px(9.))
                        .text_color(rgba(colors.muted))
                        .child(ui_text(locale.text("同家新卡", "Same agent")))
                }))
            })
            .collect::<Vec<_>>();
        body = body.child(div().flex().flex_wrap().gap(px(5.)).children(target_row));

        body = body.child(
            div()
                .flex_none()
                .child(handoff.supplement.clone()),
        );

        if messages("warnings").next().is_some() {
            body = body.child(
                div().flex_none().flex().flex_col().gap(px(4.)).whitespace_normal()
                    .px(px(7.)).py(px(5.)).rounded(px(5.))
                    .bg(rgba((0xb4530aff & 0xffffff00) | 0x18))
                    .text_color(rgb(0xb4530a))
                    .children(messages("warnings").enumerate().map(|(index, message)|
                        handoff_paragraph(message).debug_selector(|| format!("handoff-warning-{index}"))
                    )),
            );
        } else if redaction_count > 0 {
            let message = match locale {
                InterfaceLocale::Chinese => {
                    format!("预检发现 {redaction_count} 处凭据，打包时已自动替换为 [REDACTED]")
                }
                InterfaceLocale::English => {
                    format!("{redaction_count} credentials were replaced with [REDACTED]")
                }
            };
            body = body.child(
                div()
                    .px(px(7.))
                    .py(px(5.))
                    .rounded(px(5.))
                    .bg(rgba((0x1a7a43ff & 0xffffff00) | 0x18))
                    .text_color(rgb(0x1a7a43))
                    .child(ui_text(message)),
            );
        } else if target_kind == "dsh" {
            body = body.child(
                div()
                    .px(px(7.))
                    .py(px(5.))
                    .rounded(px(5.))
                    .bg(rgba(colors.panel_muted))
                    .text_color(rgba(colors.muted))
                    .child(ui_text(locale.text(
                        "本次交接完整带走当前现场；DSH 暂无原厂长期记忆",
                        "This handoff carries the current scene; DSH has no provider-native long-term memory.",
                    ))),
            );
        }

        let pack_open = handoff.pack_open;
        let preview_open = handoff.preview_open;
        let session = source_session.to_owned();
        let toggle_pack = self.cache_action(
            "footer-handoff-pack".to_owned(),
            locale.text(
                if pack_open { "会带走什么？ ▾" } else { "会带走什么？ ›" },
                if pack_open { "What comes along? ▾" } else { "What comes along? ›" },
            ),
            false,
            window,
            cx,
            move |this, window, cx| {
                if let Some(popup) = this
                    .footer_popovers
                    .get_mut(&window.window_handle())
                    .filter(|popup| popup.menu == FooterMenu::Handoff && popup.session == session)
                    && let Some(handoff) = popup.handoff.as_mut()
                {
                    handoff.pack_open = !handoff.pack_open;
                }
                cx.notify();
            },
        );
        let session = source_session.to_owned();
        let toggle_preview = self.cache_action(
            "footer-handoff-preview".to_owned(),
            locale.text(
                if preview_open { "预览交接单 ▾" } else { "预览交接单 ›" },
                if preview_open { "Preview brief ▾" } else { "Preview brief ›" },
            ),
            false,
            window,
            cx,
            move |this, window, cx| {
                if let Some(popup) = this
                    .footer_popovers
                    .get_mut(&window.window_handle())
                    .filter(|popup| popup.menu == FooterMenu::Handoff && popup.session == session)
                    && let Some(handoff) = popup.handoff.as_mut()
                {
                    handoff.preview_open = !handoff.preview_open;
                }
                cx.notify();
            },
        );
        body = body.child(div().flex().gap(px(5.)).child(toggle_pack).child(toggle_preview));

        if pack_open {
            let files = brief["modifiedFileCount"].as_u64().unwrap_or_default();
            let tools = brief["recentToolCount"].as_u64().unwrap_or_default();
            let turns = brief["includedTurns"].as_u64().unwrap_or_default();
            let chars = brief["estimatedChars"].as_u64().unwrap_or_default();
            let turn_label = match locale {
                InterfaceLocale::Chinese => format!("{turns} 轮"),
                InterfaceLocale::English => format!("{turns} turns"),
            };
            body = body.child(
                div()
                    .flex_none()
                    .p(px(7.))
                    .rounded(px(6.))
                    .bg(rgba(colors.panel_muted))
                    .text_color(rgba(colors.muted))
                    .child(ui_text(format!(
                        "{} {} · {} {} · {} {} · {} {}",
                        locale.text("会带走", "Take along"),
                        turn_label,
                        locale.text("改动文件", "changed files"),
                        files,
                        locale.text("近期工具", "recent tools"),
                        tools,
                        locale.text("交接单", "brief"),
                        Self::handoff_chars(chars),
                    )))
                    .children(messages("coverageNotes").enumerate().map(|(index, message)|
                        handoff_paragraph(message).debug_selector(|| format!("handoff-coverage-{index}"))
                    ))
                    .child(div().text_color(rgba(colors.accent)).child(ui_text(locale.text(
                        "原卡完整留在左侧，随时可切回查阅。",
                        "The original card stays available on the left.",
                    )))),
            );
        }
        if preview_open {
            let markdown = brief["markdown"].as_str().unwrap_or_else(|| {
                if handoff.brief_request.is_some() {
                    locale.text("正在准备交接单…", "Preparing the handoff brief…")
                } else {
                    locale.text("暂无可预览的交接单", "No handoff brief is ready")
                }
            });
            body = body.child(
                div()
                    .id("footer-handoff-preview")
                    .max_h(px(180.))
                    .overflow_y_scroll()
                    .p(px(7.))
                    .rounded(px(6.))
                    .bg(rgba(colors.panel_muted))
                    .text_size(px(10.))
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_color(rgba(colors.muted))
                            .child(ui_text(locale.text("只读 · 已脱敏", "Read-only · Redacted")))
                    )
                    .child(ui_text(markdown.to_owned())),
            );
        }

        let target_label = Self::handoff_agent(target_kind, locale).0;
        let target_kind_owned = target_kind.to_owned();
        let same_agent = source_kind == target_kind;
        let busy = self.context_rescue_requests.contains_key(source_session);
        let supplement_text = handoff.supplement.read(cx).text.trim().to_owned();
        let brief_matches_input = handoff_brief_ready(
            brief,
            handoff.brief_request,
            handoff.brief_snapshot.as_ref(),
            target_kind,
            &supplement_text,
        );
        let can_submit = brief_matches_input && !busy;
        let session = source_session.to_owned();
        let supplement = handoff.supplement.clone();
        let main = self.cache_action(
            "footer-handoff-submit".to_owned(),
            if same_agent {
                format!("{} {target_label} {}", locale.text("开一张新", "Start a new"), locale.text("卡", "card"))
            } else {
                format!("{} {target_label} {}", locale.text("交给", "Hand off to"), locale.text("接着干", "to continue"))
            },
            true,
            window,
            cx,
            move |this, window, cx| {
                if !can_submit {
                    return;
                }
                let supplement = supplement.read(cx).text.trim().to_owned();
                this.request_context_rescue_with_handoff(
                    &session,
                    Some(target_kind_owned.as_str()),
                    (!supplement.is_empty()).then_some(supplement),
                    cx,
                );
                this.dismiss_footer_popover(window, cx);
            },
        )
        .min_w_0()
        .flex_shrink()
        .whitespace_normal()
        .line_clamp(usize::MAX)
        .debug_selector(|| "handoff-submit".into())
        .when(!can_submit, |button| button.opacity(0.5));
        let markdown = brief["markdown"].as_str().map(str::to_owned);
        let can_copy = brief_matches_input;
        let markdown_for_copy = markdown.clone();
        let copy = self.cache_action(
            "footer-handoff-copy".to_owned(),
            locale.text("仅复制交接单", "Copy brief"),
            false,
            window,
            cx,
            move |this, _, cx| {
                let Some(markdown) = markdown_for_copy.clone() else {
                    return;
                };
                cx.write_to_clipboard(ClipboardItem::new_string(markdown));
                this.show_toast(this.locale.text("已复制脱敏交接单", "Redacted handoff brief copied"), cx);
            },
        )
        .debug_selector(|| "handoff-copy".into())
        .when(!can_copy, |button| button.opacity(0.5));

        div()
            .w(width)
            .max_h(height)
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(10.))
            .rounded(px(9.))
            .border_1()
            .border_color(rgba(colors.line))
            .bg(rgba(colors.panel))
            .text_color(rgba(colors.text))
            .text_size(px(11.))
            .shadow(vec![skin_popover_colors(skin).menu_shadow()])
            .child(
                div()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(14.)).child(ui_text(locale.text("交接当前现场", "Handoff session"))))
                            .child(div().text_size(px(10.)).text_color(rgba(colors.muted)).child(ui_text(locale.text("保留原卡 · 同目录", "Keep original · Same folder"))))
                    )
                    .children((redaction_count > 0).then(|| {
                        div()
                            .px(px(5.))
                            .py(px(2.))
                            .rounded_full()
                            .bg(rgba((0x1a7a43ff & 0xffffff00) | 0x18))
                            .text_color(rgb(0x1a7a43))
                            .child(ui_text(format!("{redaction_count} {}", locale.text("处已脱敏", "redacted"))))
                    }))
                    .child(
                        self.cache_action("footer-handoff-close".to_owned(), "×", false, window, cx, |this, window, cx| {
                            this.dismiss_footer_popover(window, cx);
                        }),
                    ),
            )
            .child(body)
            .children(source_busy.then(|| {
                div().flex_none().text_color(rgba(colors.muted)).child(handoff_paragraph(locale.text(
                    "原卡还在运行，本次交接只带走已读到的内容。",
                    "The source card is still running. This handoff carries what has been read so far.",
                )))
            }))
            .child(div().flex_none().flex().justify_between().gap(px(6.)).child(main).child(copy))
            .child(
                div()
                    .text_size(px(9.))
                    .text_color(rgba(colors.muted))
                    .child(ui_text(locale.text(
                        "打包在本地完成，不调用模型；原卡只读保留",
                        "Packed locally without calling a model; original card stays intact.",
                    )))
            )
            .children(handoff.error.as_ref().map(|error| {
                div().text_color(rgb(0xb4530a)).child(ui_text(error.clone()))
            }))
    }

    fn manual_warm_panel(
        &self,
        session: &str,
        heat: CacheHeat,
        cache: &Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let locale = self.locale;
        let colors = self.popover_workspace_palette();
        let feedback = self.cache_warm_feedback.get(session);
        let used = cache["manualWarmUsedThisTurn"].as_u64().unwrap_or_default() > 0;
        if !heat.soon && !used && feedback.is_none() {
            return None;
        }
        let status = match feedback {
            Some(CacheWarmFeedback::Pending(_)) => {
                Some(locale.text("正在续温…", "Warming cache…").to_owned())
            }
            Some(CacheWarmFeedback::Finished {
                refreshed: true, ..
            }) => Some(
                locale
                    .text("已续温 · 本轮 1/1 次", "Cache refreshed · 1/1 this turn")
                    .to_owned(),
            ),
            Some(CacheWarmFeedback::Finished {
                detail: Some(detail),
                ..
            }) => Some(detail.clone()),
            Some(CacheWarmFeedback::Finished {
                refreshed: false,
                detail: None,
                ..
            }) => Some(
                locale
                    .text(
                        "这次未命中，剩余时间未刷新 · 本轮已用 1/1 次",
                        "Cache miss. Lifetime did not refresh · 1/1 used this turn",
                    )
                    .to_owned(),
            ),
            None if used => Some(
                locale
                    .text("本轮已用 1/1 次", "1/1 used this turn")
                    .to_owned(),
            ),
            None => None,
        };
        let pending = matches!(feedback, Some(CacheWarmFeedback::Pending(_)));
        let used = used
            || matches!(
                feedback,
                Some(CacheWarmFeedback::Finished { used: true, .. })
            );
        let button = (heat.soon && !pending && !used).then(|| {
            let id = session.to_owned();
            self.cache_action(
                format!("footer-cache-warm-{session}"),
                locale.text("手动续温 1 次", "Warm once"),
                true,
                window,
                cx,
                move |this, _, cx| this.request_cache_warm(&id, cx),
            )
        });
        Some(div().flex().flex_col().gap(px(5.)).p(px(7.)).rounded(px(6.)).bg(rgba(colors.panel_muted))
            .children(status.map(|status| div().font_weight(FontWeight::SEMIBOLD)
                .children(workspace_wiring::wiring_probe_bounds("footer-cache-warm-status".into())).child(ui_text(status))))
            .when(!used, |panel| panel.child(div().text_color(rgba(colors.muted)).child(ui_text(locale.text(
                "点一次会发 1 次极短请求，消耗 1 次请求配额。只在你点击时发送。",
                "Clicking sends one minimal request and uses one request quota. It only runs when you click.",
            )))))
            .children(button.map(|button| div().child(button))))
    }
}

#[cfg(test)]
mod cache_ui_tests {
    use super::{cache_time, handoff_brief_ready};

    #[test]
    fn cache_time_uses_readable_units() {
        assert_eq!(cache_time(42), "~45s");
        assert_eq!(cache_time(44), "~45s");
    }

    #[test]
    fn handoff_messages_wrap_and_scroll_at_minimum_size() {
        use super::{footer_controls::HandoffMenu, InterfaceLocale, RenameInput, RuntimeCommands, Workspace};
        use gpui::{prelude::*, *};

        struct NarrowPanel(Entity<Workspace>, HandoffMenu);
        impl Render for NarrowPanel {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                self.0.update(cx, |view, cx| {
                    div().whitespace_nowrap().line_clamp(1)
                        .child(view.render_handoff_menu("source", &self.1, window, cx))
                })
            }
        }

        for locale in [InterfaceLocale::Chinese, InterfaceLocale::English] {
            let mut app = TestAppContext::single();
            let (_, cx) = app.add_window_view(|window, cx| {
                let (_, events) = async_channel::unbounded();
                let workspace = cx.new(|cx| {
                    let mut view = Workspace::with_launch_options(RuntimeCommands::for_test(), events, window, cx, None);
                    view.locale = locale;
                    view
                });
                let menu = HandoffMenu {
                    target_kind: "antigravity".into(),
                    supplement: cx.new(|cx| RenameInput::new(String::new(), cx)),
                    brief_request: None,
                    brief: Some(serde_json::json!({
                        "markdown": "static preview",
                        "sourceBusy": true,
                        "warnings": [
                            locale.text("最后一条记录没能读全，最近的要求可能没带上。请先预览交接单，或在补充框里写下要交代的事。", "The last transcript record could not be read completely; the latest instruction may be missing. Preview the brief or add the instruction in the supplement box."),
                            locale.text("有内容没能读全，可能少带了要求；请预览交接单确认。", "Some transcript content could not be read; the brief may be missing a request. Preview the brief to check.")
                        ],
                        "coverageNotes": [format!("Provider ID {}", "a".repeat(160))]
                    })),
                    brief_snapshot: Some(("antigravity".into(), String::new())),
                    brief_debounce: None,
                    brief_timeout: None,
                    error: None,
                    pack_open: true,
                    preview_open: false,
                    _subscription: Subscription::new(|| {}),
                };
                NarrowPanel(workspace, menu)
            });
            cx.simulate_resize(size(px(310.), px(250.)));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let body = cx.debug_bounds("handoff-scroll").unwrap();
            let copy = cx.debug_bounds("handoff-copy").unwrap();
            let submit = cx.debug_bounds("handoff-submit").unwrap();
            assert!(body.size.width <= px(310.) && body.bottom() <= copy.top());
            assert!(copy.bottom() <= px(250.) && copy.right() <= px(310.), "{locale:?}: body={body:?}, submit={submit:?}, copy={copy:?}");
            assert!(submit.left() >= px(0.) && submit.right() <= copy.left());
            let first = cx.debug_bounds("handoff-warning-0").unwrap();
            let second = cx.debug_bounds("handoff-warning-1").unwrap();
            assert!(first.size.height > px(20.) && second.top() >= first.bottom());
            assert!(cx.debug_bounds("handoff-coverage-0").unwrap().bottom() > body.bottom());
            cx.simulate_event(ScrollWheelEvent {
                position: body.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-1500.))),
                ..Default::default()
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let note = cx.debug_bounds("handoff-coverage-0").unwrap();
            assert!(note.size.height > px(20.) && note.bottom() <= body.bottom() + px(1.));
            assert_eq!(copy, cx.debug_bounds("handoff-copy").unwrap());
            cx.simulate_click(copy.center(), Modifiers::none());
            cx.update(|_, cx| assert_eq!(cx.read_from_clipboard().and_then(|item| item.text()).as_deref(), Some("static preview")));
        }
    }

    #[test]
    fn copy_requires_the_runtime_brief_for_the_current_input_snapshot() {
        let brief = serde_json::json!({"markdown": "redacted"});
        let snapshot = ("codex".to_owned(), "先检查状态".to_owned());
        assert!(handoff_brief_ready(
            &brief,
            None,
            Some(&snapshot),
            "codex",
            "先检查状态"
        ));
        assert!(!handoff_brief_ready(
            &brief,
            None,
            Some(&snapshot),
            "codex",
            "先检查日志"
        ));
        assert!(!handoff_brief_ready(
            &brief,
            Some(42),
            Some(&snapshot),
            "codex",
            "先检查状态"
        ));
    }
}
