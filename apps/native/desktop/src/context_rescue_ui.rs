use super::*;

impl Workspace {
    // Keep the existing copy-only shortcut for context pressure in the footer.
    pub(super) fn footer_handoff_brief(
        &self,
        session: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dark = self.theme.effective() == AppTheme::Dark;
        let copy_session = session.to_owned();
        div()
            .id(SharedString::from(format!("footer-copy-handoff-{session}")))
            .flex_none()
            .px(px(6.))
            .py(px(1.5))
            .rounded(px(5.))
            .bg(rgba(0xff6b351f))
            .text_size(px(10.))
            .font_weight(FontWeight(600.))
            .text_color(rgb(if dark { 0xff9a73 } else { 0x9a3412 }))
            .whitespace_nowrap()
            .child(self.locale.text("交接摘要", "Handoff brief"))
            .children(footer_bounds_probe("handoff"))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.request_session_handoff(copy_session.clone(), cx);
                cx.stop_propagation();
            }))
    }
}

use super::codex_hud::{
    CacheDrop, CacheHeat, CacheTone, cache_percent, cache_time, cache_tokens, handoff_savings,
};

pub(super) enum CacheWarmFeedback {
    Pending(u64),
    Finished {
        refreshed: bool,
        detail: Option<String>,
        used: bool,
    },
}

pub(super) fn cache_pill(
    heat: CacheHeat,
    palette: &ThemePalette,
    label: impl Into<SharedString>,
) -> Div {
    let color = heat.tone().color(palette);
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(5.))
        .border_1()
        .border_color(rgba((color & 0xffffff00) | 0x26))
        .bg(rgba((color & 0xffffff00) | 0x11))
        .text_color(rgba(color))
        .text_size(px(10.))
        .whitespace_nowrap()
        .child(ui_text(label))
}

pub(super) fn card_heat_badge(
    node: &Value,
    palette: &ThemePalette,
    locale: InterfaceLocale,
    narrow: bool,
) -> Option<Div> {
    let heat = CacheHeat::from_value(&node["cacheHeat"]).filter(|heat| heat.large())?;
    let id = node["sessionId"].as_str()?;
    let mark = heat.tone().mark();
    let label = if narrow {
        mark.to_owned()
    } else {
        format!("{mark} {}", heat.hot_label(locale))
    };
    Some(cache_pill(heat, palette, label).ml(px(5.)).children(
        workspace_wiring::wiring_probe_bounds(format!("card-cache-heat-{id}")),
    ))
}

fn cache_decision(node: &Value, dismissed: Option<u64>) -> Option<(bool, Option<CacheHeat>)> {
    let heat = CacheHeat::from_value(&node["cacheHeat"]);
    if node["contextCardAlert"] == "critical" {
        return Some((true, heat));
    }
    let cold = heat.filter(|heat| heat.cold_since.is_some() && heat.cold_since != dismissed)?;
    Some((false, Some(cold)))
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
        let palette = self.theme_palette().workspace;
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

    fn cache_pack_list(&self) -> Div {
        let palette = self.theme_palette();
        let colors = palette.workspace;
        let locale = self.locale;
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgba(colors.line))
            .bg(rgba(colors.panel))
            .children([
                (
                    locale.text("会带走", "Take along"),
                    locale.text(
                        "当前改动文件、已定位的关键步骤和日志索引（约 4K）。",
                        "Changed files, key findings and next steps, and log indexes (about 4K).",
                    ),
                    CacheTone::Warm.color(palette),
                ),
                (
                    locale.text("会甩掉", "Leave behind"),
                    locale.text(
                        "过时的试错对话和旧文件全文。",
                        "Old trial-and-error messages and full copies of earlier files.",
                    ),
                    colors.muted,
                ),
                (
                    locale.text("不丢原卡", "Keep the original"),
                    locale.text(
                        "原卡完整留在左侧画布，随时可切回查阅。",
                        "The original card stays on the canvas at the left and remains available to revisit.",
                    ),
                    colors.accent,
                ),
            ].into_iter().map(|(label, detail, color)| {
                div().flex().items_start().gap(px(7.))
                    .child(div().flex_none().px(px(4.)).rounded(px(3.))
                        .text_color(rgba(color)).bg(rgba((color & 0xffffff00) | 0x12))
                        .font_weight(FontWeight::SEMIBOLD).child(ui_text(label)))
                    .child(div().min_w_0().text_color(rgba(colors.muted)).child(ui_text(detail)))
            }))
    }

    fn cache_rescue_button(
        &self,
        session: &str,
        area: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.read_only.is_some() {
            return None;
        }
        let busy = self.context_rescue_requests.contains_key(session);
        let label = if busy {
            self.locale.text("正在交接…", "Preparing handoff…")
        } else {
            self.locale
                .text("带摘要开新卡", "Start a card with summary")
        };
        let session = session.to_owned();
        Some(
            self.cache_action(
                format!("{area}-rescue-{session}"),
                label,
                true,
                window,
                cx,
                move |this, _, cx| this.request_context_rescue(&session, cx),
            )
            .when(busy, |button| button.opacity(0.65)),
        )
    }

    fn cache_pack_toggle(
        &self,
        session: &str,
        area: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let session = session.to_owned();
        let label = if self.context_pack_open.contains(&session) {
            self.locale.text("会带走什么？ ▾", "What comes along? ▾")
        } else {
            self.locale.text("会带走什么？ ›", "What comes along? ›")
        };
        self.cache_action(
            format!("{area}-cache-pack-{session}"),
            label,
            false,
            window,
            cx,
            move |this, _, cx| {
                if !this.context_pack_open.remove(&session) {
                    this.context_pack_open.insert(session.clone());
                }
                cx.notify();
            },
        )
    }

    pub(super) fn render_context_card_alert(
        &self,
        session: &str,
        node: &Value,
        action_bounds: &CardActionBounds,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.read_only.is_some() {
            return None;
        }
        let (critical, heat) =
            cache_decision(node, self.dismissed_cold_cache.get(session).copied())?;
        let palette = self.theme_palette();
        let colors = palette.workspace;
        let locale = self.locale;
        let tone = if critical {
            CacheTone::Expiring
        } else {
            CacheTone::Cold
        };
        let color = tone.color(palette);
        let cold = (!critical).then_some(heat).flatten();
        let title = if let Some(heat) = cold {
            match locale {
                InterfaceLocale::Chinese => format!("{} 缓存已冷", cache_tokens(heat.used)),
                InterfaceLocale::English => {
                    format!("{} context cache is cold", cache_tokens(heat.used))
                }
            }
        } else {
            locale
                .text(
                    "上下文快满了 · 已用 ≥85%",
                    "Context nearly full · ≥85% used",
                )
                .to_owned()
        };
        let continue_button = cold.and_then(|heat| heat.cold_since).map(|episode| {
            let session = session.to_owned();
            self.cache_action(
                format!("card-cache-continue-{session}"),
                locale.text("留在这继续聊", "Keep this card"),
                false,
                window,
                cx,
                move |this, _, cx| {
                    this.dismissed_cold_cache.insert(session.clone(), episode);
                    this.context_pack_open.remove(&session);
                    cx.notify();
                },
            )
        });
        let popover_has_rescue = self
            .footer_popovers
            .get(&window.window_handle())
            .is_some_and(|popup| {
                popup.menu == FooterMenu::Cache
                    && popup.session == session
                    && self.footer_popover_current(popup, window)
            })
            && CacheHeat::from_value(
                &self.live_agent_hud(session).unwrap_or(&node["codexHud"])["contextGuard"]["cache"],
            )
            .is_some_and(|heat| heat.drop != CacheDrop::None);
        let rescue = self.cache_rescue_button(session, "card", window, cx).map(|button| {
            // Reserve the same space while the open popover owns the action.
            button.when(popover_has_rescue, |mut button| {
                button.style().visibility = Some(Visibility::Hidden);
                button
            })
        });
        let pack = self.cache_pack_toggle(session, "card", window, cx);
        let measure = |button: Stateful<Div>| measure_card_action(button, action_bounds);
        Some(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .mx(px(8.))
                .my(px(4.))
                .px(px(10.))
                .py(px(7.))
                .gap(px(5.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgba((color & 0xffffff00) | 0x42))
                .bg(rgba(colors.panel_muted))
                .text_color(rgba(colors.text))
                .text_size(px(11.))
                .line_height(px(16.))
                .children(workspace_wiring::wiring_probe_bounds(format!(
                    "card-cache-decision-{session}"
                )))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(color))
                        .child(ui_text(title)),
                )
                .children(cold.map(|heat| self.cache_compare(heat)))
                .when(critical, |panel| {
                    panel.child(div().text_color(rgba(colors.muted)).child(ui_text(locale.text(
                "带摘要开新卡可以接着做，原卡完整保留在左侧。",
                "Continue on a new card with a summary. The original stays on the left.",
            ))))
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(5.))
                        .children(rescue.map(measure))
                        .children(continue_button.map(measure))
                        .child(measure(pack)),
                )
                .children(
                    self.context_pack_open
                        .contains(session)
                        .then(|| self.cache_pack_list()),
                ),
        )
    }

    fn cache_compare(&self, heat: CacheHeat) -> Div {
        let locale = self.locale;
        let colors = self.theme_palette().workspace;
        let used = cache_tokens(heat.used);
        let saved = handoff_savings(heat.used);
        let reread = match locale {
            InterfaceLocale::Chinese => format!("重读 {used}"),
            InterfaceLocale::English => format!("Reread {used}"),
        };
        let benefit = match locale {
            InterfaceLocale::Chinese => format!("省 {saved}% 重读 · 自动带走进度"),
            InterfaceLocale::English => {
                format!("{saved}% less rereading · Carries progress forward")
            }
        };
        let cell = |label: &str, title: String, detail: String, color| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w(px(108.))
                .p(px(6.))
                .rounded(px(5.))
                .border_1()
                .border_color(rgba(colors.line))
                .bg(rgba(colors.panel))
                .child(
                    div()
                        .text_color(rgba(colors.muted))
                        .child(ui_text(label.to_owned())),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgba(color))
                        .child(ui_text(title)),
                )
                .child(div().text_color(rgba(colors.muted)).child(ui_text(detail)))
        };
        div()
            .flex()
            .flex_wrap()
            .gap(px(5.))
            .child(cell(
                locale.text("留在这继续聊", "Keep this card"),
                reread,
                locale
                    .text("从头读取整段对话", "Read the full conversation again")
                    .into(),
                colors.text,
            ))
            .child(cell(
                locale.text("带摘要开新卡", "New card with summary"),
                locale.text("只读约 4K", "Read about 4K").into(),
                benefit,
                CacheTone::Warm.color(self.theme_palette()),
            ))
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
        let color = CacheTone::Warm.color(self.theme_palette());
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
        let palette = self.theme_palette();
        let colors = palette.workspace;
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
        let mut radar: Vec<_> = session_levels::nodes(&self.graph)
            .iter()
            .filter_map(|node| {
                let id = node["sessionId"].as_str()?;
                let heat = CacheHeat::from_value(&node["cacheHeat"]).filter(|heat| heat.large())?;
                let title = node["providerTitle"]
                    .as_str()
                    .or_else(|| node["title"].as_str())
                    .unwrap_or(id)
                    .replace(['\r', '\n', '\t'], " ");
                Some((id, title, heat))
            })
            .collect();
        radar.sort_by_key(|(id, _, heat)| (heat.urgency(), *id));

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
            .shadow(vec![
                popover_colors(palette.terminal != Theme::LIGHT).menu_shadow(),
            ])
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
                            .text_color(rgba(heat.tone().color(palette)))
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
        if !radar.is_empty() {
            panel = panel
                .child(div().font_weight(FontWeight::SEMIBOLD).child(ui_text(
                    locale.text("多卡热度雷达", "Cache heat across cards"),
                )))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .children(radar.into_iter().map(|(id, title, heat)| {
                            let id = id.to_owned();
                            let selected = id == session;
                            let key = format!("cache-radar-{id}");
                            let focus = window
                                .use_keyed_state(SharedString::from(key.clone()), cx, |_, cx| {
                                    cx.focus_handle().tab_stop(true)
                                })
                                .read(cx)
                                .clone();
                            let color = heat.tone().color(palette);
                            self.button(
                                div()
                                    .id(SharedString::from(key.clone()))
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .px(px(7.))
                                    .py(px(4.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(rgba(if selected {
                                        colors.accent_line
                                    } else {
                                        colors.line
                                    }))
                                    .bg(rgba(if selected {
                                        colors.accent_soft
                                    } else {
                                        colors.panel
                                    }))
                                    .hover(move |row| row.bg(rgba(colors.panel_muted)))
                                    .cursor_pointer()
                                    .children(workspace_wiring::wiring_probe_bounds(key))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_color(rgba(color))
                                            .child(heat.tone().mark()),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .overflow_hidden()
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(ui_text(title)),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .whitespace_nowrap()
                                            .text_color(rgba(color))
                                            .child(ui_text(format!(
                                                "{} · {}",
                                                cache_tokens(heat.used),
                                                heat.hot_label(locale)
                                            ))),
                                    ),
                                &focus,
                                move |this, window, cx| {
                                    this.dismiss_footer_popover(window, cx);
                                    if this.wiring.is_detached(&id) {
                                        this.focus_detached_card(&id, cx);
                                    } else {
                                        this.activate_session_card(&id, window, cx);
                                    }
                                },
                                cx,
                            )
                        })),
                );
        }
        if cache["manualWarmSupported"] == true
            && cache["manualWarmEnabled"] == true
            && heat.large()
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
                    .children((heat.cold_since.is_some()).then(|| self.cache_compare(heat)))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(5.))
                            .children(self.cache_rescue_button(session, "footer", window, cx))
                            .child(self.cache_pack_toggle(session, "footer", window, cx)),
                    )
                    .children(
                        self.context_pack_open
                            .contains(session)
                            .then(|| self.cache_pack_list()),
                    ),
            );
        }
        div().child(panel)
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
        let colors = self.theme_palette().workspace;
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
    use super::{cache_decision, cache_time, handoff_savings};
    use serde_json::json;

    #[test]
    fn cache_decision_prioritizes_pressure_and_dismisses_only_the_same_cold_episode() {
        let mut node = json!({"cacheHeat": {
            "usedTokens": 582_000, "timing": "estimate", "warm": false,
            "remainingSec": 0, "coldSinceMs": 100, "dropReason": "expired"
        }});
        assert!(cache_decision(&node, None).is_some_and(|decision| !decision.0));
        assert!(cache_decision(&node, Some(100)).is_none());
        node["cacheHeat"]["coldSinceMs"] = 200.into();
        assert!(cache_decision(&node, Some(100)).is_some());
        node["cacheHeat"]["usedTokens"] = 79_999.into();
        assert!(cache_decision(&node, None).is_none());
        node["cacheHeat"]["usedTokens"] = 582_000.into();
        node["cacheHeat"]["timing"] = "unknown".into();
        assert!(cache_decision(&node, None).is_none());
        node["contextCardAlert"] = "critical".into();
        assert!(cache_decision(&node, None).is_some_and(|decision| decision.0));
        assert_eq!(handoff_savings(582_000), 99);
        assert_eq!(handoff_savings(80_000), 95);
        assert_eq!(cache_time(42), "~45s");
        assert_eq!(cache_time(44), "~45s");
    }
}
