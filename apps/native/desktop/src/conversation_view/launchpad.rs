use std::rc::Rc;

use gpui::{prelude::*, *};
use matou_native_runtime::conversation::ProviderId;

use crate::{
    conversation_style::ConversationStyle,
    provider_brand::ProviderBrand,
    skin_engine::SurfaceRole,
};

use super::ConversationView;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchpadAction {
    SelectAgent { target_kind: String },
    SetPrimaryAgent(String),
    StartFreshInSameDir,
}

pub type LaunchpadCallback = Rc<dyn Fn(LaunchpadAction, &mut App)>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchpadState {
    pub enabled: bool,
    pub awaiting_choice: bool,
    pub igniting: bool,
    pub primary_kind: String,
    pub focused_kind: String,
}

impl Default for LaunchpadState {
    fn default() -> Self {
        Self {
            enabled: false,
            awaiting_choice: false,
            igniting: false,
            primary_kind: "codex".into(),
            focused_kind: String::new(),
        }
    }
}

struct AgentOption {
    digit: &'static str,
    kind: &'static str,
    name: &'static str,
    brand: ProviderBrand,
    detail_zh: &'static str,
    detail_en: &'static str,
    tags_zh: [&'static str; 2],
    tags_en: [&'static str; 2],
    light_tint: u32,
    dark_tint: u32,
}

impl AgentOption {
    fn brand_tint(&self, dark: bool) -> u32 {
        if dark { self.dark_tint } else { self.light_tint }
    }
}

const AGENT_OPTIONS: [AgentOption; 4] = [
    AgentOption {
        digit: "1",
        kind: "codex",
        name: "Codex",
        brand: ProviderBrand::OpenAi,
        detail_zh: "多档深度推理 · 复杂重构与沙箱审校",
        detail_en: "Multi-level reasoning · Refactor & diff review",
        tags_zh: ["深度推理", "沙箱审批"],
        tags_en: ["Deep reasoning", "Sandbox"],
        light_tint: 0x1e293bff,
        dark_tint: 0x34d399ff,
    },
    AgentOption {
        digit: "2",
        kind: "claude-code",
        name: "Claude Code",
        brand: ProviderBrand::Claude,
        detail_zh: "长上下文架构设计 · 细腻编码与写作",
        detail_en: "Long-context architecture · Expressive coding",
        tags_zh: ["架构长文", "细腻编码"],
        tags_en: ["Architecture", "Long context"],
        light_tint: 0xd97757ff,
        dark_tint: 0xe69275ff,
    },
    AgentOption {
        digit: "3",
        kind: "antigravity",
        name: "Antigravity",
        brand: ProviderBrand::Antigravity,
        detail_zh: "多模态理解 · 跨模型编排协同网关",
        detail_en: "Multimodal · Cross-model orchestration",
        tags_zh: ["多模态", "协同网关"],
        tags_en: ["Multimodal", "Gateway"],
        light_tint: 0x5b5bd6ff,
        dark_tint: 0x818cf8ff,
    },
    AgentOption {
        digit: "4",
        kind: "dsh",
        name: "DSH",
        brand: ProviderBrand::DeepSeek,
        detail_zh: "DeepSeek 高速直连 · 极速轻量响应",
        detail_en: "DeepSeek direct · Fast lightweight turns",
        tags_zh: ["高速直连", "轻量极速"],
        tags_en: ["Fast direct", "Low latency"],
        light_tint: 0x4d6bfeff,
        dark_tint: 0x6984ffff,
    },
];

fn mix_rgba(fg: u32, bg: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let fr = ((fg >> 24) & 0xff) as f32;
    let fg_c = ((fg >> 16) & 0xff) as f32;
    let fb = ((fg >> 8) & 0xff) as f32;
    let br = ((bg >> 24) & 0xff) as f32;
    let bg_c = ((bg >> 16) & 0xff) as f32;
    let bb = ((bg >> 8) & 0xff) as f32;
    let r = (fr * t + br * inv).round() as u32;
    let g = (fg_c * t + bg_c * inv).round() as u32;
    let b = (fb * t + bb * inv).round() as u32;
    (r << 24) | (g << 16) | (b << 8) | 0xff
}

pub fn agent_kind_for_digit_shortcut(key: &str) -> Option<&'static str> {
    match key {
        "1" | "¡" => Some("codex"),
        "2" | "™" => Some("claude-code"),
        "3" | "£" => Some("antigravity"),
        "4" | "¢" => Some("dsh"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct StageTokens {
    dark: bool,
    skin_accent: u32,
    amber: u32,
    card_bg: u32,
    card_hover_bg: u32,
    card_active_bg: u32,
    card_border: u32,
    card_active_border: u32,
    sunken_bg: u32,
    keycap_bg: u32,
    keycap_border: u32,
    keycap_lip: u32,
}

impl StageTokens {
    fn resolve(skin: &crate::skin_engine::ResolvedSkin, style: ConversationStyle) -> Self {
        let dark = skin.settings_is_dark();
        let doc = skin.surface(SurfaceRole::Document);
        let skin_accent = if skin.is_custom || skin.id.is_some() {
            doc.accent
        } else if dark {
            0x5b9de9ff
        } else {
            0x2563ebff
        };
        let amber = if dark { 0xfbbf24ff } else { 0xd97706ff };
        let bg_luma = (((style.background >> 24) & 0xff)
            + ((style.background >> 16) & 0xff)
            + ((style.background >> 8) & 0xff))
            / 3;
        let card_bg = if dark {
            mix_rgba(0xffffffff, style.background, 0.05)
        } else if bg_luma > 248 {
            0xf8f9fbff
        } else {
            mix_rgba(0xffffffff, style.background, 0.64)
        };
        let card_hover_bg = if dark {
            mix_rgba(0xffffffff, style.background, 0.085)
        } else if bg_luma > 248 {
            0xf1f5f9ff
        } else {
            mix_rgba(0xffffffff, style.background, 0.86)
        };
        let card_active_bg = mix_rgba(skin_accent, card_bg, if dark { 0.14 } else { 0.065 });
        let card_border = if dark { 0xffffff18 } else { style.border_l2 };
        let card_active_border = mix_rgba(skin_accent, card_border, if dark { 0.82 } else { 0.72 });
        let sunken_bg = if dark {
            mix_rgba(0x000000ff, style.background, 0.24)
        } else {
            mix_rgba(0x000000ff, style.background, 0.035)
        };
        let keycap_bg = if dark {
            mix_rgba(0xffffffff, card_bg, 0.08)
        } else {
            mix_rgba(0xffffffff, card_bg, 0.82)
        };
        let keycap_border = if dark { 0xffffff22 } else { style.border_l2 };
        let keycap_lip = if dark {
            0x00000066
        } else {
            mix_rgba(0x000000ff, style.background, 0.18)
        };
        Self {
            dark,
            skin_accent,
            amber,
            card_bg,
            card_hover_bg,
            card_active_bg,
            card_border,
            card_active_border,
            sunken_bg,
            keycap_bg,
            keycap_border,
            keycap_lip,
        }
    }
}

fn build_brand_medallion(
    opt: &'static AgentOption,
    box_size: f32,
    mark_size: f32,
    tokens: StageTokens,
) -> Div {
    let tint = opt.brand_tint(tokens.dark);
    let fill = mix_rgba(tint, tokens.card_bg, if tokens.dark { 0.18 } else { 0.095 });
    let rim = mix_rgba(tint, tokens.card_border, if tokens.dark { 0.42 } else { 0.26 });
    div()
        .size(px(box_size))
        .rounded(px((box_size * 0.3).round()))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(fill))
        .border_1()
        .border_color(rgba(rim))
        .child(opt.brand.mark(mark_size, tokens.dark))
}

fn build_keycap(
    label: &'static str,
    highlighted: bool,
    tokens: StageTokens,
    style: ConversationStyle,
) -> Div {
    let mono = if cfg!(windows) { "Consolas" } else { "Menlo" };
    let (bg, border, lip, fg) = if highlighted {
        (
            tokens.skin_accent,
            mix_rgba(0xffffffff, tokens.skin_accent, 0.22),
            mix_rgba(0x000000ff, tokens.skin_accent, 0.32),
            0xffffffff,
        )
    } else {
        (
            tokens.keycap_bg,
            tokens.keycap_border,
            tokens.keycap_lip,
            style.secondary,
        )
    };
    div()
        .min_w(px(22.))
        .h(px(22.))
        .px(px(6.))
        .rounded(px(6.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .bg(rgba(bg))
        .border_1()
        .border_b_2()
        .border_color(rgba(if highlighted { lip } else { border }))
        .font_family(mono)
        .text_size(px(11.))
        .line_height(px(14.))
        .font_weight(FontWeight::BOLD)
        .text_color(rgba(fg))
        .child(label)
}

impl ConversationView {
    pub(crate) fn current_agent_kind(&self) -> &'static str {
        match self.provider.map(|p| p.id()) {
            Some(ProviderId::Codex) | None => "codex",
            Some(ProviderId::Claude) => "claude-code",
            Some(ProviderId::Antigravity) => "antigravity",
            Some(ProviderId::Dsh) => "dsh",
        }
    }

    pub(crate) fn current_agent_display_name(&self) -> &'static str {
        match self.provider.map(|p| p.id()) {
            Some(ProviderId::Codex) | None => "Codex",
            Some(ProviderId::Claude) => "Claude Code",
            Some(ProviderId::Antigravity) => "Antigravity",
            Some(ProviderId::Dsh) => "DSH",
        }
    }

    pub(crate) fn is_empty_launchpad_visible(&self) -> bool {
        self.launchpad.enabled
            && self.launchpad.awaiting_choice
            && self.launchpad_action.is_some()
            && !self.strip_read_only
            && !self.strip_blocked
            && !self.history_open
            && !self.history_pending
    }

    /// True when the card is on the zero-process Choose-Agent stage (no bottom composer box yet).
    pub fn is_choose_agent_stage_visible(&self) -> bool {
        self.is_empty_launchpad_visible()
    }

    fn effective_focused_kind(&self) -> &'static str {
        let candidate = if self.launchpad.focused_kind.is_empty() {
            self.launchpad.primary_kind.as_str()
        } else {
            self.launchpad.focused_kind.as_str()
        };
        AGENT_OPTIONS
            .iter()
            .find(|o| o.kind == candidate)
            .map_or("codex", |o| o.kind)
    }

    fn step_focused_agent(&mut self, delta: isize, cx: &mut Context<Self>) {
        // Traverse in visual order: Hero primary first, followed by the 3 secondary cards left-to-right.
        let primary = self.launchpad.primary_kind.as_str();
        let mut order: Vec<&'static str> = Vec::with_capacity(AGENT_OPTIONS.len());
        if let Some(hero) = AGENT_OPTIONS.iter().find(|o| o.kind == primary) {
            order.push(hero.kind);
        } else {
            order.push(AGENT_OPTIONS[0].kind);
        }
        for opt in &AGENT_OPTIONS {
            if !order.contains(&opt.kind) {
                order.push(opt.kind);
            }
        }
        let current = self.effective_focused_kind();
        let idx = order.iter().position(|k| *k == current).unwrap_or(0) as isize;
        let next = (idx + delta).rem_euclid(order.len() as isize) as usize;
        self.launchpad.focused_kind = order[next].to_owned();
        cx.notify();
    }

    pub(crate) fn trigger_launchpad_agent(&mut self, target_kind: &str, cx: &mut Context<Self>) {
        if !self.launchpad.awaiting_choice || self.launchpad.igniting {
            return;
        }
        self.launchpad.igniting = true;
        self.launchpad.focused_kind = target_kind.to_owned();
        self.composer.close();
        if let Some(callback) = self.launchpad_action.clone() {
            callback(
                LaunchpadAction::SelectAgent {
                    target_kind: target_kind.to_owned(),
                },
                cx,
            );
        }
        cx.notify();
    }

    fn handle_choose_stage_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let m = event.keystroke.modifiers;
        if m.platform || m.control {
            return;
        }
        if let Some(target) = agent_kind_for_digit_shortcut(key) {
            window.prevent_default();
            cx.stop_propagation();
            self.trigger_launchpad_agent(target, cx);
            window.focus(&self.input.focus);
            return;
        }
        match key {
            "enter" | "space" => {
                window.prevent_default();
                cx.stop_propagation();
                let target = self.effective_focused_kind();
                self.trigger_launchpad_agent(target, cx);
                window.focus(&self.input.focus);
            }
            "down" | "right" => {
                window.prevent_default();
                cx.stop_propagation();
                self.step_focused_agent(1, cx);
            }
            "up" | "left" => {
                window.prevent_default();
                cx.stop_propagation();
                self.step_focused_agent(-1, cx);
            }
            "tab" => {
                window.prevent_default();
                cx.stop_propagation();
                self.step_focused_agent(if m.shift { -1 } else { 1 }, cx);
            }
            _ => {}
        }
    }

    fn build_star_button(
        &self,
        opt: &'static AgentOption,
        is_primary: bool,
        style: ConversationStyle,
        tokens: StageTokens,
        with_label: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let locale = self.strip_locale;
        let target_for_star = opt.kind;
        let label = if is_primary {
            if with_label {
                locale.text("★ 默认主力", "★ Primary")
            } else {
                "★"
            }
        } else {
            "☆"
        };
        div()
            .id(SharedString::from(format!("launchpad-star-{}", opt.kind)))
            .debug_selector(move || format!("launchpad-star-{target_for_star}"))
            .px(px(if is_primary && with_label { 7. } else { 5. }))
            .py(px(2.))
            .rounded(px(6.))
            .bg(rgba(if is_primary && with_label {
                mix_rgba(tokens.amber, tokens.card_bg, 0.15)
            } else {
                0x00000000
            }))
            .text_size(px(if is_primary && with_label { 11. } else { 13. }))
            .line_height(px(16.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(rgba(if is_primary {
                tokens.amber
            } else {
                style.caption
            }))
            .hover(move |s| {
                s.bg(rgba(mix_rgba(tokens.amber, tokens.card_bg, 0.18)))
                    .text_color(rgba(tokens.amber))
            })
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                window.focus(&view.input.focus);
                view.launchpad.focused_kind = target_for_star.to_owned();
                if let Some(cb) = view.launchpad_action.clone() {
                    cb(
                        LaunchpadAction::SetPrimaryAgent(target_for_star.to_owned()),
                        cx,
                    );
                }
            }))
            .child(label)
    }

    fn render_scheme1_hero(
        &self,
        style: ConversationStyle,
        tokens: StageTokens,
        viewport_width: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let locale = self.strip_locale;
        let primary_kind = self.launchpad.primary_kind.as_str();
        let focused_kind = self.effective_focused_kind();
        let hero_opt = AGENT_OPTIONS
            .iter()
            .find(|o| o.kind == primary_kind)
            .unwrap_or(&AGENT_OPTIONS[0]);
        let others: Vec<&'static AgentOption> = AGENT_OPTIONS
            .iter()
            .filter(|o| o.kind != hero_opt.kind)
            .collect();

        let hero_focused = focused_kind == hero_opt.kind;
        let hero_kind = hero_opt.kind;
        let hero_tags = if matches!(
            locale,
            matou_native_core::sessions::InterfaceLocale::English
        ) {
            hero_opt.tags_en
        } else {
            hero_opt.tags_zh
        };

        let (cta_bg, cta_border, cta_fg) = if hero_focused {
            (
                tokens.skin_accent,
                mix_rgba(0x000000ff, tokens.skin_accent, 0.3),
                0xffffffff,
            )
        } else {
            (tokens.keycap_bg, tokens.keycap_border, style.secondary)
        };

        let hero_card = div()
            .id(SharedString::from(format!("launchpad-hero-{hero_kind}")))
            .debug_selector(move || format!("launchpad-hero-{hero_kind}"))
            .w_full()
            .p(px(18.))
            .rounded(px(18.))
            .border_1()
            .border_color(rgba(if hero_focused {
                tokens.card_active_border
            } else {
                tokens.card_border
            }))
            .bg(rgba(if hero_focused {
                tokens.card_active_bg
            } else {
                tokens.card_bg
            }))
            .shadow(style.soft_shadow())
            .hover(move |s| s.bg(rgba(tokens.card_hover_bg)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(14.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                view.trigger_launchpad_agent(hero_kind, cx);
                window.focus(&view.input.focus);
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .min_w_0()
                    .flex_1()
                    .child(build_brand_medallion(hero_opt, 50., 26., tokens))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(5.))
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(16.5))
                                            .line_height(px(21.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(rgba(style.text))
                                            .truncate()
                                            .child(hero_opt.name),
                                    )
                                    .child(self.build_star_button(
                                        hero_opt, true, style, tokens, true, cx,
                                    ))
                                    .child(build_keycap(
                                        hero_opt.digit,
                                        hero_focused,
                                        tokens,
                                        style,
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .line_height(px(17.))
                                    .text_color(rgba(style.secondary))
                                    .truncate()
                                    .child(locale.text(hero_opt.detail_zh, hero_opt.detail_en)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .children(hero_tags.into_iter().map(|tag| {
                                        div()
                                            .px(px(7.))
                                            .py(px(2.))
                                            .rounded(px(5.))
                                            .bg(rgba(tokens.sunken_bg))
                                            .text_size(px(11.))
                                            .line_height(px(15.))
                                            .text_color(rgba(style.tertiary))
                                            .child(tag)
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .px(px(13.))
                    .py(px(8.))
                    .rounded(px(10.))
                    .bg(rgba(cta_bg))
                    .border_1()
                    .border_b_2()
                    .border_color(rgba(cta_border))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(12.5))
                    .line_height(px(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgba(cta_fg))
                    .child(locale.text("启动", "Start"))
                    .child("↵"),
            );

        let three_cols = viewport_width <= 0. || viewport_width >= 370.;
        let mut sub_container = if three_cols {
            div().w_full().flex().gap(px(9.))
        } else {
            div().w_full().flex().flex_col().gap(px(8.))
        };

        for opt in others {
            let is_focused = focused_kind == opt.kind;
            let opt_kind = opt.kind;
            let sub_tag = if matches!(
                locale,
                matou_native_core::sessions::InterfaceLocale::English
            ) {
                opt.tags_en[0]
            } else {
                opt.tags_zh[0]
            };
            sub_container = sub_container.child(
                div()
                    .id(SharedString::from(format!("launchpad-sub-{opt_kind}")))
                    .debug_selector(move || format!("launchpad-sub-{opt_kind}"))
                    .flex_1()
                    .min_w_0()
                    .p(px(13.))
                    .min_h(px(if three_cols { 112. } else { 68. }))
                    .rounded(px(14.))
                    .border_1()
                    .border_color(rgba(if is_focused {
                        tokens.card_active_border
                    } else {
                        tokens.card_border
                    }))
                    .bg(rgba(if is_focused {
                        tokens.card_active_bg
                    } else {
                        tokens.card_bg
                    }))
                    .when(is_focused, |d| d.shadow(style.soft_shadow()))
                    .hover(move |s| s.bg(rgba(tokens.card_hover_bg)))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .justify_between()
                    .gap(px(10.))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.trigger_launchpad_agent(opt_kind, cx);
                        window.focus(&view.input.focus);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.))
                            .child(build_brand_medallion(opt, 34., 18., tokens))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(self.build_star_button(
                                        opt, false, style, tokens, false, cx,
                                    ))
                                    .child(build_keycap(opt.digit, is_focused, tokens, style)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(13.5))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba(style.text))
                                    .truncate()
                                    .child(opt.name),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(15.))
                                    .text_color(rgba(style.tertiary))
                                    .truncate()
                                    .child(sub_tag),
                            ),
                    ),
            );
        }

        div()
            .w_full()
            .max_w(px(536.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_w_0()
                    .child(
                        div()
                            .text_size(px(16.))
                            .line_height(px(21.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgba(style.text))
                            .child(locale.text("选择 Agent 开启会话", "Choose an Agent")),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .line_height(px(15.))
                            .text_color(rgba(style.tertiary))
                            .child(locale.text(
                                "点选或按回车即刻启动 · 未选前不占后台进程",
                                "Click or press Enter to start · Zero background processes until chosen",
                            )),
                    ),
            )
            .child(hero_card)
            .child(sub_container)
            .child(
                div()
                    .pt(px(2.))
                    .text_center()
                    .text_size(px(11.5))
                    .line_height(px(16.))
                    .text_color(rgba(style.caption))
                    .child(locale.text(
                        "↵ Enter 启动当前高亮  ·  数字键 1–4 直达  ·  点 ☆ 设为默认主力",
                        "↵ Enter launches highlighted  ·  1–4 quick pick  ·  ☆ sets primary",
                    )),
            )
    }

    pub(super) fn render_empty_launchpad(
        &self,
        style: ConversationStyle,
        viewport_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let _ = window;
        let tokens = StageTokens::resolve(&self.skin, style);
        let body = self.render_scheme1_hero(style, tokens, viewport_width, cx);
        let focus = self.input.focus.clone();

        div()
            .id("conversation-empty-launchpad")
            .debug_selector(|| "conversation-empty-launchpad".into())
            .absolute()
            .inset_0()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&focus)
            .on_key_down(cx.listener(Self::handle_choose_stage_key))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .px(px(20.))
                    .py(px(12.))
                    .child(body),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[::core::prelude::v1::test]
    fn maps_digit_and_alt_digit_shortcuts_on_mac_and_windows() {
        assert_eq!(agent_kind_for_digit_shortcut("1"), Some("codex"));
        assert_eq!(agent_kind_for_digit_shortcut("¡"), Some("codex"));
        assert_eq!(agent_kind_for_digit_shortcut("2"), Some("claude-code"));
        assert_eq!(agent_kind_for_digit_shortcut("™"), Some("claude-code"));
        assert_eq!(agent_kind_for_digit_shortcut("3"), Some("antigravity"));
        assert_eq!(agent_kind_for_digit_shortcut("£"), Some("antigravity"));
        assert_eq!(agent_kind_for_digit_shortcut("4"), Some("dsh"));
        assert_eq!(agent_kind_for_digit_shortcut("¢"), Some("dsh"));
        assert_eq!(agent_kind_for_digit_shortcut("5"), None);
    }

    #[::core::prelude::v1::test]
    fn scheme1_stage_renders_without_directory_switcher_and_ignites_one_way() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};
        use matou_native_runtime::protocol::ConversationUpdate;

        let actions: Rc<RefCell<Vec<LaunchpadAction>>> = Rc::new(RefCell::new(Vec::new()));
        let recorded = actions.clone();
        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            v.launchpad.enabled = true;
            v.launchpad.awaiting_choice = true;
            v.launchpad.primary_kind = "codex".into();
            v.launchpad.focused_kind = "codex".into();
            v.launchpad_action = Some(Rc::new(move |action, _| {
                recorded.borrow_mut().push(action);
            }));
            v
        });

        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual.debug_bounds("conversation-empty-launchpad").is_some(),
            "standby card must render the Scheme 1 Choose-Agent stage"
        );
        assert!(
            visual.debug_bounds("launchpad-hero-codex").is_some(),
            "default primary Agent must appear on the Hero stage"
        );
        assert!(
            visual.debug_bounds("launchpad-sub-claude-code").is_some()
                && visual.debug_bounds("launchpad-sub-antigravity").is_some()
                && visual.debug_bounds("launchpad-sub-dsh").is_some(),
            "secondary Agents must appear in the 3-card row"
        );
        assert!(
            visual.debug_bounds("launchpad-dir-trigger").is_none()
                && visual.debug_bounds("launchpad-dir-popover").is_none(),
            "directory switcher must not be rendered on the Choose-Agent stage"
        );
        assert!(
            visual.debug_bounds("conversation-input-card").is_none(),
            "bottom composer input box must be hidden while on the Choose-Agent stage"
        );

        // Selecting even the same Agent as initial placeholder ("codex") must dispatch SelectAgent.
        host.update(&mut app, |v, _, cx| {
            assert!(v.is_choose_agent_stage_visible());
            v.trigger_launchpad_agent("codex", cx);
            // Duplicate click while igniting must be ignored.
            v.trigger_launchpad_agent("dsh", cx);
        })
        .unwrap();
        assert_eq!(
            *actions.borrow(),
            vec![LaunchpadAction::SelectAgent {
                target_kind: "codex".into()
            }]
        );

        // Runtime confirming AwaitingAgentChoice(false) permanently hides the stage and mounts composer.
        // Note: GPUI 0.2.2 retains prior debug_bounds across draws of the same window, so verify
        // conversation-input-card newly appears on this window and launchpad is absent on fresh draw.
        host.update(&mut app, |v, _, cx| {
            v.handle_runtime_update(ConversationUpdate::AwaitingAgentChoice(false), cx);
            assert!(!v.is_choose_agent_stage_visible());
            assert!(!v.is_empty_launchpad_visible());
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            visual.debug_bounds("conversation-input-card").is_some(),
            "bottom composer input box must mount once AwaitingAgentChoice(false) arrives"
        );

        let ignited_host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            v.launchpad.enabled = true;
            v.launchpad.awaiting_choice = false;
            v.launchpad_action = Some(Rc::new(|_, _| {}));
            v
        });
        let mut ignited_visual = VisualTestContext::from_window(ignited_host.into(), &app);
        ignited_visual.update(|window, cx| window.draw(cx).clear());
        assert!(
            ignited_visual
                .debug_bounds("conversation-empty-launchpad")
                .is_none()
                && ignited_visual
                    .debug_bounds("conversation-input-card")
                    .is_some(),
            "ignited card must never render Choose-Agent stage and must render composer"
        );
    }

    #[::core::prelude::v1::test]
    fn promoting_secondary_star_moves_agent_to_hero_stage() {
        use crate::{skin_engine::resolve_builtin_skin, theme_tokens::AppTheme};

        let mut app = TestAppContext::single();
        let host = app.add_window(|_, cx| {
            let mut v = ConversationView::new(resolve_builtin_skin(AppTheme::Light, 1), cx);
            v.launchpad.enabled = true;
            v.launchpad.awaiting_choice = true;
            v.launchpad.primary_kind = "dsh".into();
            v.launchpad.focused_kind = "dsh".into();
            v.launchpad_action = Some(Rc::new(|_, _| {}));
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &app);
        visual.update(|window, cx| window.draw(cx).clear());
        assert!(visual.debug_bounds("launchpad-hero-dsh").is_some());
        assert!(visual.debug_bounds("launchpad-sub-codex").is_some());
    }
}
