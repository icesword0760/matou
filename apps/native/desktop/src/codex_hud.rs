// Shared provider HUD fields for the native footer.
//
// Render-only: the runtime already projects `node["codexHud"]`. This module
// parses that optional payload, composes the frozen model label, and draws the
// context ring and session statistics with the existing footer primitives.
//
// Frozen sources:
// - archived renderer: hud/TerminalHud.tsx:182-191,505-517,540-591
// - archived renderer: i18n/messages/hud.ts:24-36
// - archived renderer: hierarchy/hierarchy.css:354-419,469-476

use gpui::{prelude::*, *};
use matou_native_desktop::{skin_engine::ResolvedSkin, theme_tokens::FooterPalette};
use serde_json::Value;

use super::InterfaceLocale;
use super::{
    CardTooltip, PopoverColors, footer_bounds_probe, footer_text, footer_token_count,
    popover_colors, shadow, skin_popover_colors, tooltip_box, workspace_popover_colors,
    workspace_skin,
};
use crate::ui_text::{remaining_percent, ui_text};

pub(super) const HANDOFF_ESTIMATED_TOKENS: u64 = 4_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CacheDrop {
    None,
    Expired,
    Switched,
    Prefix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CacheTone {
    Cold,
    Expiring,
    Low,
    Warm,
    Quiet,
}

impl CacheTone {
    pub(super) fn mark(self) -> &'static str {
        match self {
            Self::Cold => "❄",
            Self::Expiring => "♨",
            Self::Low => "⚠",
            Self::Warm | Self::Quiet => "●",
        }
    }

    pub(super) fn color(self, skin: &matou_native_desktop::skin_engine::ResolvedSkin) -> u32 {
        if skin.is_custom {
            return match self {
                Self::Cold => skin.popover.danger_text,
                Self::Expiring | Self::Low => skin.footer_ext.cache_pill_text,
                Self::Warm => skin.footer_ext.cache_pill_dot,
                Self::Quiet => skin.popover.muted,
            };
        }
        let palette = &skin.palette;
        let dark = skin.popover_is_dark();
        match self {
            Self::Cold => palette.settings.language_error,
            Self::Expiring | Self::Low => {
                if dark {
                    0xd7b476ff
                } else {
                    0x885712ff
                }
            }
            Self::Warm => {
                if dark {
                    0x83c9a8ff
                } else {
                    palette.recovery_page.success_text
                }
            }
            Self::Quiet => palette.workspace.muted,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CacheHeat {
    pub(super) used: u64,
    pub(super) remaining: Option<u64>,
    pub(super) estimate: bool,
    pub(super) soon: bool,
    pub(super) cold_since: Option<u64>,
    pub(super) hit: Option<f64>,
    pub(super) drop: CacheDrop,
}

impl CacheHeat {
    pub(super) fn from_value(cache: &Value) -> Option<Self> {
        let used = cache["usedTokens"].as_u64().filter(|used| *used > 0)?;
        let estimate = cache["timing"] == "estimate";
        let known = estimate || cache["timing"] == "precise";
        let remaining = known
            .then(|| cache["remainingSec"].as_u64())
            .flatten()
            .filter(|remaining| *remaining > 0 && cache["warm"] == true);
        let cold_since = (known && cache["warm"] == false)
            .then(|| cache["coldSinceMs"].as_u64())
            .flatten();
        let drop = match cache["dropReason"].as_str() {
            Some("expired") => CacheDrop::Expired,
            Some("model_or_account_switched") => CacheDrop::Switched,
            Some("prefix_anomaly") => CacheDrop::Prefix,
            _ => CacheDrop::None,
        };
        Some(Self {
            used,
            remaining,
            estimate,
            soon: remaining.is_some() && cache["expiringSoon"] == true,
            cold_since,
            hit: cache["hitRatioPercent"].as_f64(),
            drop,
        })
    }

    pub(super) fn tone(self) -> CacheTone {
        if self.cold_since.is_some() {
            CacheTone::Cold
        } else if self.soon {
            CacheTone::Expiring
        } else if self.drop == CacheDrop::Prefix {
            CacheTone::Low
        } else if self.remaining.is_some() {
            CacheTone::Warm
        } else {
            CacheTone::Quiet
        }
    }

    pub(super) fn hot_label(self, locale: InterfaceLocale) -> String {
        match self.tone() {
            CacheTone::Cold => locale.text("已冷", "Cold").to_owned(),
            CacheTone::Low => locale.text("低命中", "Low hit rate").to_owned(),
            _ => self
                .remaining
                .map(|seconds| {
                    let time = cache_time(seconds);
                    match (locale, self.tone()) {
                        (InterfaceLocale::Chinese, CacheTone::Expiring) => format!("剩 {time}"),
                        (InterfaceLocale::Chinese, _) => {
                            format!("约 {}", time.trim_start_matches('~'))
                        }
                        _ => time,
                    }
                })
                .unwrap_or_else(|| locale.text("时效未知", "Lifetime unknown").to_owned()),
        }
    }

    pub(super) fn compact_cache_label(self, locale: InterfaceLocale) -> String {
        if self.cold_since.is_some() && self.hit != Some(0.) {
            return locale.text("已冷", "Cold").to_owned();
        }
        let hit = self.hit.map(|percent| {
            if percent.round() == 100. && percent < 100. {
                ">99%".to_owned()
            } else if percent.round() == 0. && percent > 0. {
                "<1%".to_owned()
            } else {
                format!("{}%", percent.round())
            }
        });
        let time = self.remaining.map(cache_time);
        let time = time.as_deref().map(|time| time.trim_start_matches('~'));
        match (hit, time) {
            (Some(hit), Some(time)) => format!("{hit}·{time}"),
            (Some(hit), None) => hit,
            (None, Some(time)) => time.to_owned(),
            (None, None) => locale.text("缓存", "Cache").to_owned(),
        }
    }

    pub(super) fn cache_tooltip_label(self, locale: InterfaceLocale) -> String {
        let cache = locale.text("缓存", "Cache");
        if self.cold_since.is_some() {
            let cold = locale.text("缓存已冷", "Cache cold");
            return if self.hit == Some(0.) { format!("{cold} · 0%") } else { cold.to_owned() };
        }
        let mut label = self.hit.map_or_else(
            || cache.to_owned(),
            |hit| format!("{cache} {}", cache_percent(hit)),
        );
        if let Some(remaining) = self.remaining {
            label.push_str(&format!(" · {}", cache_time(remaining)));
        }
        label
    }
}

pub(super) fn cache_time(seconds: u64) -> String {
    if seconds <= 60 {
        format!("~{}s", seconds.div_ceil(15) * 15)
    } else {
        format!("~{}m", seconds.saturating_add(30) / 60)
    }
}

pub(super) fn cache_tokens(tokens: u64) -> String {
    footer_token_count(tokens).replace('k', "K")
}

pub(super) fn cache_percent(percent: f64) -> String {
    let value = format!("{percent:.1}");
    match value.as_str() {
        "100.0" if percent < 100. => ">99.9%".into(),
        "0.0" if percent > 0. => "<0.1%".into(),
        _ => format!("{}%", value.trim_end_matches(".0")),
    }
}

pub(super) fn handoff_savings(used: u64) -> u64 {
    if used == 0 {
        return 0;
    }
    (100. * (used.saturating_sub(HANDOFF_ESTIMATED_TOKENS) as f64) / used as f64).round() as u64
}

const RING_SIZE: f32 = 11.;
const RING_GAP: f32 = 4.;
const RING_RADIUS: f32 = 4.5;
const RING_STROKE: f32 = 2.;
const CONTEXT_RED: u32 = 0xf85149;
const AGENT_NEUTRAL_COLOR: u32 = 0x8b949e;
/// `.hud-agents-tooltip` clamps both bounds against `calc(100vw - 24px)`.
const AGENTS_MIN_WIDTH: f32 = 180.;
const AGENTS_MAX_WIDTH: f32 = 440.;
const VIEWPORT_GUTTER: f32 = 24.;
/// Match the HUD tooltip's 11px text, 1.45 line height, 11px inset and 1px border.
const AGENT_FONT_SIZE: f32 = 11.;
const AGENT_LINE_HEIGHT: f32 = 16.;
const AGENT_PANEL_PADDING_X: f32 = 11.;
const PANEL_HORIZONTAL_CHROME: f32 = 2. * (AGENT_PANEL_PADDING_X + 1.);
/// `.hud-agent`: 8px status column, 6px dot, 6px column gap.
const AGENT_DOT_COLUMN: f32 = 8.;
const AGENT_DOT_SIZE: f32 = 6.;
const AGENT_COLUMN_GAP: f32 = 6.;
const AGENT_DOT_TOP: f32 = (AGENT_LINE_HEIGHT - AGENT_DOT_SIZE) / 2.;
/// `.hud-agent-detail { grid-column: 2 / -1 }`: status column + column gap.
const AGENT_DETAIL_INDENT: f32 = AGENT_DOT_COLUMN + AGENT_COLUMN_GAP;
/// `.hud-agents-tooltip .hud-agent-list { gap: 6px }`; other slots keep 3pt.
const AGENT_LIST_GAP: f32 = 6.;

/// Optional `node["codexHud"]` payload. Every field stands alone; the model
/// falls back to `node["model"]` only when the payload object is absent.
pub(super) struct CodexHud {
    full_model: Option<SharedString>,
    effort: Option<SharedString>,
    context_percent: Option<f64>,
    context_window: Option<f64>,
}

impl CodexHud {
    pub(super) fn from_node(node: &Value) -> Self {
        let payload = node.get("codexHud").filter(|value| value.is_object());
        let fallback = if payload.is_some() {
            &Value::Null
        } else {
            node
        };
        Self::from_projection(fallback, payload, "codex")
    }

    pub(super) fn from_live(node: &Value, payload: &Value, mode: &str) -> Self {
        Self::from_projection(node, Some(payload), mode)
    }

    fn from_projection(node: &Value, payload: Option<&Value>, mode: &str) -> Self {
        let full_model = payload
            .and_then(|hud| clean_text(&hud["model"]))
            .or_else(|| clean_text(&node["model"]));
        let effort = payload
            .filter(|_| matches!(mode, "codex" | "dsh"))
            .and_then(|payload| clean_text(&payload["effort"]));
        let context_percent = payload
            .and_then(|payload| payload["contextPercent"].as_f64())
            .filter(|percent| percent.is_finite() && *percent >= 0.);
        let context_window = payload
            .and_then(|payload| payload["contextWindowSize"].as_f64())
            .filter(|window| window.is_finite() && *window > 0.);
        Self {
            full_model,
            effort,
            context_percent,
            context_window,
        }
    }

    pub(super) fn model_label(&self, _mode: &str) -> Option<SharedString> {
        let model = self.full_model.as_deref()?;
        Some(short_model_name(model).to_owned().into())
    }

    /// Keep the full model label, effort and context window in the tooltip.
    pub(super) fn full_model_label(&self) -> Option<SharedString> {
        self.format_model(self.full_model.as_ref()?)
    }

    fn format_model(&self, model: &str) -> Option<SharedString> {
        let mut label = model.to_owned();
        if let Some(effort) = self.effort.as_ref() {
            label.push_str(&format!(" ({effort})"));
        }
        if let Some(window) = self.context_window {
            label.push_str(&format!(" ({} context)", format_context_window(window)));
        }
        Some(label.into())
    }

    pub(super) fn has_context_window(&self) -> bool {
        self.context_window.is_some()
    }

    pub(super) fn context_percent(&self) -> Option<f64> {
        self.context_percent
    }
}

pub(super) fn supports_details(mode: &str) -> bool {
    matches!(mode, "claude-code" | "antigravity" | "codex")
}

fn strip_trailing_effort_label(model: &str) -> &str {
    let trimmed = model.trim_end();
    let Some((prefix, suffix)) = trimmed.rsplit_once('(') else {
        return trimmed;
    };
    let Some(inner) = suffix.strip_suffix(')') else {
        return trimmed;
    };
    let level = inner.trim().to_ascii_lowercase();
    if matches!(
        level.as_str(),
        "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "none" | "off"
    ) && !prefix.trim_end().is_empty()
    {
        prefix.trim_end()
    } else {
        trimmed
    }
}

fn short_model_name(model: &str) -> &str {
    let mut name = strip_trailing_effort_label(model);
    if let Some((_, suffix)) = name.rsplit_once('/')
        && !suffix.trim().is_empty()
    {
        name = suffix.trim();
    }
    name = model_suffix(name, &["Anthropic ", "OpenAI ", "Google ", "xAI "]).unwrap_or(name);
    name = model_suffix(name, &["Claude ", "claude-"]).unwrap_or(name);
    let Some(gemini) = model_suffix(name, &["Gemini ", "gemini-"]) else {
        return name;
    };
    if let Some((version, variant)) = gemini.split_once([' ', '-'])
        && version
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b'.')
        && version.bytes().any(|byte| byte.is_ascii_digit())
    {
        let variant = variant.trim_start();
        if let Some(tier) = variant.split([' ', '-']).find(|word| !word.is_empty())
            && ![
                "pro", "flash", "ultra", "nano", "lite", "mini", "thinking", "exp", "preview",
                "latest",
            ]
            .iter()
            .any(|word| tier.eq_ignore_ascii_case(word))
        {
            return variant;
        }
    }
    gemini
}

fn model_suffix<'a>(name: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes.iter().find_map(|prefix| {
        let (head, tail) = name.split_at_checked(prefix.len())?;
        let tail = tail.trim();
        (head.eq_ignore_ascii_case(prefix) && !tail.is_empty()).then_some(tail)
    })
}

pub(super) fn model_slot(
    label: SharedString,
    full_label: SharedString,
    locale: InterfaceLocale,
    max_width: f32,
    color: Rgba,
) -> Stateful<Div> {
    let tooltip = SharedString::from(format!(
        "{}{}",
        locale.text("当前模型：", "Model: "),
        full_label
    ));
    div()
        .children(footer_bounds_probe("name"))
        .id("footer-name")
        .flex_shrink()
        .min_w_0()
        .max_w(px(max_width))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .text_color(color)
        .child(footer_text("name", label))
        .tooltip(move |_, cx| cx.new(|_| CardTooltip(tooltip.clone())).into())
}

/// Match the footer mockup's 11pt ring and 4pt gap to the percentage label.
pub(super) fn context_ring(
    percent: f64,
    tokens: Option<(u64, u64)>,
    skin: &matou_native_desktop::skin_engine::ResolvedSkin,
    dark: bool,
) -> Stateful<Div> {
    let label = format_context_percent(percent);
    let mut tooltip = format!("Context: {label}");
    if let Some((used, window)) = tokens {
        tooltip.push_str(&format!(
            " · {} / {}",
            footer_token_count(used),
            footer_token_count(window)
        ));
    }
    let tooltip = SharedString::from(tooltip);
    let palette = skin.palette.footer;
    let (ring, text, track) = if skin.is_custom {
        let accent = if percent >= 68. {
            skin.popover.danger_text
        } else {
            palette.usage_accent
        };
        (rgba(accent), rgba(palette.usage), rgba(palette.divider))
    } else {
        let (ring, text) = context_colors(percent, palette, dark);
        (ring, text, rgb(if dark { 0x363636 } else { 0xdadce0 }))
    };
    div()
        .id("footer-context")
        .flex_none()
        .flex()
        .items_center()
        .gap(px(RING_GAP))
        .children(footer_bounds_probe("context"))
        .child(context_ring_canvas(percent, ring, track))
        .child(div().text_color(text).child(footer_text("context", label)))
        .tooltip(move |_, cx| cx.new(|_| CardTooltip(tooltip.clone())).into())
}

fn context_ring_canvas(percent: f64, color: Rgba, track: Rgba) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let center = bounds.center();
            let radius = px(RING_RADIUS);
            paint_ring(
                window,
                center,
                radius,
                -std::f32::consts::FRAC_PI_2,
                std::f32::consts::TAU,
                track,
            );
            let fraction = (percent / 100.).clamp(0., 1.) as f32;
            if fraction > 0. {
                paint_ring(
                    window,
                    center,
                    radius,
                    -std::f32::consts::FRAC_PI_2,
                    std::f32::consts::TAU * fraction,
                    color,
                );
            }
        },
    )
    .size(px(RING_SIZE))
    .flex_none()
}

fn paint_ring(
    window: &mut Window,
    center: Point<Pixels>,
    radius: Pixels,
    start: f32,
    sweep: f32,
    color: Rgba,
) {
    if !(sweep > 0.) {
        return;
    }
    let at = |angle: f32| center + point(radius * angle.cos(), radius * angle.sin());
    // Keep every `arc_to` at or below a quarter turn so half/full circles are
    // unambiguous in the path builder.
    let segments = (sweep / std::f32::consts::FRAC_PI_2).ceil().max(1.) as usize;
    let step = sweep / segments as f32;
    let mut path = PathBuilder::stroke(px(RING_STROKE));
    path.move_to(at(start));
    for index in 0..segments {
        path.arc_to(
            point(radius, radius),
            px(0.),
            false,
            true,
            at(start + step * (index + 1) as f32),
        );
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn context_colors(percent: f64, palette: FooterPalette, dark: bool) -> (Rgba, Rgba) {
    if percent >= 68. {
        let danger = rgb(if dark { CONTEXT_RED } else { 0xcf222e });
        (danger, danger)
    } else {
        (
            rgba(palette.model),
            rgb(if dark { 0x8b949e } else { 0x57606a }),
        )
    }
}

fn format_context_percent(percent: f64) -> String {
    if percent.fract() == 0. {
        format!("{}%", percent as i64)
    } else {
        format!("{percent}%")
    }
}

/// Frozen `formatContextWindow`: M with one decimal, then K, then raw size.
fn format_context_window(size: f64) -> String {
    if size >= 1_000_000. {
        let value = (size / 1_000_000. * 10.).round() / 10.;
        if value.fract() == 0. {
            format!("{}M", value as i64)
        } else {
            format!("{value}M")
        }
    } else if size >= 1_000. {
        format!("{}K", (size / 1_000.).round() as i64)
    } else {
        format!("{}", size.round() as i64)
    }
}

fn clean_text(value: &Value) -> Option<SharedString> {
    let text = value.as_str()?.replace(['\r', '\n', '\t'], " ");
    let text = text.trim();
    (!text.is_empty()).then(|| SharedString::from(text.to_owned()))
}

fn nonnegative_count(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        value
            .as_f64()
            .filter(|count| count.is_finite() && *count >= 0.)
            .map(|count| count as u64)
    })
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AgentState {
    Other,
    Waiting,
    Running,
    Warning,
    Error,
}

impl AgentState {
    fn from_status(status: &str) -> Self {
        match status {
            "waiting" => Self::Waiting,
            "running" => Self::Running,
            "warning" => Self::Warning,
            "failed" | "error" => Self::Error,
            _ => Self::Other,
        }
    }

    fn badge_color(self, dark: bool) -> Rgba {
        match self {
            Self::Running => rgb(if dark { 0x79c0ff } else { 0x0969da }),
            Self::Warning => rgb(if dark { 0xd29922 } else { 0x9a6700 }),
            Self::Error => rgb(if dark { 0xf47067 } else { 0xcf222e }),
            Self::Waiting | Self::Other => rgb(AGENT_NEUTRAL_COLOR),
        }
    }

    fn dot(self, dark: bool) -> AgentDot {
        let color = match self {
            Self::Running if dark => rgb(0x4c8dff),
            Self::Waiting => Self::muted_color(dark),
            _ => self.badge_color(dark),
        };
        AgentDot {
            color,
            hollow: self == Self::Waiting,
        }
    }

    fn muted_color(dark: bool) -> Rgba {
        rgb(if dark { 0x8b949e } else { 0x57606a })
    }

    fn detail_color(self, dark: bool) -> Rgba {
        if self == Self::Error {
            self.badge_color(dark)
        } else {
            Self::muted_color(dark)
        }
    }
}

struct AgentDot {
    color: Rgba,
    hollow: bool,
}

#[derive(Clone)]
struct AgentRow {
    label: SharedString,
    detail: Option<SharedString>,
    state: AgentState,
    started_at: Option<f64>,
    duration_ms: Option<f64>,
}

impl AgentRow {
    fn from_projection(agent: &Value) -> Option<Self> {
        let label = clean_text(&agent["name"]).or_else(|| clean_text(&agent["label"]))?;
        let status = agent["status"]
            .as_str()
            .or_else(|| agent["state"].as_str())
            .unwrap_or_default();
        let state = AgentState::from_status(status);
        Some(Self {
            label,
            detail: clean_text(&agent["detail"]),
            state,
            started_at: agent["startedAt"]
                .as_f64()
                .filter(|_| state == AgentState::Running),
            duration_ms: agent["durationMs"].as_f64(),
        })
    }

    fn elapsed(&self, now: f64, locale: InterfaceLocale) -> Option<String> {
        self.started_at
            .map(|start| now - start)
            .or(self.duration_ms)
            .map(|ms| duration(ms, locale))
    }
}

#[derive(Clone)]
struct AgentsTooltip {
    title: &'static str,
    rows: Vec<AgentRow>,
    locale: InterfaceLocale,
    dark: bool,
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * 1000.
}

fn duration(milliseconds: f64, locale: InterfaceLocale) -> String {
    let seconds = (milliseconds / 1000.).max(0.) as u64;
    match (locale, seconds) {
        (InterfaceLocale::Chinese, 0..=59) => format!("{seconds}秒"),
        (InterfaceLocale::English, 0..=59) => format!("{seconds}s"),
        (InterfaceLocale::Chinese, 60..=3599) => format!("{}分{}秒", seconds / 60, seconds % 60),
        (InterfaceLocale::English, 60..=3599) => format!("{}m {}s", seconds / 60, seconds % 60),
        (InterfaceLocale::Chinese, _) => format!("{}时{:02}分", seconds / 3600, seconds / 60 % 60),
        (InterfaceLocale::English, _) => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

impl Render for AgentsTooltip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = workspace_popover_colors(cx, self.dark);
        let custom = workspace_skin(cx).is_some_and(|skin| skin.is_custom);
        let title = div()
            .mb(px(5.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(colors.tooltip_strong)
            .child(ui_text(self.title));
        let AgentTooltipLayout {
            width,
            duration_font,
            rows,
        } = agent_tooltip_layout(window, self.title, &self.rows, now_ms(), self.locale);
        let list = div()
            .id("footer-detail-rows")
            .flex()
            .flex_col()
            .gap(px(AGENT_LIST_GAP))
            .max_h(px(220.))
            .overflow_y_scroll()
            .when(self.rows.is_empty(), |list| {
                list.child(ui_text(self.locale.text("暂无明细", "Details pending")))
            })
            .children(
                rows.iter()
                    .map(|row| agent_tooltip_row(row, self.dark, colors, custom, &duration_font)),
            );
        tooltip_box(colors)
            .w(px(width))
            .px(px(AGENT_PANEL_PADDING_X))
            .py(px(9.))
            .rounded(px(8.))
            .text_size(px(AGENT_FONT_SIZE))
            .line_height(px(AGENT_LINE_HEIGHT))
            .child(title)
            .child(list)
    }
}

struct AgentTooltipLayout {
    width: f32,
    duration_font: Font,
    rows: Vec<AgentTooltipRow>,
}

struct AgentTooltipRow {
    first_line: SharedString,
    second_line: Option<SharedString>,
    duration: Option<SharedString>,
    detail: Option<SharedString>,
    state: AgentState,
    name_width: f32,
}

/// Measure the explicit Agents panel width from the real font, without relying
/// on the tooltip root's `AvailableSpace::min_size` pass. The chosen width is
/// then the only thing GPUI has to lay out.
fn agent_tooltip_layout(
    window: &Window,
    title: &'static str,
    agents: &[AgentRow],
    now: f64,
    locale: InterfaceLocale,
) -> AgentTooltipLayout {
    let base_style = tooltip_text_style(window);
    let title_style = TextStyle {
        font_weight: FontWeight::SEMIBOLD,
        ..base_style.clone()
    };
    let duration_style = tabular_text_style(&base_style);
    let duration_font = duration_style.font();

    let mut content_width = measure_tooltip_text(window, title, &title_style);
    let mut measured = Vec::with_capacity(agents.len());
    for row in agents {
        let label = normalized_agent_text(&row.label);
        let detail = row.detail.as_ref().map(normalized_agent_text);
        let duration = row.elapsed(now, locale).map(SharedString::from);
        let duration_width = duration.as_ref().map_or(0., |text| {
            measure_tooltip_text(window, text.as_ref(), &duration_style)
        });
        let label_width = measure_tooltip_text(window, label.as_ref(), &base_style);
        let detail_width = detail.as_ref().map_or(0., |detail| {
            measure_tooltip_text(window, detail.as_ref(), &base_style) + AGENT_DETAIL_INDENT
        });
        content_width = content_width
            .max(label_width + AGENT_DOT_COLUMN + AGENT_COLUMN_GAP * 2. + duration_width)
            .max(detail_width);
        measured.push((label, duration, duration_width, detail, row.state));
    }

    let viewport_limit = (f32::from(window.viewport_size().width) - VIEWPORT_GUTTER).max(0.);
    let min_width = AGENTS_MIN_WIDTH.min(viewport_limit);
    let max_width = AGENTS_MAX_WIDTH.min(viewport_limit).max(min_width);
    let width = (content_width + PANEL_HORIZONTAL_CHROME).clamp(min_width, max_width);
    let panel_content_width = (width - PANEL_HORIZONTAL_CHROME).max(0.);

    let rows = measured
        .into_iter()
        .map(|(label, duration, duration_width, detail, state)| {
            let name_width =
                (panel_content_width - AGENT_DOT_COLUMN - AGENT_COLUMN_GAP * 2. - duration_width)
                    .max(0.);
            let boundary =
                first_agent_wrap_boundary(window, label.as_ref(), &base_style, name_width);
            let (first_line, second_line) = split_agent_label(&label, boundary);
            AgentTooltipRow {
                first_line,
                second_line,
                duration,
                detail,
                state,
                name_width,
            }
        })
        .collect();

    AgentTooltipLayout {
        width,
        duration_font,
        rows,
    }
}

/// Shape the real inherited UI face at the Agents tooltip size. The row's
/// label/detail share the base style; the title is semibold and durations add
/// `tnum` on top of whatever feature set the theme font already carries.
fn tooltip_text_style(window: &Window) -> TextStyle {
    let mut style = window.text_style();
    style.font_size = px(AGENT_FONT_SIZE).into();
    style.line_height = px(AGENT_LINE_HEIGHT).into();
    style
}

fn tabular_text_style(base: &TextStyle) -> TextStyle {
    let mut features = base.font_features.tag_value_list().to_vec();
    features.retain(|(tag, _)| tag.as_str() != "tnum");
    features.push(("tnum".to_owned(), 1));
    TextStyle {
        font_features: FontFeatures(std::sync::Arc::new(features)),
        ..base.clone()
    }
}

fn measure_tooltip_text(window: &Window, text: &str, style: &TextStyle) -> f32 {
    if text.is_empty() {
        return 0.;
    }
    let line = window.text_system().shape_line(
        SharedString::from(text.to_owned()),
        px(AGENT_FONT_SIZE),
        &[style.to_run(text.len())],
        None,
    );
    // `UiText` rounds single-line and paragraph widths up to whole pixels.
    f32::from(line.width).ceil()
}

/// The first wrapped line ends before this glyph. `WrapBoundary` points at the
/// first overflowing glyph, whose `index` is a UTF-8 boundary in the source.
fn first_agent_wrap_boundary(
    window: &Window,
    text: &str,
    style: &TextStyle,
    name_width: f32,
) -> Option<usize> {
    if name_width <= 0. {
        return None;
    }
    let line = window
        .text_system()
        .shape_text(
            SharedString::from(text.to_owned()),
            px(AGENT_FONT_SIZE),
            &[style.to_run(text.len())],
            Some(px(name_width)),
            Some(2),
        )
        .ok()?
        .into_iter()
        .next()?;
    let boundary = *line.wrap_boundaries().first()?;
    let glyph = line
        .runs()
        .get(boundary.run_ix)?
        .glyphs
        .get(boundary.glyph_ix)?;
    Some(glyph.index)
}

/// Keep a stray `\r`/`\n`/`\t` in the projection from turning into a separate
/// visual line. This runs before measurement and wrapping, so glyph byte
/// indices remain indices into the same normalized string. The ASCII controls
/// are one byte each, so replacing them with a space keeps every offset stable.
fn normalized_agent_text(original: &SharedString) -> SharedString {
    let text = original.as_ref();
    if text
        .bytes()
        .any(|byte| matches!(byte, b'\r' | b'\n' | b'\t'))
    {
        SharedString::from(text.replace(&['\r', '\n', '\t'][..], " "))
    } else {
        original.clone()
    }
}

fn split_agent_label(
    label: &SharedString,
    boundary: Option<usize>,
) -> (SharedString, Option<SharedString>) {
    let text = label.as_ref();
    let Some(index) =
        boundary.filter(|index| *index > 0 && *index < text.len() && text.is_char_boundary(*index))
    else {
        return (label.clone(), None);
    };
    // GPUI keeps the separating space at the end of the first visual line.
    // It is invisible, so trim it for the nowrap UiText without shifting the
    // second line (whose start is the already-computed glyph boundary).
    let first = text[..index].trim_end_matches(char::is_whitespace);
    let second = &text[index..];
    (
        SharedString::from(first.to_owned()),
        (!second.is_empty()).then(|| SharedString::from(second.to_owned())),
    )
}

/// `.hud-agent`: the status column, the measured label width and the
/// non-wrapping duration share one aligned row; the detail hangs below
/// columns 2..-1. Both label lines are separate nowrap `UiText` runs so their
/// real widths come from the wrapped boundary instead of a 2x pre-truncation.
fn agent_tooltip_row(
    row: &AgentTooltipRow,
    dark: bool,
    colors: PopoverColors,
    custom: bool,
    duration_font: &Font,
) -> impl IntoElement {
    let mut dot = row.state.dot(dark);
    let (duration_color, detail_color) = if custom {
        dot.color = match row.state {
            AgentState::Running => colors.active_bg,
            AgentState::Warning => colors.tooltip_strong,
            AgentState::Error => colors.card_menu_danger_text,
            AgentState::Waiting | AgentState::Other => colors.tooltip_text,
        };
        let detail = if row.state == AgentState::Error {
            colors.card_menu_danger_text
        } else {
            colors.tooltip_text
        };
        (colors.tooltip_text, detail)
    } else {
        (AgentState::muted_color(dark), row.state.detail_color(dark))
    };
    let label_color = colors.tooltip_strong;
    let marker = div().size(px(AGENT_DOT_SIZE)).flex_none().rounded_full();
    let marker = if dot.hollow {
        marker.border_1().border_color(dot.color)
    } else {
        marker.bg(dot.color)
    };
    let label = div()
        .w(px(row.name_width))
        .min_w_0()
        .flex_none()
        .flex()
        .flex_col()
        .child(
            div()
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_color(label_color)
                .child(ui_text(row.first_line.clone())),
        )
        .children(row.second_line.as_ref().map(|line| {
            div()
                .w_full()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(label_color)
                .child(ui_text(line.clone()))
        }));
    div()
        .flex_none()
        .flex()
        .flex_col()
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(AGENT_COLUMN_GAP))
                .child(
                    div()
                        .w(px(AGENT_DOT_COLUMN))
                        .flex_none()
                        .pt(px(AGENT_DOT_TOP))
                        .child(marker),
                )
                .child(label)
                .child({
                    let duration = div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_right()
                        .text_color(duration_color)
                        .font(duration_font.clone());
                    match &row.duration {
                        Some(text) => duration.child(ui_text(text.clone())),
                        None => duration,
                    }
                }),
        )
        .children(row.detail.clone().map(|detail| {
            div()
                .pl(px(AGENT_DETAIL_INDENT))
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(detail_color)
                .child(ui_text(detail))
        }))
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn strings(value: &Value) -> Vec<SharedString> {
    array(value).iter().filter_map(clean_text).collect()
}

pub(super) fn stats_title(locale: InterfaceLocale) -> &'static str {
    locale.text("会话统计", "Session stats")
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct StatsSummary {
    pub(super) tools: Option<u64>,
    pub(super) hooks: Option<u64>,
    pub(super) mcp: Option<(u64, usize)>,
    pub(super) todos: Option<(usize, usize)>,
}

impl StatsSummary {
    pub(super) fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatsSection {
    Tools,
    Hooks,
    Mcps,
    Todos,
}

impl StatsSection {
    const fn id(self) -> &'static str {
        match self {
            Self::Tools => "tools",
            Self::Hooks => "hooks",
            Self::Mcps => "mcps",
            Self::Todos => "todos",
        }
    }
}

fn stats_tools_hud<'a>(hud: &'a Value, node: &'a Value) -> &'a Value {
    if hud["runningTools"].is_array() || hud["toolCounts"].is_array() {
        hud
    } else {
        &node["codexHud"]
    }
}

pub(super) fn stats_summary(hud: &Value, node: &Value, _locale: InterfaceLocale) -> StatsSummary {
    let counts = &hud["configCounts"];
    let legacy_counts = &node["configCounts"];
    let tool_hud = stats_tools_hud(hud, node);
    let tool_total = || {
        let running = array(&tool_hud["runningTools"])
            .iter()
            .filter(|tool| clean_text(&tool["name"]).is_some())
            .count() as u64;
        let completed = array(&tool_hud["toolCounts"])
            .iter()
            .filter(|tool| clean_text(&tool["name"]).is_some())
            .filter_map(|tool| nonnegative_count(&tool["count"]))
            .reduce(u64::saturating_add);
        let recorded_empty = ["runningTools", "toolCounts"]
            .into_iter()
            .any(|key| tool_hud[key].as_array().is_some_and(Vec::is_empty));
        (running > 0 || completed.is_some() || recorded_empty)
            .then(|| running.saturating_add(completed.unwrap_or_default()))
    };
    let explicit_tool_count = hud["toolCount"].as_u64();
    let tools = explicit_tool_count
        .filter(|&total| total > 0)
        .or_else(tool_total)
        .or(explicit_tool_count);
    let hooks = counts["hooks"]
        .as_u64()
        .or_else(|| legacy_counts["hooks"].as_u64())
        .unwrap_or_default();
    let mcps = [counts, legacy_counts]
        .into_iter()
        .find_map(|counts| {
            counts["mcps"]
                .as_u64()
                .or_else(|| counts["mcpServers"].as_u64())
        })
        .unwrap_or_default();
    let errors = array(&hud["mcpErrors"])
        .iter()
        .filter(|value| clean_text(value).is_some())
        .count();
    let todos = array(&hud["todos"]);
    StatsSummary {
        tools,
        hooks: (hooks > 0).then_some(hooks),
        mcp: (mcps > 0 || errors > 0).then_some((mcps, errors)),
        todos: (!todos.is_empty()).then(|| {
            let done = todos
                .iter()
                .filter(|todo| todo["status"] == "completed")
                .count();
            (done, todos.len())
        }),
    }
}

fn call_count(count: u64, locale: InterfaceLocale) -> String {
    match locale {
        InterfaceLocale::Chinese => format!("{count} 次"),
        InterfaceLocale::English => {
            let unit = if count == 1 { "call" } else { "calls" };
            format!("{count} {unit}")
        }
    }
}

fn stats_detail_rows(
    section: StatsSection,
    hud: &Value,
    node: &Value,
    locale: InterfaceLocale,
) -> Vec<SharedString> {
    let config_names = |key| {
        [hud, &hud["configCounts"], &node["configCounts"]]
            .into_iter()
            .map(|source| strings(&source[key]))
            .find(|names| !names.is_empty())
            .unwrap_or_default()
    };
    match section {
        StatsSection::Tools => {
            let tools = stats_tools_hud(hud, node);
            let mut rows: Vec<_> = array(&tools["runningTools"])
                .iter()
                .filter_map(|tool| {
                    let name = clean_text(&tool["name"])?;
                    let running = locale.text("运行中", "Running");
                    let mut label = format!("{name} · {running}");
                    if let Some(target) = clean_text(&tool["target"]) {
                        label.push_str(" · ");
                        label.push_str(&target);
                    }
                    Some(SharedString::from(label))
                })
                .collect();
            let mut counts: Vec<_> = array(&tools["toolCounts"])
                .iter()
                .filter_map(|tool| {
                    let count = nonnegative_count(&tool["count"]).filter(|&count| count > 0)?;
                    Some((clean_text(&tool["name"])?, count))
                })
                .collect();
            counts.sort_by(|(a_name, a), (b_name, b)| b.cmp(a).then_with(|| a_name.cmp(b_name)));
            rows.extend(counts.into_iter().map(|(name, count)| {
                SharedString::from(format!("{name} · {}", call_count(count, locale)))
            }));
            rows
        }
        StatsSection::Hooks => config_names("hookNames"),
        StatsSection::Mcps => {
            let error_label = locale.text("错误", "Error");
            let mut rows: Vec<_> = strings(&hud["mcpErrors"])
                .into_iter()
                .map(|error| SharedString::from(format!("{error_label} · {error}")))
                .collect();
            rows.extend(config_names("mcpServerNames"));
            rows
        }
        StatsSection::Todos => array(&hud["todos"])
            .iter()
            .filter_map(|todo| {
                let marker = match todo["status"].as_str() {
                    Some("completed") => "✓",
                    Some("in_progress") => "▸",
                    _ => "○",
                };
                Some(SharedString::from(format!(
                    "{marker} {}",
                    clean_text(&todo["content"])?
                )))
            })
            .collect(),
    }
}

pub(super) fn stats_panel(
    summary: &StatsSummary,
    hud: &Value,
    node: &Value,
    expanded: Option<StatsSection>,
    locale: InterfaceLocale,
    skin: &matou_native_desktop::skin_engine::ResolvedSkin,
    mut button: impl FnMut(StatsSection, Stateful<Div>) -> Stateful<Div>,
) -> Div {
    let dark = skin.popover_is_dark();
    let palette = skin_popover_colors(skin);
    let (background, border, muted, body) = if skin.is_custom {
        (palette.panel, palette.border, palette.muted, palette.text)
    } else if dark {
        (rgb(0x1b1d21), rgb(0x2d3035), rgb(0xa0a7b2), rgb(0xe7e9ec))
    } else {
        (
            rgb(0xffffff),
            rgba(0x0000001a),
            rgb(0x6b7280),
            rgb(0x1f2328),
        )
    };
    let numeric_features = FontFeatures(std::sync::Arc::new(vec![("tnum".to_owned(), 1)]));
    let sections = [
        (
            StatsSection::Tools,
            locale.text("工具调用", "Tool calls"),
            Some(summary.tools.map_or_else(
                || locale.text("暂无统计", "Unavailable").to_owned(),
                |count| call_count(count, locale),
            )),
            if summary.tools.is_some() { body } else { muted },
        ),
        (
            StatsSection::Hooks,
            "Hooks",
            summary.hooks.map(|count| count.to_string()),
            body,
        ),
        (
            StatsSection::Mcps,
            "MCP",
            summary.mcp.map(|(count, errors)| {
                format!("{count} · {errors} {}", locale.text("错误", "errors"))
            }),
            if summary.mcp.is_some_and(|(_, errors)| errors > 0) {
                AgentState::Error.badge_color(dark)
            } else {
                body
            },
        ),
        (
            StatsSection::Todos,
            locale.text("待办", "Todos"),
            summary
                .todos
                .map(|(done, total)| format!("{done} / {total}")),
            body,
        ),
    ];
    let rows = sections
        .into_iter()
        .filter_map(|(section, label, value, color)| {
            let value = value?;
            let id = section.id();
            let details = stats_detail_rows(section, hud, node, locale);
            let expandable = !details.is_empty();
            let is_expanded = expandable && expanded == Some(section);
            let mut number = div()
                .whitespace_nowrap()
                .text_color(color)
                .child(footer_text(id, value));
            number
                .text_style()
                .get_or_insert_with(Default::default)
                .font_features = Some(numeric_features.clone());
            let heading = div()
                .id(id)
                .min_w_0()
                .flex()
                .items_center()
                .min_h(px(28.))
                .px(px(6.))
                .rounded(px(4.))
                .gap(px(10.))
                .text_size(px(12.))
                .line_height(px(19.2))
                .children(footer_bounds_probe(id))
                .child(
                    div()
                        .size(px(12.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(muted)
                        .when(expandable, |arrow| {
                            let path = if is_expanded {
                                "icons/chevron-down.svg"
                            } else {
                                "icons/chevron-right.svg"
                            };
                            arrow.child(svg().path(path).size(px(12.)).text_color(muted))
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .text_color(body)
                        .child(ui_text(label)),
                )
                .child(number);
            let heading = if expandable {
                button(
                    section,
                    heading
                        .cursor_pointer()
                        .hover(move |style| style.bg(palette.hover)),
                )
            } else {
                heading
            };
            Some(div().child(heading).when(is_expanded, |row| {
                row.child(
                    div()
                        .id(("stats-details", section as usize))
                        .children(footer_bounds_probe("stats-details"))
                        .max_h(px(174.))
                        .overflow_y_scroll()
                        .pl(px(28.))
                        .pr(px(6.))
                        .py(px(3.))
                        .text_size(px(11.))
                        .line_height(px(17.))
                        .text_color(muted)
                        .children(details.into_iter().enumerate().map(|(index, detail)| {
                            div().py(px(2.)).child(if index == 0 {
                                footer_text("stats-first-detail", detail)
                            } else {
                                ui_text(detail)
                            })
                        })),
                )
            }))
        });
    div()
        .w(px(360.))
        .max_w_full()
        .px(px(14.))
        .py(px(12.))
        .rounded(px(10.))
        .border_1()
        .border_color(border)
        .bg(background)
        .shadow(vec![if skin.is_custom {
            palette.menu_shadow()
        } else if dark {
            shadow(0x000000, 0.55, 18., 44.)
        } else {
            popover_colors(false).tooltip_shadow()
        }])
        .flex()
        .flex_col()
        .child(
            div()
                .mb(px(9.))
                .text_size(px(10.5))
                .line_height(px(16.8))
                .font_weight(FontWeight::MEDIUM)
                .text_color(muted)
                .child(footer_text("stats-title", stats_title(locale))),
        )
        .children(rows)
}

fn agents_tooltip(
    hud: &Value,
    locale: InterfaceLocale,
    dark: bool,
) -> Option<(String, AgentState, AgentsTooltip)> {
    let agents = hud["agents"].as_array();
    let rows: Vec<_> = if let Some(agents) = agents {
        agents
            .iter()
            .filter_map(AgentRow::from_projection)
            .collect()
    } else {
        strings(&hud["subagents"])
            .into_iter()
            .map(|label| AgentRow {
                label,
                detail: None,
                state: AgentState::Running,
                started_at: None,
                duration_ms: None,
            })
            .collect()
    };
    let count = if let Some(agents) = agents {
        agents.len() as u64
    } else {
        hud["subagentCount"].as_u64().unwrap_or(rows.len() as u64)
    };
    if count == 0 {
        return None;
    }
    let state = rows
        .iter()
        .map(|row| row.state)
        .max()
        .unwrap_or(AgentState::Other);
    Some((
        count.to_string(),
        state,
        AgentsTooltip {
            title: locale.text("子代理", "Agents"),
            rows,
            locale,
            dark,
        },
    ))
}

pub(super) fn agents_slot(
    hud: &Value,
    locale: InterfaceLocale,
    dark: bool,
    skin: &ResolvedSkin,
) -> Option<Stateful<Div>> {
    let (label, state, tooltip) = agents_tooltip(hud, locale, dark)?;
    let custom_hover = skin
        .is_custom
        .then_some(rgba(skin.palette.footer.breadcrumb_hover));
    let color = if skin.is_custom {
        rgba(match state {
            AgentState::Running => skin.palette.footer.usage_accent,
            AgentState::Warning => skin.footer_ext.cache_pill_text,
            AgentState::Error => skin.card_states.border_unread,
            AgentState::Waiting | AgentState::Other => skin.palette.footer.usage,
        })
    } else {
        state.badge_color(dark)
    };
    let has_live_duration = tooltip.rows.iter().any(|row| row.started_at.is_some());
    Some(
        div()
            .id("footer-agents")
            .flex_none()
            .whitespace_nowrap()
            .children(footer_bounds_probe("agents"))
            .px(px(3.))
            .py(px(1.))
            .rounded(px(4.))
            .text_color(color)
            .flex()
            .items_center()
            .gap(px(3.))
            .child(
                svg()
                    .path("icons/bot.svg")
                    .size(px(12.5))
                    .flex_none()
                    .text_color(color),
            )
            .child(footer_text("agents", label))
            .hover(move |style| {
                if let Some(hover) = custom_hover {
                    style.bg(hover)
                } else if dark {
                    style.bg(rgba(0xffffff14))
                } else {
                    let style = style.bg(rgba(0x1f28370f));
                    if color == rgb(AGENT_NEUTRAL_COLOR) {
                        style.text_color(rgb(0x57606a))
                    } else {
                        style
                    }
                }
            })
            .hoverable_tooltip(move |_, cx| {
                cx.new(|cx: &mut Context<AgentsTooltip>| {
                    if has_live_duration {
                        cx.spawn(async move |view, cx| {
                            loop {
                                cx.background_executor()
                                    .timer(std::time::Duration::from_secs(1))
                                    .await;
                                if view.update(cx, |_, cx| cx.notify()).is_err() {
                                    break;
                                }
                            }
                        })
                        .detach();
                    }
                    tooltip.clone()
                })
                .into()
            }),
    )
}

#[derive(Clone)]
pub(super) struct UsageWindow {
    pub label: SharedString,
    pub percent: f64,
    pub reset: Option<SharedString>,
}

impl UsageWindow {
    pub(super) fn summary(&self) -> String {
        let mut label = format!("{} {}", self.label, remaining_percent(100. - self.percent));
        if let Some(reset) = &self.reset {
            label.push_str(&format!(" · {reset}"));
        }
        label
    }

    pub(super) fn color(&self, dark: bool) -> Rgba {
        rgb(match (self.percent, dark) {
            (p, true) if p >= 90. => 0xf47067,
            (p, false) if p >= 90. => 0xcf222e,
            (p, true) if p >= 75. => 0xd29922,
            (p, false) if p >= 75. => 0x9a6700,
            (_, true) => 0x58a6ff,
            (_, false) => 0x0969da,
        })
    }
}

pub(super) fn usage_windows(hud: &Value, key: &str) -> Vec<UsageWindow> {
    array(&hud[key])
        .iter()
        .filter_map(|entry| {
            let percent = entry["usedPercent"].as_f64()?;
            Some(UsageWindow {
                label: clean_text(&entry["label"])?,
                percent: percent.clamp(0., 100.),
                reset: clean_text(&entry["resetText"]),
            })
        })
        .collect()
}

pub(super) fn footer_usage_windows(usages: &[&UsageWindow]) -> Vec<usize> {
    let preferred = ["5h", "Weekly"].into_iter().filter_map(|label| {
        usages
            .iter()
            .position(|usage| usage.label.eq_ignore_ascii_case(label))
    });
    let mut selected = preferred.collect::<Vec<_>>();
    for index in 0..usages.len() {
        if selected.len() == 2 {
            break;
        }
        if !selected.contains(&index) {
            selected.push(index);
        }
    }
    selected
}

pub(super) fn footer_quota_row(
    label: &str,
    remaining: f64,
    locale: InterfaceLocale,
    palette: FooterPalette,
    key: &'static str,
) -> Div {
    let label = if label.eq_ignore_ascii_case("Weekly") {
        locale.text("周", "week")
    } else {
        label
    };
    let width = 38.;
    let remaining = remaining.clamp(0., 100.);
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(3.))
        .h(px(11.))
        .text_size(px(9.))
        .line_height(px(11.))
        .children(footer_bounds_probe(key))
        .child(footer_text(key, label.to_owned()))
        .child(
            div()
                .w(px(width))
                .h(px(3.))
                .rounded_full()
                .overflow_hidden()
                .bg(rgba(palette.divider))
                .child(
                    div()
                        .relative()
                        .children(footer_bounds_probe(if key == "quota-first" {
                            "quota-first-fill"
                        } else {
                            "quota-second-fill"
                        }))
                        .w(px(width * remaining as f32 / 100.))
                        .h_full()
                        .rounded_full()
                        .bg(rgba(palette.usage_accent)),
                ),
        )
}

pub(super) fn quota_row(usage: &UsageWindow, dark: bool) -> Div {
    quota_row_with_colors(
        usage,
        usage.color(dark),
        rgb(if dark { 0x8b949e } else { 0x57606a }),
    )
}

fn quota_row_with_colors(usage: &UsageWindow, percent: Rgba, reset: Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(3.))
        .whitespace_nowrap()
        .child(ui_text(usage.label.clone()))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(percent)
                .child(ui_text(remaining_percent(100. - usage.percent))),
        )
        .children(
            usage
                .reset
                .as_ref()
                .map(|text| div().text_color(reset).child(ui_text(format!("· {text}")))),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn all_interactive_providers_read_the_same_optional_statistics() {
        let hud = json!({
            "model": "Claude Sonnet", "contextUsedTokens": 136_000, "contextWindowSize": 200_000,
            "contextGuard": {"cache": {"hitRatioPercent": 91.0}},
            "runningTools": [{"id":"r1","name":"Read","target":"notes.md"}],
            "toolCounts": [{"name":"Find","count":2}, {"name":"Zero","count":0}],
            "agents": [
                {"name":"Reader","status":"running","detail":"Indexing","startedAt":1_700_000_000_000.0},
                {"name":"Writer","status":"completed","durationMs":65_000},
                {"name":"Reviewer","status":"warning","detail":"Retrying"},
                {"name":"Runner","status":"failed","detail":"Stopped"}
            ],
            "configCounts": {"mcps":2,"hooks":1,"claudeMd":1,"rules":3},
            "hookNames": ["PostToolUse"], "mcpErrors": ["server offline","authentication failed"],
            "todos": [{"content":"Read","status":"completed"},{"content":"Check results","status":"in_progress"}]
        });
        for mode in ["claude-code", "antigravity", "codex"] {
            let projection = CodexHud::from_live(&Value::Null, &hud, mode);
            assert!(supports_details(mode));
            assert_eq!(projection.context_percent(), None);
            assert!(projection.has_context_window());
            assert_eq!(
                projection.full_model_label().unwrap().as_ref(),
                "Claude Sonnet (200K context)"
            );
            for locale in [InterfaceLocale::English, InterfaceLocale::Chinese] {
                assert_eq!(
                    stats_summary(&hud, &Value::Null, locale),
                    StatsSummary {
                        tools: Some(3),
                        hooks: Some(1),
                        mcp: Some((2, 2)),
                        todos: Some((1, 2)),
                    }
                );
            }
            let (label, state, tooltip) =
                agents_tooltip(&hud, InterfaceLocale::English, true).unwrap();
            assert_eq!(label, "4");
            assert_eq!(state.badge_color(true), rgb(0xf47067));
            let rows = &tooltip.rows;
            assert_eq!(rows[0].label.as_ref(), "Reader");
            assert_eq!(
                rows[0].detail.as_ref().map(|detail| detail.as_ref()),
                Some("Indexing")
            );
            assert_eq!(
                rows[0]
                    .elapsed(1_700_000_002_000., InterfaceLocale::English)
                    .as_deref(),
                Some("2s"),
            );
            assert_eq!(
                rows[1]
                    .elapsed(1_700_000_002_000., InterfaceLocale::English)
                    .as_deref(),
                Some("1m 5s"),
            );
        }
    }

    #[::core::prelude::v1::test]
    fn footer_stats_counts_legacy_tools_and_mcp_servers_without_errors() {
        let node = json!({
            "codexHud": {
                "runningTools": [{"name":"Read"}, {"name":" "}],
                "toolCounts": [{"name":"Find","count":2}, {"name":"Invalid","count":-1}]
            },
            "configCounts": {"mcpServers":4, "hooks":11}
        });
        let locale = InterfaceLocale::English;
        assert_eq!(
            stats_summary(&json!({"toolCount":0}), &node, locale),
            StatsSummary {
                tools: Some(3),
                hooks: Some(11),
                mcp: Some((4, 0)),
                ..StatsSummary::default()
            }
        );
        let hud = json!({
            "toolCount":8294,
            "toolCounts":[{"name":"Find","count":8}],
            "mcpErrors":["", "server offline", null],
            "contextWindowSize":200_000
        });
        assert_eq!(
            stats_summary(&hud, &Value::Null, locale),
            StatsSummary {
                tools: Some(8294),
                mcp: Some((0, 1)),
                ..StatsSummary::default()
            }
        );
        assert!(
            stats_summary(
                &json!({"runningTools":[{}],"agents":[{"name":"Reader"}],"contextPercent":34}),
                &Value::Null,
                locale,
            )
            .is_empty()
        );
        assert_eq!(
            stats_summary(&json!({"toolCounts": []}), &Value::Null, locale).tools,
            Some(0)
        );
        assert_eq!(
            stats_summary(&json!({"toolCount": 0}), &Value::Null, locale).tools,
            Some(0)
        );
        assert_eq!(
            stats_summary(&json!({"configCounts": {"hooks": 1}}), &Value::Null, locale).tools,
            None
        );
    }

    #[::core::prelude::v1::test]
    fn agent_rows_preserve_long_labels_and_resolve_state_colors_by_theme() {
        let name = "x".repeat(80);
        let row = AgentRow::from_projection(&json!({
            "label": name,
            "state": "waiting",
            "detail": "Waiting for a reply",
            "startedAt": 1000,
        }))
        .unwrap();
        assert_eq!(row.label.as_ref(), name);
        assert_eq!(
            row.detail.as_ref().map(|detail| detail.as_ref()),
            Some("Waiting for a reply")
        );
        assert_eq!(row.elapsed(2000., InterfaceLocale::English), None);
        for (dark, muted, blue, warning, error) in [
            (true, 0x8b949e, 0x4c8dff, 0xd29922, 0xf47067),
            (false, 0x57606a, 0x0969da, 0x9a6700, 0xcf222e),
        ] {
            let waiting = row.state.dot(dark);
            assert!(waiting.hollow);
            assert_eq!(waiting.color, rgb(muted));
            assert_eq!(row.state.detail_color(dark), rgb(muted));
            for (state, color) in [
                (AgentState::Running, blue),
                (AgentState::Warning, warning),
                (AgentState::Error, error),
            ] {
                let dot = state.dot(dark);
                assert!(!dot.hollow);
                assert_eq!(dot.color, rgb(color));
            }
            assert_eq!(AgentState::Error.detail_color(dark), rgb(error));
        }
    }

    #[::core::prelude::v1::test]
    fn quota_groups_keep_their_reset_times_and_thresholds() {
        let hud = json!({
            "usageWindows":[{"id":"current","label":"Current model","usedPercent":91,"resetText":"12:00"}],
            "allUsageWindows":[{"id":"other","label":"Other models","usedPercent":77},{"id":"invalid","label":"Malformed"}]
        });
        let current = usage_windows(&hud, "usageWindows");
        let groups = usage_windows(&hud, "allUsageWindows");
        assert_eq!(current[0].summary(), "Current model 9% · 12:00");
        assert_eq!(current[0].color(false), rgb(0xcf222e));
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].summary(), "Other models 23%");
        assert_eq!(groups[0].color(true), rgb(0xd29922));
    }

    #[::core::prelude::v1::test]
    fn footer_prefers_the_subscription_windows_and_keeps_real_partial_usage() {
        for (labels, expected) in [
            (vec!["Extra", "wEeKlY", "5H", "Other"], vec!["5H", "wEeKlY"]),
            (vec!["First", "Weekly", "Other"], vec!["Weekly", "First"]),
            (vec!["First", "Second", "Third"], vec!["First", "Second"]),
            (vec!["5h"], vec!["5h"]),
            (vec![], vec![]),
        ] {
            let usages: Vec<_> = labels
                .into_iter()
                .map(|label| UsageWindow {
                    label: label.into(),
                    percent: 0.,
                    reset: None,
                })
                .collect();
            let refs: Vec<_> = usages.iter().collect();
            let selected = footer_usage_windows(&refs);
            assert_eq!(
                selected
                    .into_iter()
                    .map(|index| usages[index].label.as_ref())
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }

    #[::core::prelude::v1::test]
    fn completed_todos_and_legacy_agent_states_use_the_same_pipeline() {
        let hud = json!({
            "agents": [{"label":"Legacy worker","state":"error","detail":"old shape"}],
            "todos": [{"content":"Test","status":"completed"}]
        });
        let locale = InterfaceLocale::Chinese;
        let (_, _, tooltip) = agents_tooltip(&hud, locale, false).unwrap();
        let rows = &tooltip.rows;
        assert_eq!(rows[0].label.as_ref(), "Legacy worker");
        assert_eq!(
            rows[0].detail.as_ref().map(|detail| detail.as_ref()),
            Some("old shape")
        );
        assert_eq!(rows[0].state.detail_color(false), rgb(0xcf222e));
        assert_eq!(
            stats_summary(&hud, &Value::Null, locale).todos,
            Some((1, 1))
        );
    }

    #[::core::prelude::v1::test]
    fn mapped_model_is_short_in_footer_and_complete_in_tooltip() {
        let hud = json!({
            "model": "Mt-Fable/sol 6.2",
            "contextWindowSize": 1_000_000
        });
        let projection = CodexHud::from_live(&Value::Null, &hud, "claude-code");
        assert_eq!(
            projection.model_label("claude-code").unwrap().as_ref(),
            "sol 6.2"
        );
        assert_eq!(
            projection.full_model_label().unwrap().as_ref(),
            "Mt-Fable/sol 6.2 (1M context)"
        );

        let with_effort = json!({
            "model": "Mt-Haiku/Gemini 4 Neon (High)",
            "contextWindowSize": 1_000_000
        });
        let projection = CodexHud::from_live(&Value::Null, &with_effort, "claude-code");
        assert_eq!(
            projection.model_label("claude-code").unwrap().as_ref(),
            "Neon"
        );
        assert_eq!(
            projection.full_model_label().unwrap().as_ref(),
            "Mt-Haiku/Gemini 4 Neon (High) (1M context)"
        );
    }

    #[::core::prelude::v1::test]
    fn footer_model_names_trim_only_known_prefixes_and_preserve_gemini_tiers() {
        for (full, short) in [
            ("anthropic/claude-opus-5-5 (xhigh)", "opus-5-5"),
            ("ANTHROPIC Claude Opus 5.5", "Opus 5.5"),
            ("models/openai GPT-5.4 (High)", "GPT-5.4"),
            ("xAI Grok", "Grok"),
            ("Google Gemini 4 Neon", "Neon"),
            ("gEmInI-3.8-Neon", "Neon"),
            ("Gemini 4 Hydrogen Sonar", "Hydrogen Sonar"),
            ("Gemini 3 Flash", "3 Flash"),
            ("Gemini 2.5 Pro", "2.5 Pro"),
            ("gemini-2.5-flash-thinking", "2.5-flash-thinking"),
            ("DeepSeek V3", "DeepSeek V3"),
            ("GLM 4.7", "GLM 4.7"),
            ("Kimi K2", "Kimi K2"),
            ("Claude", "Claude"),
            ("Gemini", "Gemini"),
            ("foo/", "foo/"),
            ("(High)", "(High)"),
        ] {
            for mode in ["claude-code", "codex", "antigravity", "dsh"] {
                let hud = CodexHud::from_live(&Value::Null, &json!({"model": full}), mode);
                assert_eq!(hud.model_label(mode).unwrap().as_ref(), short, "{full}");
                assert_eq!(hud.full_model_label().unwrap().as_ref(), full, "{full}");
            }
        }
        let empty = CodexHud::from_node(&json!({"model": " "}));
        assert!(empty.model_label("codex").is_none());
    }

    #[::core::prelude::v1::test]
    fn cache_capsule_keeps_fraction_and_estimated_lifetime_in_tooltip() {
        let cache = CacheHeat::from_value(&json!({
            "usedTokens": 100,
            "warm": true,
            "timing": "estimate",
            "hitRatioPercent": 99.3,
            "remainingSec": 660,
        }))
        .unwrap();
        let zh = InterfaceLocale::Chinese;
        let en = InterfaceLocale::English;
        assert_eq!(cache.compact_cache_label(zh), "99%·11m");
        assert_eq!(cache.cache_tooltip_label(zh), "缓存 99.3% · ~11m");
        assert_eq!(cache.cache_tooltip_label(en), "Cache 99.3% · ~11m");
        let hit_only = CacheHeat {
            hit: Some(99.75062344139651),
            remaining: None,
            ..cache
        };
        assert_eq!(hit_only.compact_cache_label(zh), ">99%");
        for (percent, expected) in [(100., "100%"), (0., "0%"), (0.2, "<1%")] {
            assert_eq!(CacheHeat { hit: Some(percent), ..hit_only }.compact_cache_label(zh), expected);
        }
        assert_eq!(cache_percent(99.99), ">99.9%");
        let expiring = CacheHeat {
            hit: None,
            remaining: Some(42),
            soon: true,
            ..cache
        };
        assert_eq!(expiring.compact_cache_label(en), "45s");
        assert_eq!(expiring.cache_tooltip_label(en), "Cache · ~45s");
        let unknown = CacheHeat {
            hit: None,
            remaining: None,
            ..cache
        };
        assert_eq!(unknown.compact_cache_label(zh), "缓存");
        assert_eq!(unknown.compact_cache_label(en), "Cache");
        let cold = CacheHeat {
            cold_since: Some(1),
            ..cache
        };
        assert_eq!(cold.tone().mark(), "❄");
        assert_eq!(cold.compact_cache_label(zh), "已冷");
        assert_eq!(cold.compact_cache_label(en), "Cold");
        assert_eq!(cold.cache_tooltip_label(zh), "缓存已冷");
        assert_eq!(cold.cache_tooltip_label(en), "Cache cold");
    }
}
