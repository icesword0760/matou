use super::footer_controls::{
    HandoffContentMode as Mode, HandoffMemory, HandoffMenu, HandoffPhase, HandoffSnapshot,
};
use super::*;

pub(super) const HANDOFF_AGENTS: [&str; 4] = ["codex", "antigravity", "dsh", "claude-code"];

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
        .max_h((height - px(110.)).max(px(80.)))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap(px(14.))
}

fn full_transcript_reason(
    locale: InterfaceLocale,
    capabilities: &Value,
    loading: bool,
) -> &'static str {
    match capabilities["fullTranscriptReason"].as_str() {
        Some("no-transcript") => locale.text(
            "没有可回查的单会话记录",
            "There is no individual transcript to look up",
        ),
        Some("compressed-transcript") => locale.text(
            "压缩会话暂不支持完整模式",
            "Full mode is unavailable for compressed transcripts",
        ),
        Some("database-transcript") => locale.text(
            "这条会话没有单文件记录",
            "This session has no standalone transcript file",
        ),
        Some("transcript-unreadable") => {
            locale.text("原会话暂时无法读取", "The source transcript cannot be read")
        }
        _ if loading => locale.text("正在检查原会话记录…", "Checking transcript availability…"),
        _ => locale.text("原会话暂时无法读取", "The source transcript cannot be read"),
    }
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
        self.popover_action(id, label, primary, true, None, window, cx, activate)
    }

    fn popover_action(
        &self,
        id: String,
        label: impl Into<SharedString>,
        primary: bool,
        enabled: bool,
        keep_focus: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
        activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Stateful<Div> {
        let palette = self.popover_workspace_palette();
        let button = div()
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
            .debug_selector(|| id.clone())
            .children(workspace_wiring::wiring_probe_bounds(id.clone()))
            .child(ui_text(label));
        if !enabled {
            return button.opacity(0.55);
        }
        let focus = window
            .use_keyed_state(SharedString::from(id), cx, |_, cx| {
                cx.focus_handle().tab_stop(true)
            })
            .read(cx)
            .clone();
        let button = button.cursor_pointer().hover(move |style| {
            if primary {
                style.opacity(0.88)
            } else {
                style.bg(rgba(palette.panel_muted))
            }
        });
        if let Some(editor_focus) = keep_focus {
            // A mouse click on a mode or target should leave native IME preedit in place.
            return self
                .focus_control(button, &focus)
                .capture_any_mouse_down(move |event: &MouseDownEvent, window, _| {
                    if event.button == MouseButton::Left && editor_focus.is_focused(window) {
                        window.prevent_default();
                    }
                })
                .on_click(cx.listener(move |this, _, window, cx| activate(this, window, cx)));
        }
        self.button(button, &focus, activate, cx)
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
            .whitespace_normal()
            .line_clamp(usize::MAX)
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

    fn handoff_agent(kind: &str) -> &'static str {
        match kind {
            "codex" => "Codex",
            "antigravity" => "Antigravity",
            "dsh" => "DSH",
            _ => "Claude Code",
        }
    }

    pub(super) fn select_handoff_target(
        &mut self,
        kind: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handoff) = self.handoff_menu_mut(window) else {
            return;
        };
        handoff.target_menu = None;
        if handoff.editing_locked() || handoff.target_kind == kind {
            cx.notify();
            return;
        }
        handoff.target_kind = kind.to_owned();
        if handoff.source_kind == kind && matches!(kind, "claude-code" | "codex") {
            if !handoff.native_resume() {
                handoff.content_mode = Mode::Brief;
            }
            self.request_handoff_capabilities(window, cx);
        }
        self.schedule_footer_handoff_brief(window, cx);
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

    pub(super) fn handoff_block_reason(
        &self,
        source: &str,
        handoff: &HandoffMenu,
        window: &Window,
    ) -> Option<&'static str> {
        let locale = self.locale;
        if self
            .detached_session_for_window(window.window_handle())
            .is_some()
            || self.wiring.is_detached(source)
        {
            Some(locale.text("请在主窗口交接。", "Open handoff in the main window."))
        } else if self.read_only.is_some() {
            Some(locale.text(
                "当前是只读恢复模式，无法创建目标卡。",
                "The database is in read-only recovery mode.",
            ))
        } else if handoff.origin_canvas_id.is_none()
            || handoff.origin_canvas_id.as_deref() != self.active_scene_id()
        {
            Some(locale.text(
                "画布已切换，请回到原卡再交接。",
                "Return to the original canvas to hand off this card.",
            ))
        } else if self
            .hud_node(source)
            .is_some_and(|node| !node["archivedAt"].is_null())
            || (self.graph.is_object() && self.hud_node(source).is_none())
        {
            Some(locale.text(
                "原卡已归档或离开当前画布，仍可复制已有预览。",
                "The source card was archived or moved. You can still copy the current preview.",
            ))
        } else {
            None
        }
    }

    fn handoff_modes(
        &self,
        handoff: &HandoffMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.locale;
        let colors = self.popover_workspace_palette();
        let muted = rgba(colors.muted);
        let full_available = handoff.capabilities["fullTranscript"] == true;
        let compact = window.viewport_size().width < px(440.);
        let hint = match handoff.content_mode {
            Mode::Brief => locale.text(
                "先发目标、最新要求和进度，细节可回查。",
                "Send the goal, latest request and progress. Details can be looked up.",
            ),
            Mode::Recent => locale.text(
                "交接单也会附上最近几轮对话。",
                "Include recent turns in the brief.",
            ),
            Mode::Full => locale.text(
                "先在本机读取完整对话，耗时更长。",
                "Read the full conversation on this device first. This takes longer.",
            ),
        };
        let buttons = [
            (Mode::Brief, "brief", locale.text("只带要点", "Key points")),
            (Mode::Recent, "recent", locale.text("最近几轮", "Recent")),
            (Mode::Full, "full", locale.text("完整对话", "Full chat")),
        ]
        .into_iter()
        .map(|(mode, id, label)| {
            self.popover_action(
                format!("footer-handoff-mode-{id}"),
                label,
                mode == handoff.content_mode,
                !handoff.editing_locked() && (mode != Mode::Full || full_available),
                Some(handoff.supplement.read(cx).focus.clone()),
                window,
                cx,
                move |this, window, cx| {
                    let Some(handoff) = this.handoff_menu_mut(window).filter(|handoff| {
                        !handoff.editing_locked()
                            && handoff.content_mode != mode
                            && (mode != Mode::Full
                                || handoff.capabilities["fullTranscript"] == true)
                    }) else {
                        return;
                    };
                    handoff.content_mode = mode;
                    handoff.mode_fell_back = false;
                    cx.default_global::<HandoffMemory>().mode = mode;
                    this.schedule_footer_handoff_brief(window, cx);
                },
            )
            .flex_1()
            .min_w_0()
            .flex()
            .justify_center()
            .border_0()
            .px(px(0.))
            .py(px(5.))
            .text_size(px(if compact { 11. } else { 13. }))
            .font_weight(FontWeight::MEDIUM)
            .bg(if mode == handoff.content_mode {
                rgba(colors.panel)
            } else {
                rgba(0)
            })
            .when(mode == handoff.content_mode, |el| {
                el.shadow(vec![shadow(0x000000, 0.12, 1., 3.)])
            })
        })
        .collect::<Vec<_>>();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .gap(px(10.))
                    .when(compact, |row| row.flex_col())
                    .when(!compact, |row| row.items_center())
                    .child(ui_text(locale.text("交接上下文", "Context")))
                    .child(
                        div()
                            .flex()
                            .when(!compact, |bar| bar.flex_1())
                            .rounded(px(8.))
                            .p(px(3.))
                            .bg(rgba((colors.muted & 0xffffff00) | 0x1a))
                            .children(buttons),
                    ),
            )
            .child(handoff_paragraph(hint).text_size(px(12.)).text_color(muted))
            .children((!full_available).then(|| {
                let reason = full_transcript_reason(
                    locale,
                    &handoff.capabilities,
                    handoff.capability_request.is_some(),
                );
                let message = if handoff.mode_fell_back {
                    format!(
                        "{} · {reason}",
                        locale.text("已切回只带要点", "Switched to key points")
                    )
                } else {
                    reason.to_owned()
                };
                handoff_paragraph(&message)
                    .text_color(muted)
                    .debug_selector(|| "handoff-full-disabled-reason".into())
            }))
    }

    pub(super) fn handoff_panel(
        &self,
        popup: &FooterPopover,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        if let Some(handoff) = &popup.handoff {
            return self.render_handoff_menu(&popup.session, handoff, window, cx);
        }
        let colors = self.popover_workspace_palette();
        div()
            .p(px(10.))
            .rounded(px(9.))
            .border_1()
            .border_color(rgba(colors.line))
            .bg(rgba(colors.panel))
            .text_color(rgba(colors.text))
            .text_size(px(11.))
            .whitespace_nowrap()
            .child(ui_text(
                self.locale
                    .text("请在主窗口交接", "Open handoff in the main window"),
            ))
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
        let brief = handoff
            .brief_snapshot
            .as_ref()
            .map_or(&Value::Null, |snapshot| &snapshot.brief);
        let inputs = handoff.inputs(locale, self.runtime_generation, cx);
        let matching = inputs
            .as_ref()
            .and_then(|inputs| handoff.matching_snapshot(inputs));
        let block_reason = self.handoff_block_reason(source_session, handoff, window);
        let operation = handoff.operation.as_ref();
        let locked = handoff.editing_locked();
        let source_kind = handoff.source_kind.as_str();
        let target_kind = handoff.target_kind.as_str();
        let native_resume = handoff.native_resume();
        let source_label = Self::handoff_agent(source_kind);
        let target_label = Self::handoff_agent(target_kind);
        let dark = self.wiring_dark();
        let compact = window.viewport_size().width < px(440.);
        let redaction_count = if native_resume { 0 } else { brief["redactionCount"].as_u64().unwrap_or_default() };
        let source_busy = brief["sourceBusy"] == true;
        let messages = |key: &str| brief[key].as_array().into_iter().flatten().filter_map(Value::as_str);
        let width = (window.viewport_size().width - px(16.)).clamp(px(220.), px(510.));
        let height = (window.viewport_size().height - px(42.)).clamp(px(170.), px(610.));
        let source_turns = brief["turnCount"]
            .as_u64()
            .filter(|turns| *turns > 0)
            .map(|turns| format!("{turns} {}", locale.text("轮", "turns")));
        let context = brief["contextPercent"]
            .as_f64()
            .map(|percent| format!("{percent:.0}%"));

        let metadata = [source_turns, context]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
        let editor = handoff.supplement.read(cx).focus.clone();
        let trigger_id = "footer-handoff-target";
        let focus = window
            .use_keyed_state(trigger_id, cx, |_, cx| cx.focus_handle().tab_stop(true))
            .read(cx)
            .clone();
        let trigger = div()
            .id(trigger_id)
            .group(trigger_id)
            .relative()
            .flex()
            .items_center()
            .gap(px(7.))
            .py(px(9.))
            .debug_selector(|| trigger_id.into())
            .children(workspace_wiring::wiring_probe_bounds(trigger_id.into()))
            .child(Self::session_artwork(
                target_kind,
                if compact { 17. } else { 26. },
                dark,
            ))
            .child(ui_text(target_label))
            .child(
                icon(
                    "chevron-down",
                    16.,
                    rgba(if handoff.target_menu.is_some() {
                        colors.accent
                    } else {
                        colors.text
                    }),
                )
                .when(!locked, |icon| {
                    icon.group_hover(trigger_id, move |style| {
                        style.text_color(rgba(colors.accent))
                    })
                }),
            )
            .when(handoff.target_menu.is_some(), |el| {
                el.text_color(rgba(colors.accent))
            });
        let trigger = if locked {
            trigger.opacity(0.55)
        } else {
            self.focus_control(trigger, &focus)
                .cursor_pointer()
                .hover(move |style| style.text_color(rgba(colors.accent)))
                .capture_any_mouse_down(move |_, window, _| {
                    if editor.is_focused(window) {
                        window.prevent_default();
                    }
                })
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(handoff) = this.handoff_menu_mut(window) {
                        handoff.target_menu = HANDOFF_AGENTS
                            .iter()
                            .position(|&kind| kind == handoff.target_kind);
                        cx.notify();
                    }
                }))
        };
        let route = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .text_size(px(if compact { 12. } else { 16. }))
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .child(Self::session_artwork(
                        source_kind,
                        if compact { 17. } else { 26. },
                        dark,
                    ))
                    .child(
                        div().flex().flex_col().child(ui_text(source_label)).child(
                            div()
                                .text_color(rgba(colors.muted))
                                .font_weight(FontWeight::NORMAL)
                                .text_size(px(12.))
                                .h(px(17.))
                                .child(ui_text(metadata)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .max_w(px(78.))
                    .mx(px(5.))
                    .child(div().flex_1().h(px(1.)).bg(rgba(colors.faint)))
                    .child(icon("chevron-right", 14., rgba(colors.faint)).ml(px(-10.))),
            )
            .child(trigger);
        let mut body = handoff_scroll_body(height)
            .child(route)
            .child(div().flex_none().child(handoff.supplement.clone()));
        if native_resume {
            body = body.child(
                div().id("footer-handoff-native-preview")
                    .flex_none().flex().flex_col().gap(px(4.)).p(px(7.)).rounded(px(6.))
                    .bg(rgba(colors.panel_muted))
                    .child(handoff_paragraph(locale.text("续原会话 · 零复制", "Resume conversation · Zero copy"))
                        .font_weight(FontWeight::SEMIBOLD)
                        .debug_selector(|| "handoff-native-resume".into()))
                    .child(handoff_paragraph(locale.text(
                        "从此处开新卡，原卡之后的新消息不会自动同步。",
                        "Start a new card here. Later messages on the original card do not sync.",
                    )).text_color(rgba(colors.muted)))
                    .child(handoff_paragraph(locale.text(
                        "原会话完整历史（原生恢复）+ 你的补充",
                        "Full conversation history (native resume) + your instructions",
                    )))
                    .child(handoff_paragraph(locale.text(
                        "补充按原文发送，未经脱敏。",
                        "Your instructions are sent verbatim, without redaction.",
                    )).text_color(rgba(colors.muted))),
            );
        } else {
            body = body.child(self.handoff_modes(handoff, window, cx));
            if matches!(source_kind, "claude-code" | "codex")
                && target_kind == source_kind && handoff.error.is_none()
                && let Some(reason) = handoff.capabilities["nativeResumeReason"].as_str()
            {
                body = body.child(handoff_paragraph(super::workspace_wiring::handoff_reason(locale, reason))
                    .text_color(rgba(colors.muted)));
            }
        }

        if !native_resume && messages("warnings").next().is_some() {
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

        let preview_open = !native_resume && handoff.preview_open;
        let confirm = handoff.needs_confirmation;
        let needs_preview = matching.is_none() || confirm;
        let preview_label = if confirm || (needs_preview && brief.is_object()) {
            locale.text("重新预览", "Preview again")
        } else if preview_open {
            locale.text("预览交接单 ▾", "Preview brief ▾")
        } else {
            locale.text("预览交接单 ›", "Preview brief ›")
        };
        let toggle_preview = self.cache_action(
            "footer-handoff-preview-toggle".into(),
            preview_label,
            false,
            window,
            cx,
            move |this, window, cx| {
                let locale = this.locale;
                let generation = this.runtime_generation;
                let Some(handoff) = this.handoff_menu_mut(window) else {
                    return;
                };
                let ready = handoff
                    .inputs(locale, generation, cx)
                    .as_ref()
                    .and_then(|inputs| handoff.matching_snapshot(inputs))
                    .is_some();
                let confirmed = handoff.needs_confirmation;
                handoff.preview_open = needs_preview || !handoff.preview_open;
                if ready && confirmed && !handoff.editing_locked() {
                    handoff.needs_confirmation = false;
                    handoff.error = None;
                } else if !ready && handoff.brief_request.is_none() && !handoff.editing_locked() {
                    this.request_footer_handoff_brief(None, window, cx);
                }
                cx.notify();
            },
        );
        if !native_resume {
            let files = brief["modifiedFileCount"].as_u64().unwrap_or_default();
            let tools = brief["recentToolCount"].as_u64().unwrap_or_default();
            let turns = brief["includedTurns"].as_u64().unwrap_or_default();
            let chars = Self::handoff_chars(brief["estimatedChars"].as_u64().unwrap_or_default());
            let summary = if !brief.is_object() {
                locale.text("交接单", "Brief").to_owned()
            } else {
                match locale {
                    InterfaceLocale::Chinese => format!("{turns} 轮 · {files} 个文件 · {tools} 次工具调用 · {chars}"),
                    InterfaceLocale::English => format!("{turns} turns · {files} files · {tools} tool calls · {chars}"),
                }
            };
            body = body.child(div().flex_none().flex().items_center().justify_between().flex_wrap()
                .rounded(px(9.)).px(px(11.)).py(px(7.)).text_size(px(12.))
                .bg(rgba((colors.muted & 0xffffff00) | 0x10))
                .child(div().text_color(rgba(colors.muted)).child(ui_text(summary)))
                .child(toggle_preview.border_0().bg(rgba(0)).text_color(rgba(colors.accent))
                    .text_size(px(13.)).px(px(0.))));
            if source_busy || messages("coverageNotes").next().is_some() {
                body = body.child(div().flex_none().flex().items_start().gap(px(8.))
                    .rounded(px(9.)).p(px(11.)).text_size(px(12.))
                    .bg(rgba(if dark { 0xffb34a1c } else { 0xfff7ebff }))
                    .text_color(rgb(if dark { 0xffcd83 } else { 0x80511d }))
                    .child(ui_text("ⓘ"))
                    .child(div().min_w_0().flex_1().flex().flex_col().gap(px(3.))
                        .children(source_busy.then(|| handoff_paragraph(locale.text(
                            "原卡仍在运行，这次只交接已读取的内容。",
                            "The source is still running. Only content read so far is included.",
                        ))))
                        .children(messages("coverageNotes").enumerate().map(|(index, message)|
                            handoff_paragraph(message).debug_selector(|| format!("handoff-coverage-{index}"))
                        ))));
            }
        }
        if preview_open {
            let markdown = brief["markdown"].as_str().unwrap_or_else(|| {
                if handoff.brief_request.is_some() {
                    locale.text("正在准备交接单…", "Preparing the handoff brief…")
                } else {
                    locale.text("请重新预览交接单。", "Preview the handoff brief again.")
                }
            });
            let mut preview = div()
                .id("footer-handoff-preview")
                .flex_none()
                .flex()
                .flex_col()
                .min_w_0()
                .p(px(7.))
                .rounded(px(6.))
                .bg(rgba(colors.panel_muted))
                .text_size(px(10.));
            if brief["markdown"].is_string() {
                preview = preview
                    .child(
                        handoff_paragraph(
                            locale.text("交接单正文已脱敏", "Handoff brief text is redacted"),
                        )
                        .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        handoff_paragraph(locale.text(
                            "回查会读取原始记录",
                            "Looking up details reads the original transcript",
                        ))
                        .text_color(rgba(colors.muted))
                        .mb(px(5.)),
                    );
            }
            let mut lines = markdown.trim_end_matches('\n').split('\n').peekable();
            while let Some(line) = lines.next() {
                // Separate line elements keep paragraph boundaries on both text backends.
                preview = preview.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .min_h(px(12.))
                        .flex_none()
                        .whitespace_normal()
                        .line_clamp(usize::MAX)
                        .when(lines.peek().is_none(), |line| {
                            line.debug_selector(|| "handoff-preview-last-line".into())
                        })
                        .child(ui_text(line.to_owned())),
                );
            }
            body = body.child(preview);
        }


        let same_agent = source_kind == target_kind;
        let phase = operation.map(|operation| operation.phase);
        let retry = matches!(
            phase,
            Some(HandoffPhase::CardCreated | HandoffPhase::Failed)
        );
        let can_submit = handoff.can_submit()
            && (phase == Some(HandoffPhase::CardCreated)
                || ((matching.is_some() || (native_resume && inputs.is_some())) && block_reason.is_none()))
            && !self.context_rescue_requests.contains_key(source_session);
        let main_label = match phase {
            Some(HandoffPhase::Submitting) => locale
                .text("正在创建目标卡…", "Creating target card…")
                .to_owned(),
            Some(HandoffPhase::Delivering) => locale.text("正在送达…", "Delivering…").to_owned(),
            Some(HandoffPhase::Uncertain) => {
                locale.text("可能已送达", "Possibly delivered").to_owned()
            }
            _ if retry => locale.text("重试", "Retry").to_owned(),
            _ if native_resume => locale.text("续原会话", "Resume conversation").to_owned(),
            _ if same_agent => match locale {
                InterfaceLocale::Chinese => format!("开一张新 {target_label} 卡"),
                InterfaceLocale::English => format!("Start a new {target_label} card"),
            },
            _ => match locale {
                InterfaceLocale::Chinese => format!("交给 {target_label} →"),
                InterfaceLocale::English => format!("Hand off to {target_label}"),
            },
        };
        let main = self
            .popover_action(
                "footer-handoff-submit".into(),
                main_label,
                true,
                can_submit,
                None,
                window,
                cx,
                |this, window, cx| this.submit_footer_handoff(window, cx),
            )
            .min_w_0()
            .flex_shrink()
            .whitespace_normal()
            .line_clamp(usize::MAX)
            .border_0().rounded(px(9.)).py(px(if compact { 5. } else { 9. }))
            .px(px(if compact { 7. } else { 16. })).text_size(px(if compact { 11. } else { 14. }))
            .bg(rgba(if skin.is_custom { skin.popover_primary_bg() } else { 0x1666ecff }))
            .text_color(rgba(if skin.is_custom { skin.popover_primary_text() } else { 0xffffffff }))
            .debug_selector(|| "handoff-submit".into());

        let copy_id = matching
            .and_then(HandoffSnapshot::brief_id)
            .map(str::to_owned);
        let can_copy = handoff.can_copy() && if native_resume {
            inputs.as_ref().is_some_and(|inputs| inputs.supplement.is_some())
        } else {
            copy_id.is_some()
        };
        let copy = self
            .popover_action(
                "footer-handoff-copy".into(),
                if native_resume {
                    locale.text("仅复制补充", "Copy instructions only")
                } else if handoff
                    .brief_request
                    .as_ref()
                    .is_some_and(|request| request.copy_id.is_some())
                {
                    locale.text("正在核对…", "Checking…")
                } else {
                    locale.text("仅复制交接单", "Copy brief")
                },
                false,
                can_copy,
                None,
                window,
                cx,
                move |this, window, cx| {
                    if native_resume {
                        if let Some(text) = this.handoff_menu(window)
                            .filter(|handoff| handoff.native_resume() && handoff.can_copy())
                            .and_then(|handoff| handoff.inputs(this.locale, this.runtime_generation, cx))
                            .and_then(|inputs| inputs.supplement)
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    } else if let Some(id) = &copy_id {
                        this.request_footer_handoff_brief(Some(id.clone()), window, cx);
                    }
                },
            )
            .rounded(px(9.)).py(px(if compact { 4. } else { 8. }))
            .px(px(if compact { 6. } else { 15. })).text_size(px(if compact { 11. } else { 14. }))
            .font_weight(FontWeight::NORMAL)
            .debug_selector(|| "handoff-copy".into());

        let status = match phase {
            Some(HandoffPhase::CardCreated | HandoffPhase::NotSent) if native_resume => Some(locale.text(
                "目标卡已创建，首轮未发送。",
                "Target card created. The first message was not sent.",
            )),
            Some(HandoffPhase::CardCreated) => Some(locale.text(
                "目标卡已创建，交接单未发送。",
                "Target card created. The brief was not sent.",
            )),
            Some(HandoffPhase::Uncertain)
                if operation.and_then(|op| op.target.as_ref()).is_some() =>
            {
                Some(locale.text(
                    "消息可能已送达，请打开目标卡核对。",
                    "The message may have arrived. Open the target card to check.",
                ))
            }
            Some(HandoffPhase::Uncertain) => Some(locale.text(
                "交接单可能已送达，正在等待目标卡信息。",
                "The brief may have arrived. Target card details are pending.",
            )),
            Some(HandoffPhase::Failed) => Some(locale.text("交接失败", "Handoff failed")),
            _ => None,
        };
        let open_target = operation
            .filter(|op| {
                matches!(
                    op.phase,
                    HandoffPhase::CardCreated | HandoffPhase::NotSent | HandoffPhase::Uncertain
                ) || (op.waits_for_codex_startup() && op.phase == HandoffPhase::Delivering)
            })
            .and_then(|op| op.target.clone())
            .map(|target| {
                self.cache_action(
                    "footer-handoff-open-target".into(),
                    if phase == Some(HandoffPhase::Uncertain) {
                        locale.text("打开目标卡核对", "Open target card to check")
                    } else {
                        locale.text("打开目标卡", "Open target card")
                    },
                    true,
                    window,
                    cx,
                    move |this, window, cx| this.open_handoff_target(&target, window, cx),
                )
            });
        // Keep action buttons fixed while the status and long preview share one scroll area.
        // Put failures near the top so they remain visible when the preview is long.
        let status_row = div()
            .id("handoff-status")
            .flex_none()
            .max_h(px(52.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(3.))
            .children(status.map(handoff_paragraph))
            .children(block_reason.map(handoff_paragraph))
            .children(handoff.error.as_deref().map(handoff_paragraph));

        div()
            .relative().w(width)
            .max_h(height)
            .flex()
            .flex_col()
            .gap(px(if compact { 8. } else { 17. }))
            .p(px(if compact { 10. } else { 23. }))
            .rounded(px(17.))
            .border_1()
            .border_color(rgba(colors.line))
            .bg(rgba(colors.panel))
            .text_color(rgba(colors.text))
            .text_size(px(if compact { 11. } else { 14. })).font_weight(FontWeight::NORMAL)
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
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(if compact { 15. } else { 21. })).child(ui_text(locale.text("交接当前现场", "Handoff session"))))
                            .child(div().text_size(px(13.)).text_color(rgba(colors.muted)).child(ui_text(locale.text("保留原卡 · 同目录", "Keep original · Same folder"))))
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
                        }).border_0().bg(rgba(0)).text_color(rgba(colors.muted)).text_size(px(20.)),
                    ),
            )
            .when(status.is_some() || block_reason.is_some() || handoff.error.is_some(), |panel| panel.child(status_row))
            .child(body)
            .children(open_target)
            .child(
                div()
                    .flex_none()
                    .flex()
                    .justify_end()
                    .items_center()
                    .gap(px(9.))
                    .child(copy)
                    .child(main),
            )
            .children(handoff.target_menu.map(|highlight| {
                self.handoff_target_menu(handoff, highlight, compact, height, cx)
            }))
    }

    // The footer already draws in a deferred layer. Keep this menu outside the
    // scrolling body so it can extend over the preview and fixed actions.
    fn handoff_target_menu(
        &self,
        handoff: &HandoffMenu,
        highlight: usize,
        compact: bool,
        height: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        let colors = self.popover_workspace_palette();
        let skin = self.skin();
        let dark = self.wiring_dark();
        let locale = self.locale;
        let target_kind = handoff.target_kind.as_str();
        let source_kind = handoff.source_kind.as_str();
        let menu = div()
            .absolute()
            .right(px(if compact { 10. } else { 23. }))
            .top(
                (height - px(165.))
                    .min(px(if compact { 97. } else { 140. }))
                    .max(px(0.)),
            )
            .w(px(210.))
            .p(px(5.))
            .rounded(px(12.))
            .occlude()
            .bg(rgba(colors.panel | 0xff))
            .border_1()
            .border_color(rgba(colors.line))
            .shadow(vec![skin_popover_colors(skin).menu_shadow()])
            .on_any_mouse_down(|_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .children(HANDOFF_AGENTS.into_iter().enumerate().map(|(idx, kind)| {
                let selected = kind == target_kind;
                let id = format!("footer-handoff-target-{kind}");
                div()
                    .id(SharedString::from(id.clone()))
                    .relative()
                    .debug_selector(|| id.clone())
                    .children(workspace_wiring::wiring_probe_bounds(id))
                    .flex()
                    .items_center()
                    .h(px(37.))
                    .px(px(10.))
                    .gap(px(9.))
                    .text_size(px(14.))
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(highlight == idx, |el| el.bg(rgba(colors.accent_soft)))
                    .when(selected, |el| el.text_color(rgba(colors.accent)))
                    .hover(move |style| style.bg(rgba((colors.accent & 0xffffff00) | 0x22)))
                    .child(Self::session_artwork(kind, 19., dark))
                    .child(ui_text(Self::handoff_agent(kind)))
                    .children((kind == source_kind).then(|| {
                        div()
                            .text_size(px(11.))
                            .text_color(rgba(colors.muted))
                            .child(ui_text(locale.text("新卡", "New")))
                    }))
                    .children(selected.then(|| div().absolute().right(px(10.)).child(ui_text("✓"))))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_handoff_target(kind, window, cx);
                        cx.stop_propagation();
                    }))
            }));
        div()
            .absolute()
            .inset_0()
            .occlude()
            .on_any_mouse_down(cx.listener(|this, _, window, cx| {
                window.prevent_default();
                if let Some(handoff) = this.handoff_menu_mut(window) {
                    handoff.target_menu = None;
                }
                cx.stop_propagation();
                cx.notify();
            }))
            .child(menu)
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
mod tests {
    use super::*;
    use crate::theme_tokens::ThemePreference;
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::json;

    struct Panel(Entity<Workspace>);

    impl Render for Panel {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |view, cx| {
                div().whitespace_nowrap().line_clamp(1).children(
                    view.footer_popovers
                        .get(&window.window_handle())
                        .map(|popup| view.handoff_panel(popup, window, cx)),
                )
            })
        }
    }

    fn open_handoff(
        app: &mut TestAppContext,
        commands: RuntimeCommands,
        locale: InterfaceLocale,
        theme: ThemePreference,
    ) -> (Entity<Panel>, &mut VisualTestContext) {
        open_handoff_for(app, commands, locale, theme, None)
    }

    fn open_handoff_for<'a>(
        app: &'a mut TestAppContext,
        commands: RuntimeCommands,
        locale: InterfaceLocale,
        theme: ThemePreference,
        source_kind: Option<&'static str>,
    ) -> (Entity<Panel>, &'a mut VisualTestContext) {
        app.add_window_view(|window, cx| {
            let (_, events) = async_channel::unbounded();
            let view = cx.new(|cx| {
                let mut view = Workspace::with_launch_options(commands, events, window, cx, None);
                view.locale = locale;
                view.theme.set_preference(theme);
                view.skins = SkinManager::new(view.theme.effective());
                view.order = vec!["source".into()];
                if let Some(source_kind) = source_kind {
                    view.graph = json!({"nodes":[{"sessionId":"source", "currentMode":source_kind}]});
                }
                view.hierarchy = Some(serde_json::from_value(json!({
                    "scene": {"id":"canvas","taskId":"task","name":"Canvas","mode":"canvas",
                        "sortKey":"1","titlePinned":false,"layoutRevision":0,"createdAt":0,"updatedAt":0},
                    "navigation": {"windowId":"main","taskByWorkspace":{},"sceneByTask":{},"sessionByScene":{}}
                })).unwrap());
                view.toggle_footer_popover(FooterMenu::Handoff, window, cx);
                if let Some(source_kind) = source_kind {
                    let handoff = view.handoff_menu_mut(window).unwrap();
                    handoff.target_kind = source_kind.into();
                    handoff.capabilities = json!({"nativeResume":true, "fullTranscript":true});
                    handoff.clear_brief_request();
                }
                view
            });
            Panel(view)
        })
    }

    fn brief(id: &str, target: &str, mode: Mode, markdown: &str) -> Value {
        json!({"briefId": id, "sessionId": "source", "sourceKind": "claude-code", "targetKind": target,
            "contentMode": mode, "markdown": markdown,
            "capabilities": {"nativeResume": false, "fullTranscript": true}})
    }

    fn receive(
        view: &mut Workspace,
        kind: &str,
        id: u64,
        result: Value,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        view.receive_wiring_reply(kind, id, &json!({"result": result}), window, cx);
    }

    #[::core::prelude::v1::test]
    fn cache_time_uses_readable_units() {
        assert_eq!(cache_time(42), "~45s");
        assert_eq!(cache_time(44), "~45s");
    }

    #[::core::prelude::v1::test]
    fn handoff_messages_wrap_and_preview_last_line_scrolls_at_310px() {
        for (locale, theme) in [
            (InterfaceLocale::Chinese, ThemePreference::Light),
            (InterfaceLocale::Chinese, ThemePreference::Dark),
            (InterfaceLocale::English, ThemePreference::Light),
            (InterfaceLocale::English, ThemePreference::Dark),
        ] {
            let mut app = TestAppContext::single();
            let (commands, _drain) = RuntimeCommands::recording_for_test();
            let (panel, cx) = open_handoff(&mut app, commands, locale, theme);
            cx.update(|window, cx| panel.update(cx, |panel, cx| panel.0.update(cx, |view, cx| {
                let handoff = view.handoff_menu_mut(window).unwrap();
                let request_id = handoff.brief_request.as_ref().unwrap().id;
                handoff.preview_open = true;
                let mut reply = brief("narrow", "claude-code", Mode::Brief, &format!(
                    "# Handoff

{}
{}",
                    "Read this paragraph. 阅读这条交接记录。
".repeat(22),
                    locale.text("这是预览最后一行。", "The last line of the preview.")
                ));
                reply["warnings"] = json!([
                    locale.text("最后一条记录没能读全，最近的要求可能没带上。请先预览交接单，或在补充框里写下要交代的事。", "The last transcript record could not be read completely; the latest instruction may be missing. Preview the brief or add the instruction in the supplement box."),
                    locale.text("有内容没能读全，可能少带了要求；请预览交接单确认。", "Some transcript content could not be read; the brief may be missing a request. Preview the brief to check."),
                ]);
                receive(view, "sessionHandoffBriefResult", request_id, reply, window, cx);
            })));
            cx.simulate_resize(size(px(310.), px(250.)));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let body = cx.debug_bounds("handoff-scroll").unwrap();
            let copy = cx.debug_bounds("handoff-copy").unwrap();
            let submit = cx.debug_bounds("handoff-submit").unwrap();
            assert!(body.size.width < px(310.) && body.bottom() <= copy.top());
            assert!(copy.bottom() <= px(250.) && copy.right() <= px(310.), "{locale:?}: body={body:?}, submit={submit:?}, copy={copy:?}");
            assert!(copy.left() >= px(0.) && copy.right() <= submit.left() && submit.right() <= px(310.));
            for control in [
                "handoff-supplement-count",
                "footer-handoff-mode-brief",
                "footer-handoff-mode-recent",
                "footer-handoff-mode-full",
            ] {
                assert!(
                    cx.debug_bounds(control).unwrap().right() <= body.right(),
                    "{control}"
                );
            }
            let first = cx.debug_bounds("handoff-warning-0").unwrap();
            let second = cx.debug_bounds("handoff-warning-1").unwrap();
            assert!(first.size.height > px(20.) && second.top() >= first.bottom());
            assert!(
                cx.debug_bounds("handoff-preview-last-line")
                    .unwrap()
                    .bottom()
                    > body.bottom()
            );
            cx.simulate_event(ScrollWheelEvent {
                position: body.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-2400.))),
                ..Default::default()
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let last = cx.debug_bounds("handoff-preview-last-line").unwrap();
            assert!(
                last.top() >= body.top() && last.bottom() <= body.bottom() + px(1.),
                "{locale:?}: last={last:?}, body={body:?}"
            );
            assert_eq!(copy, cx.debug_bounds("handoff-copy").unwrap());
        }
    }

    #[::core::prelude::v1::test]
    fn claude_native_handoff_copies_the_draft_and_can_fall_back_at_310px() {
        exercise_native_handoff_at_310px("claude-code", "codex");
    }

    #[::core::prelude::v1::test]
    fn codex_native_handoff_copies_the_draft_and_can_fall_back_at_310px() {
        exercise_native_handoff_at_310px("codex", "claude-code");
    }

    fn exercise_native_handoff_at_310px(source_kind: &'static str, other_kind: &str) {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (panel, cx) = open_handoff_for(
            &mut app,
            commands,
            InterfaceLocale::Chinese,
            ThemePreference::Dark,
            Some(source_kind),
        );
        cx.simulate_resize(size(px(310.), px(450.)));
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.0.update(cx, |view, cx| {
                    view.handoff_menu_mut(window).unwrap().target_kind = other_kind.into();
                    view.request_footer_handoff_brief(None, window, cx);
                    let id = view
                        .handoff_menu(window)
                        .unwrap()
                        .capability_request
                        .unwrap();
                    receive(
                        view,
                        "handoffCapabilitiesResult",
                        id,
                        json!({
                            "nativeResume": true, "fullTranscript": true, "resumeBoundary": null
                        }),
                        window,
                        cx,
                    );
                    let request = view
                        .handoff_menu(window)
                        .unwrap()
                        .brief_request
                        .as_ref()
                        .unwrap()
                        .id;
                    receive(
                        view,
                        "sessionHandoffBriefResult",
                        request,
                        brief("cross", other_kind, Mode::Brief, "A"),
                        window,
                        cx,
                    );
                    assert!(!view.handoff_menu(window).unwrap().native_resume());
                    view.handoff_menu_mut(window).unwrap().target_kind = source_kind.into();
                    view.schedule_footer_handoff_brief(window, cx);
                    assert!(view.handoff_menu(window).unwrap().native_resume());
                    assert!(view.handoff_menu(window).unwrap().brief_request.is_none());
                    cx.write_to_clipboard(ClipboardItem::new_string("clipboard sentinel".into()));
                })
            })
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("handoff-native-resume").unwrap().right() <= px(310.));
        for selector in [
            "footer-handoff-mode-brief",
            "footer-handoff-mode-recent",
            "footer-handoff-mode-full",
        ] {
            assert!(cx.debug_bounds(selector).is_none());
        }
        let copy = cx.debug_bounds("handoff-copy").unwrap();
        assert!(copy.right() <= px(310.) && copy.bottom() <= px(450.));
        cx.simulate_click(copy.center(), Modifiers::none());
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some("clipboard sentinel")
            )
        });
        drain();

        let text = "  继续做\n保留原文  ";
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.0.update(cx, |view, cx| {
                    let editor = view.handoff_menu(window).unwrap().supplement.clone();
                    editor.update(cx, |input, cx| {
                        window.focus(&input.focus);
                        input.replace_and_mark_text_in_range(None, "ji", None, window, cx);
                    });
                    view.submit_footer_handoff(window, cx);
                    assert!(editor.read(cx).composing());
                    editor.update(cx, |input, cx| {
                        input.replace_text_in_range(None, text, window, cx)
                    });
                })
            })
        });
        assert!(drain().is_empty());
        cx.run_until_parked();
        let copy = cx.debug_bounds("handoff-copy").unwrap();
        cx.simulate_click(copy.center(), Modifiers::none());
        cx.update(|_, cx| {
            assert_eq!(
                cx.read_from_clipboard().unwrap().text().as_deref(),
                Some(text)
            )
        });
        let submit = cx.debug_bounds("handoff-submit").unwrap();
        cx.simulate_click(submit.center(), Modifiers::none());
        let (request, operation) = drain()
            .into_iter()
            .find_map(|command| match command {
                Command::SubmitHandoffPreview {
                    request_id,
                    resume_native: true,
                    brief_id: None,
                    operation_id: Some(id),
                    supplement: Some(raw),
                    target_kind: Some(target),
                    ..
                } => {
                    assert_eq!(raw, text);
                    assert_eq!(target, source_kind);
                    Some((request_id, id))
                }
                _ => None,
            })
            .unwrap();
        cx.update(|window, cx| panel.update(cx, |panel, cx| panel.0.update(cx, |view, cx| {
            receive(view, "rescueSessionWithHandoffResult", request, json!({
                "nativeResumeFallback": true, "reason": "source-busy", "operationId": operation,
                "phase": "previewed", "preview": brief("fallback-a", source_kind, Mode::Brief, "A")
            }), window, cx);
            let handoff = view.handoff_menu(window).unwrap();
            assert!(!handoff.native_resume());
            assert!(handoff.needs_confirmation);
            assert_eq!(handoff.supplement.read(cx).text, text);
            assert_eq!(handoff.brief_snapshot.as_ref().unwrap().brief_id(), Some("fallback-a"));
        })));
        cx.run_until_parked();
        assert!(cx.debug_bounds("footer-handoff-mode-brief").is_some());
    }

    #[::core::prelude::v1::test]
    fn handoff_explicit_copy_checks_the_snapshot_and_submit_recovers_the_original_operation() {
        let mut app = TestAppContext::single();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (panel, cx) = open_handoff(
            &mut app,
            commands,
            InterfaceLocale::Chinese,
            ThemePreference::Dark,
        );
        let preview = |view: &Workspace, window: &Window| {
            view.handoff_menu(window)
                .unwrap()
                .brief_request
                .as_ref()
                .unwrap()
                .id
        };
        let operation = |view: &Workspace, window: &Window| {
            let op = view
                .handoff_menu(window)
                .unwrap()
                .operation
                .as_ref()
                .unwrap();
            (op.id.clone(), op.request_id.unwrap())
        };
        let markdown = "# 交接

  第一行
最后一行";
        cx.update(|window, cx| panel.update(cx, |panel, cx| panel.0.update(cx, |view, cx| {
            let first = preview(view, window);
            cx.write_to_clipboard(ClipboardItem::new_string("original clipboard".into()));
            let handoff = view.handoff_menu_mut(window).unwrap();
            handoff.content_mode = Mode::Recent;
            handoff.supplement.update(cx, |editor, cx| editor.set_model_text("  第一行
最后一行  ".into(), cx));
            view.schedule_footer_handoff_brief(window, cx);
            view.request_footer_handoff_brief(None, window, cx);
            let second = preview(view, window);
            receive(view, "sessionHandoffBriefResult", first, brief("old", "claude-code", Mode::Brief, "stale"), window, cx);
            assert_eq!(preview(view, window), second);
            receive(view, "sessionHandoffBriefResult", second, brief("frozen", "claude-code", Mode::Recent, markdown), window, cx);
            assert_eq!(cx.read_from_clipboard().unwrap().text().as_deref(), Some("original clipboard"));
            view.request_footer_handoff_brief(Some("frozen".into()), window, cx);
            receive(view, "sessionHandoffBriefResult", preview(view, window), brief("frozen", "claude-code", Mode::Recent, markdown), window, cx);
            assert_eq!(cx.read_from_clipboard().unwrap().text().as_deref(), Some(markdown));

            view.submit_footer_handoff(window, cx);
            let (id, request) = operation(view, window);
            view.submit_footer_handoff(window, cx);
            assert_eq!(operation(view, window), (id.clone(), request));
            receive(view, "rescueSessionWithHandoffResult", request, json!({
                "operationId": id, "phase":"failed", "reason":"launch unavailable"
            }), window, cx);
            assert_eq!(view.handoff_menu(window).unwrap().operation.as_ref().unwrap().phase, HandoffPhase::Failed);

            view.submit_footer_handoff(window, cx);
            let (_, retry) = operation(view, window);
            assert_ne!(request, retry);
            receive(view, "rescueSessionCreated", retry, json!({
                "operationId": id, "phase":"cardCreated", "sceneId":"canvas", "sessionId":"target"
            }), window, cx);
            assert_eq!(view.handoff_menu(window).unwrap().operation.as_ref().unwrap().phase, HandoffPhase::Delivering);
            receive(view, "rescueSessionWithHandoffResult", retry, json!({
                "operationId": id, "phase":"cardCreated", "sceneId":"canvas", "sessionId":"target"
            }), window, cx);
            view.dismiss_footer_popover(window, cx);
            view.toggle_footer_popover(FooterMenu::Handoff, window, cx);
            assert_eq!(view.handoff_menu(window).unwrap().operation.as_ref().unwrap().phase, HandoffPhase::CardCreated);
            view.submit_footer_handoff(window, cx);
            let (retry_id, retry) = operation(view, window);
            assert_eq!(retry_id, id);
            receive(view, "rescueSessionWithHandoffResult", retry, json!({
                "operationId": id, "phase":"uncertain", "sceneId":"canvas", "sessionId":"target"
            }), window, cx);
            assert_eq!(view.handoff_menu(window).unwrap().operation.as_ref().unwrap().phase, HandoffPhase::Uncertain);
            assert_eq!(cx.read_from_clipboard().unwrap().text().as_deref(), Some(markdown));
            view.submit_footer_handoff(window, cx);
        })));
        let submissions = drain()
            .into_iter()
            .filter_map(|command| match command {
                Command::SubmitHandoffPreview {
                    operation_id,
                    brief_id,
                    content_mode,
                    supplement,
                    origin_canvas_id,
                    resume_native,
                    ..
                } => Some((
                    operation_id,
                    brief_id,
                    content_mode,
                    supplement,
                    origin_canvas_id,
                    resume_native,
                )),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(submissions.len(), 3);
        assert!(submissions.windows(2).all(|pair| pair[0] == pair[1]));
        assert!(uuid::Uuid::parse_str(submissions[0].0.as_deref().unwrap()).is_ok());
        assert_eq!(submissions[0].1.as_deref(), Some("frozen"));
        assert_eq!(submissions[0].2, Mode::Recent);
        assert_eq!(
            submissions[0].3.as_deref(),
            Some(
                "  第一行
最后一行  "
            )
        );
        assert_eq!(submissions[0].4.as_deref(), Some("canvas"));
        assert!(!submissions[0].5);
    }
    #[::core::prelude::v1::test]
    fn handoff_capability_fallback_and_expired_preview_require_a_fresh_confirmation() {
        let mut app = TestAppContext::single();
        app.update(|cx| cx.default_global::<HandoffMemory>().mode = Mode::Full);
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (panel, cx) = open_handoff(
            &mut app,
            commands,
            InterfaceLocale::Chinese,
            ThemePreference::Light,
        );
        cx.update(|window, cx| panel.update(cx, |panel, cx| panel.0.update(cx, |view, cx| {
            let capabilities = view.handoff_menu(window).unwrap().capability_request.unwrap();
            receive(view, "handoffCapabilitiesResult", capabilities, json!({
                "nativeResume":false, "fullTranscript":false, "fullTranscriptReason":"compressed-transcript"
            }), window, cx);
            let handoff = view.handoff_menu(window).unwrap();
            assert_eq!(handoff.content_mode, Mode::Brief);
            assert!(handoff.mode_fell_back);
            assert_eq!(cx.global::<HandoffMemory>().mode, Mode::Full);
            assert_eq!(full_transcript_reason(view.locale, &handoff.capabilities, false), "压缩会话暂不支持完整模式");
            view.request_footer_handoff_brief(None, window, cx);

            let id = view.handoff_menu(window).unwrap().brief_request.as_ref().unwrap().id;
            receive(view, "sessionHandoffBriefResult", id, brief("original", "claude-code", Mode::Brief, "body before expiry"), window, cx);
            cx.write_to_clipboard(ClipboardItem::new_string("owned".into()));
            view.request_footer_handoff_brief(Some("original".into()), window, cx);
            let id = view.handoff_menu(window).unwrap().brief_request.as_ref().unwrap().id;
            receive(view, "sessionHandoffBriefResult", id, brief("new-preview", "claude-code", Mode::Brief, "body after cache miss"), window, cx);
            let handoff = view.handoff_menu(window).unwrap();
            assert!(handoff.needs_confirmation && handoff.preview_open);
            assert_eq!(cx.read_from_clipboard().unwrap().text().as_deref(), Some("owned"));
            view.submit_footer_handoff(window, cx);
            assert!(view.handoff_menu(window).unwrap().operation.is_none());

            view.handoff_menu_mut(window).unwrap().needs_confirmation = false;
            view.submit_footer_handoff(window, cx);
            let op = view.handoff_menu(window).unwrap().operation.as_ref().unwrap();
            let request_id = op.request_id.unwrap();
            let operation_id = op.id.clone();
            receive(view, "rescueSessionWithHandoffResult", request_id, json!({
                "operationId":operation_id, "phase":"previewed", "refreshed":true, "reason":"preview-evicted",
                "preview":brief("confirmed-next", "claude-code", Mode::Brief, "another preview"),
            }), window, cx);
            let handoff = view.handoff_menu(window).unwrap();
            assert!(handoff.needs_confirmation && !handoff.can_submit());
            assert_eq!(handoff.brief_snapshot.as_ref().unwrap().brief_id(), Some("confirmed-next"));
            assert!(handoff.error.as_deref().unwrap().contains("原预览已失效"));
        })));
        assert_eq!(
            drain()
                .into_iter()
                .filter(|command| matches!(command, Command::SubmitHandoffPreview { .. }))
                .count(),
            1
        );
    }

    #[::core::prelude::v1::test]
    fn timed_out_handoff_accepts_late_delivery_while_disallowing_resubmission() {
        exercise_handoff_delivery_timeout(false);
    }

    #[::core::prelude::v1::test]
    fn codex_handoff_can_open_its_target_while_waiting_for_first_delivery() {
        exercise_handoff_delivery_timeout(true);
    }

    fn exercise_handoff_delivery_timeout(codex: bool) {
        let mut app = TestAppContext::single();
        let executor = app.executor();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (panel, cx) = open_handoff_for(
            &mut app,
            commands,
            InterfaceLocale::Chinese,
            ThemePreference::Dark,
            codex.then_some("codex"),
        );
        let (operation_id, request_id) = cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.0.update(cx, |view, cx| {
                    let handoff = view
                        .handoff_menu(window)
                        .unwrap();
                    if codex {
                        let request = handoff.capability_request.unwrap();
                        view.handoff_menu_mut(window).unwrap().target_kind = "codex".into();
                        receive(view, "handoffCapabilitiesResult", request,
                            json!({"nativeResume":true}), window, cx);
                    } else {
                        let pending = handoff.brief_request.as_ref().unwrap().id;
                        receive(view, "sessionHandoffBriefResult", pending,
                            brief("frozen", "claude-code", Mode::Brief, "body"), window, cx);
                    }
                    view.submit_footer_handoff(window, cx);
                    let op = view
                        .handoff_menu(window)
                        .unwrap()
                        .operation
                        .as_ref()
                        .unwrap();
                    (op.id.clone(), op.request_id.unwrap())
                })
            })
        });
        let created = json!({
            "operationId":operation_id, "phase":"cardCreated", "sceneId":"canvas", "sessionId":"target"
        });
        if codex {
            cx.update(|window, cx| panel.update(cx, |panel, cx| panel.0.update(cx, |view, cx| {
                receive(view, "rescueSessionCreated", request_id, created.clone(), window, cx);
            })));
        }
        cx.run_until_parked();
        executor.advance_clock(Duration::from_secs(26));
        cx.run_until_parked();
        let waiting_phase = if codex {
            assert!(cx.debug_bounds("footer-handoff-open-target").is_some());
            HandoffPhase::Delivering
        } else {
            HandoffPhase::Uncertain
        };
        cx.update(|window, cx| panel.update(cx, |panel, cx| panel.0.update(cx, |view, cx| {
            let op = view.handoff_menu(window).unwrap().operation.as_ref().unwrap();
            assert_eq!(op.phase, waiting_phase);
            view.submit_footer_handoff(window, cx);
            if !codex {
                receive(view, "rescueSessionCreated", request_id, created, window, cx);
            }
            let op = view.handoff_menu(window).unwrap().operation.as_ref().unwrap();
            assert_eq!(op.phase, waiting_phase);
            assert_eq!(op.target.as_ref().unwrap().1, "target");
            receive(view, "rescueSessionWithHandoffResult", request_id, json!({
                "operationId":operation_id, "phase":"delivered", "sceneId":"canvas", "sessionId":"target"
            }), window, cx);
            assert!(view.handoff_menu(window).is_none());
        })));
        let commands = drain();
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(command, Command::SubmitHandoffPreview { .. }))
                .count(),
            1
        );
        assert!(commands.iter().any(|command| matches!(command, Command::FocusSession { session_id, .. } if session_id == "target")));
    }

    #[::core::prelude::v1::test]
    fn handoff_mode_click_during_ime_keeps_the_composition_and_only_previews_committed_text() {
        let mut app = TestAppContext::single();
        let executor = app.executor();
        let (commands, drain) = RuntimeCommands::recording_for_test();
        let (panel, cx) = open_handoff(
            &mut app,
            commands,
            InterfaceLocale::Chinese,
            ThemePreference::Light,
        );
        cx.simulate_resize(size(px(430.), px(680.)));
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.0.update(cx, |view, cx| {
                    let id = view
                        .handoff_menu(window)
                        .unwrap()
                        .capability_request
                        .unwrap();
                    receive(
                        view,
                        "handoffCapabilitiesResult",
                        id,
                        json!({
                            "nativeResume":false, "fullTranscript":true
                        }),
                        window,
                        cx,
                    );
                    let editor = view.handoff_menu(window).unwrap().supplement.clone();
                    editor.update(cx, |input, cx| {
                        window.focus(&input.focus);
                        input.replace_and_mark_text_in_range(None, "jie", None, window, cx);
                    });
                    window.refresh();
                })
            })
        });
        cx.run_until_parked();
        drain();
        let trigger = cx.debug_bounds("footer-handoff-target").unwrap();
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("footer-handoff-target-dsh").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("footer-handoff-target-dsh").is_none());
        let full = cx.debug_bounds("footer-handoff-mode-full").unwrap();
        cx.simulate_click(full.center(), Modifiers::none());
        executor.advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        assert!(
            !drain()
                .iter()
                .any(|command| matches!(command, Command::GetSessionHandoffPreview { .. }))
        );
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.0.update(cx, |view, cx| {
                    let handoff = view.handoff_menu(window).unwrap();
                    assert_eq!(handoff.content_mode, Mode::Full);
                    assert!(handoff.supplement.read(cx).focus.is_focused(window));
                    handoff.supplement.update(cx, |input, cx| {
                        assert!(input.composing());
                        assert_eq!(input.text, "jie");
                        input.replace_text_in_range(None, "交接", window, cx);
                    });
                })
            })
        });
        cx.run_until_parked();
        executor.advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        assert!(drain().iter().any(|command| matches!(command,
            Command::GetSessionHandoffPreview { content_mode: Mode::Full, supplement: Some(text), .. }
                if text == "交接")));

        // Exercise a long draft through the editor, then use the rendered
        // copy and submit buttons at the end of the same path.
        let body = format!("  交接\n{}最后一行  ", "中".repeat(1_789));
        let raw = body.replace('\n', "\r\n");
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string(raw.clone())));
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a cmd-v"
        } else {
            "ctrl-a ctrl-v"
        });
        cx.run_until_parked();
        executor.advance_clock(Duration::from_millis(250));
        cx.run_until_parked();
        let preview = drain()
            .into_iter()
            .find_map(|command| match command {
                Command::GetSessionHandoffPreview {
                    request_id,
                    content_mode: Mode::Full,
                    supplement: Some(text),
                    ..
                } => {
                    assert_eq!(text, body);
                    Some(request_id)
                }
                _ => None,
            })
            .unwrap();
        let markdown = format!("# 补充\n\n{body}");
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.0.update(cx, |view, cx| {
                    receive(
                        view,
                        "sessionHandoffBriefResult",
                        preview,
                        brief("long", "claude-code", Mode::Full, &markdown),
                        window,
                        cx,
                    );
                })
            })
        });
        cx.run_until_parked();
        let bounds = cx.debug_bounds("handoff-copy").unwrap();
        cx.simulate_click(bounds.center(), Modifiers::none());
        let preview = drain()
            .into_iter()
            .find_map(|command| match command {
                Command::GetSessionHandoffPreview {
                    request_id,
                    content_mode: Mode::Full,
                    supplement: Some(text),
                    ..
                } => {
                    assert_eq!(text, body);
                    Some(request_id)
                }
                _ => None,
            })
            .unwrap();
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.0.update(cx, |view, cx| {
                    receive(
                        view,
                        "sessionHandoffBriefResult",
                        preview,
                        brief("long", "claude-code", Mode::Full, &markdown),
                        window,
                        cx,
                    );
                    assert_eq!(
                        cx.read_from_clipboard().unwrap().text().as_deref(),
                        Some(markdown.as_str())
                    );
                })
            })
        });
        cx.run_until_parked();
        let bounds = cx.debug_bounds("handoff-submit").unwrap();
        cx.simulate_click(bounds.center(), Modifiers::none());
        assert!(drain().iter().any(|command| matches!(command,
            Command::SubmitHandoffPreview { content_mode: Mode::Full, supplement: Some(text), brief_id: Some(id), .. }
                if text == &body && id == "long")));
    }
}
