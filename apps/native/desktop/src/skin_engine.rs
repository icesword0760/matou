//! Resolves validated skin packs into versioned snapshots shared by all windows.
use std::{
    collections::BTreeMap,
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use matou_native_core::{
    sessions::InterfaceLocale,
    skin_pack::{
        CUSTOM_SIDEBAR_BG, CUSTOM_TERMINAL_BG, ChromeTone, DrawerFrameStyle, InstalledSkinEntry,
        MIN_CONTRAST, SKIN_EXTENSION, SkinCursorStyle, SkinPackError, SkinTokens, ThemeConfig,
        ValidatedSkinPack, check_critical_skin_contrast, contrast_ratio, custom_surface_ink,
        custom_terminal_ink, is_valid_skin_id, load_installed_skin, relative_luminance,
        scan_installed_skins, skins_directory,
    },
};
use matou_native_terminal::{CursorStyle, Theme};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::{
    skin_decorations::ResolvedDecorations,
    theme_tokens::{
        AppTheme, CardPalette, ChromePalette, FooterPalette, RecoveryWaterPalette, SettingsPalette,
        SidebarPalette, TabPalette, ThemePalette, ThemePreference, WorkspacePalette,
    },
};

pub use crate::skin_decorations::SkinRenderError;
pub use matou_native_core::skin_pack::{NotificationDrawerFrameSpec, SidebarBackdrop, SkinFill};

#[derive(Debug)]
pub struct ResolvedSkin {
    pub revision: u64,
    pub id: Option<String>,
    pub display_name: String,
    pub author: Option<String>,
    pub description: Option<String>,
    pub is_custom: bool,
    pub palette_summary: Vec<u32>,
    pub palette: ThemePalette,
    pub sidebar_backdrop: SidebarBackdrop,
    pub fills: ResolvedFills,
    pub sidebar_ext: SidebarExtendedStyles,
    pub topbar_ext: TopbarExtendedStyles,
    pub canvas_ext: CanvasExtendedStyles,
    pub card_states: CardStateStyles,
    pub terminal_ext: TerminalExtendedStyles,
    pub history: HistoryStyles,
    pub settings_ext: SettingsExtendedStyles,
    pub notification_drawer: NotificationDrawerStyles,
    pub popover: PopoverSurfaceStyles,
    pub footer_ext: FooterExtendedStyles,
    pub decorations: ResolvedDecorations,
    pub raw_validated_zip: Option<Arc<Vec<u8>>>,
    pub macos_traffic_lights: Option<ChromeTone>,
    has_card_header_fill: bool,
    pub has_card_body_fill: bool,
    has_topbar_fill: bool,
    has_settings_nav_fill: bool,
    has_provider_card_fill: bool,
    has_allocation_card_fill: bool,
    resolved_tokens: OnceLock<ResolvedTokens>,
    has_authored_accent: bool,
    pub provider_add_action: Option<SettingsActionStyle>,
}

#[derive(Debug)]
pub struct SettingsActionStyle {
    pub fill: SkinFill,
    pub hover_fill: SkinFill,
    pub text: u32,
    pub shadow: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedFills {
    pub sidebar_bg: SkinFill,
    pub sidebar_active_rail: SkinFill,
    pub canvas_bg: SkinFill,
    pub settings_primary: SkinFill,
    pub settings_primary_hover: SkinFill,
    pub notification_drawer_bg: SkinFill,
    pub topbar_bg: SkinFill,
    pub footer_bg: SkinFill,
    pub card_header_bg: SkinFill,
    pub card_body_bg: SkinFill,
    pub terminal_bg: SkinFill,
    pub settings_bg: SkinFill,
    pub settings_nav_bg: SkinFill,
    pub settings_table_header_bg: SkinFill,
    pub settings_provider_card_bg: SkinFill,
    pub settings_allocation_card_bg: SkinFill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceRole {
    Chrome,
    WorkspacePage,
    Document,
    Overlay,
    Bar,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedTokens {
    pub surface_base: u32,
    pub surface_elevated: u32,
    pub surface_sunken: u32,
    pub surface_chrome: u32,
    pub ink_primary: u32,
    pub ink_secondary: u32,
    pub ink_on_chrome: u32,
    pub ink_on_accent: u32,
    pub accent: SkinFill,
    pub accent_soft: u32,
    pub border: u32,
    pub border_strong: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
    pub info: u32,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceRolePalette {
    pub background: u32,
    pub surface_elevated: u32,
    pub surface_sunken: u32,
    pub text: u32,
    pub muted: u32,
    pub border: u32,
    pub border_strong: u32,
    /// Solid representative accent, with an AA-readable foreground.
    pub accent: u32,
    pub accent_text: u32,
    pub accent_soft: u32,
    pub hover_bg: u32,
    pub selected_bg: u32,
    pub selected_text: u32,
    pub input_bg: u32,
    pub input_border: u32,
    pub input_focus_border: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
    pub info: u32,
    pub radius_sm: f32,
    pub radius_md: f32,
    pub radius_lg: f32,
}

impl ResolvedTokens {
    fn from_skin(skin: &ResolvedSkin, authored: Option<&SkinTokens>) -> Self {
        let defaults = SkinTokens::default();
        let tokens = authored.unwrap_or(&defaults);
        let palette = &skin.palette;
        let accent = tokens
            .accent
            .clone()
            .unwrap_or_else(|| skin.fills.settings_primary.clone());
        Self {
            surface_base: tokens.surface_base.unwrap_or(palette.workspace.panel),
            surface_elevated: tokens.surface_elevated.unwrap_or(skin.settings_ext.card_bg),
            surface_sunken: tokens
                .surface_sunken
                .unwrap_or(palette.settings.input_background),
            surface_chrome: tokens.surface_chrome.unwrap_or(palette.sidebar.background),
            ink_primary: tokens.ink_primary.unwrap_or(palette.workspace.text),
            ink_secondary: tokens.ink_secondary.unwrap_or(palette.workspace.muted),
            ink_on_chrome: tokens.ink_on_chrome.unwrap_or(palette.sidebar.heading),
            ink_on_accent: tokens
                .ink_on_accent
                .unwrap_or(skin.settings_ext.primary_text),
            accent,
            accent_soft: tokens.accent_soft.unwrap_or(palette.workspace.accent_soft),
            border: tokens.border.unwrap_or(palette.workspace.line),
            border_strong: tokens
                .border_strong
                .unwrap_or(palette.workspace.line_strong),
            success: tokens.success.unwrap_or(skin.settings_ext.badge_cool_text),
            warning: tokens.warning.unwrap_or(skin.settings_ext.badge_warm_text),
            danger: tokens.danger.unwrap_or(skin.popover.danger_text),
            info: tokens.info.unwrap_or(palette.workspace.accent),
            radius_sm: tokens
                .radius_sm
                .unwrap_or(skin.settings_ext.table_header_radius),
            radius_md: tokens.radius_md.unwrap_or(skin.card_states.radius),
            radius_lg: tokens
                .radius_lg
                .unwrap_or(skin.notification_drawer.outer_radius),
        }
    }
}

// Role colors are safe to use on their own, including when a pack supplies
// translucent colors or a button gradient that crosses both luminance ranges.
fn readable_ink(ink: u32, background: u32) -> u32 {
    if contrast_ratio(ink, background) >= MIN_CONTRAST {
        return ink;
    }
    let target = contrasting_ink(background);
    let ink = composite(ink, background);
    let (mut low, mut high) = (0., 1.);
    for _ in 0..10 {
        let mid = (low + high) / 2.;
        if contrast_ratio(mix(ink, target, mid), background) >= MIN_CONTRAST {
            high = mid;
        } else {
            low = mid;
        }
    }
    let repaired = mix(ink, target, high);
    if contrast_ratio(repaired, background) >= MIN_CONTRAST {
        repaired
    } else {
        target
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SidebarExtendedStyles {
    pub active_rail_width: f32,
    pub unread_dot: u32,
    pub footer_text: u32,
    pub footer_active_bg: u32,
    pub footer_active_text: u32,
    pub scrollbar_thumb: u32,
    pub scrollbar_track: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopbarExtendedStyles {
    pub path_text: u32,
    pub tab_hover_bg: u32,
    pub tab_unread_dot: u32,
    pub close_hover_bg: u32,
    pub add_hover_bg: u32,
    pub icon: u32,
    pub icon_hover_bg: u32,
    pub icon_active_bg: u32,
    pub icon_active_fg: u32,
    pub window_controls_fg: u32,
    pub window_controls_hover_bg: u32,
    pub window_controls_close_hover_bg: u32,
    pub window_controls_close_hover_fg: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasExtendedStyles {
    pub split_divider: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CardStateStyles {
    pub header_border_bottom: u32,
    pub title_text: u32,
    pub title_unread_text: u32,
    pub provider_mark: u32,
    pub env_pill_bg: u32,
    pub env_pill_text: u32,
    pub unread_pill_bg: u32,
    pub unread_pill_text: u32,
    pub radius: f32,
    pub border_width: f32,
    pub border_normal: u32,
    pub border_focused: u32,
    pub border_unread: u32,
    pub border_unread_focused: u32,
    pub shadow_normal: u32,
    pub shadow_unread: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TerminalExtendedStyles {
    pub scrollbar_thumb: u32,
    pub scrollbar_track: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryStyles {
    pub background: u32,
    pub text: u32,
    pub muted: u32,
    pub quote_bg: u32,
    pub quote_border: u32,
    pub code_bg: u32,
    pub code_text: u32,
    pub link_text: u32,
    pub divider: u32,
    pub selection_bg: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsExtendedStyles {
    pub nav_active_bg: u32,
    pub nav_active_text: u32,
    pub card_bg: u32,
    pub card_muted_bg: u32,
    pub primary_text: u32,
    pub primary_shadow: u32,
    pub secondary_btn_bg: u32,
    pub secondary_btn_hover_bg: u32,
    pub secondary_btn_border: u32,
    pub secondary_btn_text: u32,
    pub table_header_bg: u32,
    pub table_header_text: u32,
    pub table_header_radius: f32,
    pub badge_warm_bg: u32,
    pub badge_warm_text: u32,
    pub badge_cool_bg: u32,
    pub badge_cool_text: u32,
    pub input_border: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NotificationDrawerStyles {
    pub outer_radius: f32,
    pub shadow: u32,
    pub title_text: u32,
    pub icon: u32,
    pub icon_hover_bg: u32,
    pub card_bg: u32,
    pub card_border: u32,
    pub card_radius: f32,
    pub card_source_text: u32,
    pub card_title_text: u32,
    pub card_body_text: u32,
    pub card_time_text: u32,
    pub scrollbar_thumb: u32,
    pub scrollbar_track: u32,
    pub switch_on_bg: u32,
    pub switch_on_knob: u32,
    pub switch_off_bg: u32,
    pub switch_knob: u32,
    pub footer_text: u32,
    pub frame: NotificationDrawerFrameSpec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopoverSurfaceStyles {
    pub background: u32,
    pub border: u32,
    pub shadow: u32,
    pub text: u32,
    pub muted: u32,
    pub hover_bg: u32,
    pub selected_bg: u32,
    pub selected_text: u32,
    pub danger_text: u32,
    pub danger_hover_bg: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopoverInputStyles {
    pub background: u32,
    pub border: u32,
    pub focus_border: u32,
    pub focus_ring: u32,
    pub text: u32,
    pub placeholder: u32,
    pub cursor: u32,
    pub selection: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FooterExtendedStyles {
    pub branch_text: u32,
    pub cache_pill_bg: u32,
    pub cache_pill_border: u32,
    pub cache_pill_text: u32,
    pub cache_pill_dot: u32,
}

impl ResolvedSkin {
    pub fn tokens(&self) -> &ResolvedTokens {
        self.resolved_tokens
            .get_or_init(|| ResolvedTokens::from_skin(self, None))
    }

    pub fn has_authored_accent(&self) -> bool {
        self.has_authored_accent
    }

    pub fn surface(&self, role: SurfaceRole) -> SurfaceRolePalette {
        let tokens = self.tokens();
        let palette = &self.palette;
        let base = composite(
            tokens.surface_base,
            if self.settings_is_dark() {
                BLACK
            } else {
                WHITE
            },
        );
        let workspace = composite(sample(&self.fills.settings_bg, 0.5), base);
        let (background, text, muted, hover, selected, selection_ink) = match role {
            SurfaceRole::Chrome => (
                palette.sidebar.background,
                palette.sidebar.heading,
                palette.sidebar.toolbar_text,
                palette.sidebar.task_hover,
                palette.sidebar.task_active,
                palette.sidebar.task_active_text,
            ),
            SurfaceRole::WorkspacePage => (
                workspace,
                palette.workspace.text,
                palette.workspace.muted,
                palette.settings.provider_hover,
                tokens.accent_soft,
                palette.workspace.accent,
            ),
            SurfaceRole::Document => (
                composite(
                    sample(&self.fills.terminal_bg, 0.5),
                    sample(&self.fills.card_body_bg, 0.5) | 0xff,
                ),
                rgb_to_rgba(palette.terminal.foreground),
                self.history.muted,
                alpha(self.history.text, 0x14),
                palette.terminal.effective_selection_rgba(),
                palette
                    .terminal
                    .selection_foreground
                    .map_or(self.history.text, rgb_to_rgba),
            ),
            SurfaceRole::Overlay => (
                composite(self.popover.background, workspace),
                self.popover.text,
                self.popover.muted,
                self.popover.hover_bg,
                self.popover.selected_bg,
                self.popover.selected_text,
            ),
            SurfaceRole::Bar => (
                composite(
                    sample(&self.fills.footer_bg, 0.5),
                    sample(&self.fills.card_header_bg, 0.5) | 0xff,
                ),
                palette.footer.text,
                palette.footer.usage,
                palette.footer.breadcrumb_hover,
                tokens.accent_soft,
                palette.footer.text,
            ),
        };
        let background = composite(background, base);
        let selected_bg = composite(selected, background);
        let accent = composite(sample(&tokens.accent, 0.5), background);
        SurfaceRolePalette {
            background,
            surface_elevated: composite(tokens.surface_elevated, background),
            surface_sunken: composite(tokens.surface_sunken, background),
            text: readable_ink(text, background),
            muted: readable_ink(muted, background),
            border: tokens.border,
            border_strong: tokens.border_strong,
            accent,
            accent_text: readable_ink(tokens.ink_on_accent, accent),
            accent_soft: tokens.accent_soft,
            hover_bg: composite(hover, background),
            selected_bg,
            selected_text: readable_ink(selection_ink, selected_bg),
            input_bg: composite(tokens.surface_sunken, background),
            input_border: tokens.border_strong,
            input_focus_border: accent,
            success: readable_ink(tokens.success, background),
            warning: readable_ink(tokens.warning, background),
            danger: readable_ink(tokens.danger, background),
            info: readable_ink(tokens.info, background),
            radius_sm: tokens.radius_sm,
            radius_md: tokens.radius_md,
            radius_lg: tokens.radius_lg,
        }
    }

    /// The color of the sidebar beneath the top-left window controls.
    pub fn sidebar_is_dark(&self) -> bool {
        let fill = &self.fills.sidebar_bg;
        let position = match fill {
            SkinFill::LinearGradient { angle_deg, .. } => 0.5 + 0.5 * angle_deg.to_radians().cos(),
            SkinFill::Solid(_) => 0.5,
        };
        is_dark(composite(
            sample(fill, position),
            self.palette.sidebar.background | 0xff,
        ))
    }

    pub fn topbar_is_dark(&self) -> bool {
        is_dark(composite(
            sample(&self.fills.topbar_bg, 0.5),
            self.palette.chrome.background | 0xff,
        ))
    }

    pub fn has_topbar_background(&self) -> bool {
        self.has_topbar_fill || !self.decorations.topbar_bg.is_empty()
    }

    pub(crate) fn has_settings_nav_background(&self) -> bool {
        self.has_settings_nav_fill || !self.decorations.settings_nav.is_empty()
    }

    pub(crate) fn has_settings_background(&self) -> bool {
        !self.decorations.settings_bg.is_empty()
            || self.fills.settings_bg != SkinFill::Solid(self.palette.workspace.panel)
    }

    pub fn has_extended_settings_popover_backdrop(&self) -> bool {
        self.has_allocation_card_fill
            || self.has_extended_provider_card()
            || self.has_settings_background()
    }

    pub fn opaque_settings_color(&self, color: u32) -> u32 {
        composite(color, self.palette.workspace.panel | 0xff)
    }

    pub(crate) fn has_extended_provider_card(&self) -> bool {
        self.has_provider_card_fill || !self.decorations.settings_cards.is_empty()
    }

    pub(crate) fn has_extended_allocation_card(&self) -> bool {
        self.has_allocation_card_fill
    }

    pub fn detached_header_is_dark(&self) -> bool {
        if self.detached_uses_card_header() {
            is_dark(composite(
                sample(&self.fills.card_header_bg, 0.5),
                self.palette.cards.background | 0xff,
            ))
        } else {
            self.topbar_is_dark()
        }
    }

    pub fn detached_uses_card_header(&self) -> bool {
        self.has_card_header_fill || !self.decorations.card_header.is_empty()
    }

    pub fn uses_terminal_background(&self, screen_background: u32) -> bool {
        screen_background == self.palette.terminal.background
            && (!self.decorations.terminal_bg.is_empty()
                || self.fills.terminal_bg != SkinFill::Solid((screen_background << 8) | 0xff))
    }

    pub fn card_header_is_dark(&self) -> bool {
        is_dark(composite(
            self.palette.cards.header,
            self.palette.cards.background | 0xff,
        ))
    }

    pub fn terminal_is_dark(&self) -> bool {
        is_dark(rgb_to_rgba(self.palette.terminal.background))
    }

    pub fn settings_is_dark(&self) -> bool {
        is_dark(self.palette.workspace.panel)
    }

    pub fn notification_drawer_is_dark(&self) -> bool {
        is_dark(composite(
            sample(&self.fills.notification_drawer_bg, 0.5),
            self.palette.sidebar.background | 0xff,
        ))
    }

    pub fn popover_is_dark(&self) -> bool {
        is_dark(self.popover_contrast_background())
    }

    fn popover_contrast_background(&self) -> u32 {
        composite(self.popover.background, self.settings_ext.card_bg | 0xff)
    }

    /// Foreground accent on the popover surface, independent of selected-row ink.
    pub fn popover_accent(&self) -> u32 {
        let background = self.popover_contrast_background();
        if self.has_authored_accent() {
            let accent = sample(&self.tokens().accent, 0.5);
            return [
                accent,
                self.palette.workspace.accent,
                self.popover.selected_bg,
            ]
            .into_iter()
            .find(|&color| contrast_ratio(color, background) >= MIN_CONTRAST)
            .unwrap_or_else(|| readable_ink(accent, background));
        }
        [
            self.settings_ext.nav_active_text,
            sample(&self.fills.settings_primary, 0.),
            sample(&self.fills.settings_primary, 1.),
            self.palette.workspace.accent,
            self.popover.selected_bg,
        ]
        .into_iter()
        .find(|&color| contrast_ratio(color, background) >= 4.5)
        .unwrap_or_else(|| contrasting_ink(background))
    }

    /// A solid action fill lets the text contrast be guaranteed across the button.
    pub fn popover_primary_bg(&self) -> u32 {
        let background = self.popover_contrast_background();
        let fill = &self.fills.settings_primary;
        if self.has_authored_accent() {
            return composite(sample(fill, 0.5), background);
        }
        let first = composite(sample(fill, 0.), background);
        let last = composite(sample(fill, 1.), background);
        let last_contrast = contrast_ratio(self.settings_ext.primary_text, last);
        // Keep the clearer endpoint when it preserves the authored button ink.
        if last_contrast >= 4.5
            && last_contrast > contrast_ratio(self.settings_ext.primary_text, first)
        {
            last
        } else {
            first
        }
    }

    pub fn popover_primary_text(&self) -> u32 {
        let background = self.popover_primary_bg();
        let text = self.settings_ext.primary_text;
        if contrast_ratio(text, background) >= 4.5 {
            text
        } else {
            contrasting_ink(background)
        }
    }

    pub fn popover_card_active_bg(&self) -> u32 {
        let background = self.popover_contrast_background();
        mix(
            background,
            composite(self.popover_accent(), background),
            0.12,
        )
    }

    pub fn popover_card_active_border(&self) -> u32 {
        if self.has_authored_accent() {
            let background = self.popover_contrast_background();
            return mix(
                composite(self.popover.border, background),
                composite(sample(&self.tokens().accent, 0.5), background),
                0.55,
            );
        }
        self.popover_accent()
    }

    pub fn popover_input(&self) -> PopoverInputStyles {
        let settings = self.palette.settings;
        let background = composite(
            settings.input_background,
            self.popover_contrast_background(),
        );
        let accent = self.popover_accent();
        let readable = |preferred: u32| {
            [preferred, self.popover.text]
                .into_iter()
                .find(|&color| contrast_ratio(color, background) >= 4.5)
                .unwrap_or_else(|| contrasting_ink(background))
        };
        let text = readable(settings.input_text);
        let selection = alpha(accent, 0x30);
        let (focus_border, focus_ring) = if self.has_authored_accent() {
            (self.popover_card_active_border(), alpha(accent, 0x26))
        } else {
            (settings.input_focus_line, settings.input_focus_ring)
        };
        PopoverInputStyles {
            background: settings.input_background,
            border: self.settings_ext.input_border,
            focus_border,
            focus_ring,
            text,
            placeholder: readable(self.popover.muted),
            cursor: readable(accent),
            selection: if contrast_ratio(text, composite(selection, background)) >= 4.5 {
                selection
            } else {
                alpha(contrasting_ink(text), 0x30)
            },
        }
    }
}

const WHITE: u32 = 0xffffffff;
const BLACK: u32 = 0x000000ff;

fn rgb_to_rgba(rgb: u32) -> u32 {
    (rgb << 8) | 0xff
}

fn alpha(color: u32, value: u8) -> u32 {
    (color & !0xff) | u32::from(value)
}

fn mix(from: u32, to: u32, amount: f32) -> u32 {
    let (from, to) = (from.to_be_bytes(), to.to_be_bytes());
    u32::from_be_bytes(std::array::from_fn(|i| {
        (f32::from(from[i]) * (1. - amount) + f32::from(to[i]) * amount).round() as u8
    }))
}

fn composite(color: u32, background: u32) -> u32 {
    mix(background, color | 0xff, f32::from(color as u8) / 255.)
}

fn sample(fill: &SkinFill, position: f32) -> u32 {
    fill.sample(position)
}

fn tint_fill(fill: &SkinFill, tint: u32, amount: f32) -> SkinFill {
    let tint_color = |color| alpha(mix(color, tint, amount), color as u8);
    match fill {
        SkinFill::Solid(color) => SkinFill::Solid(tint_color(*color)),
        SkinFill::LinearGradient { angle_deg, stops } => SkinFill::LinearGradient {
            angle_deg: *angle_deg,
            stops: stops
                .iter()
                .map(|&(color, stop)| (tint_color(color), stop))
                .collect(),
        },
    }
}

fn is_dark(color: u32) -> bool {
    // The crossover point where opaque white and black have equal WCAG contrast.
    relative_luminance(color) < 0.179
}

fn settings_accent_action(
    accent: &SkinFill,
    preferred_ink: Option<u32>,
    background: u32,
) -> (SkinFill, SkinFill, u32) {
    let representative = composite(sample(accent, 0.5), background);
    let opaque_fill = match accent {
        SkinFill::Solid(_) => SkinFill::Solid(representative),
        SkinFill::LinearGradient { angle_deg, stops } => SkinFill::LinearGradient {
            angle_deg: *angle_deg,
            stops: stops
                .iter()
                .map(|(color, offset)| (composite(*color, background), *offset))
                .collect(),
        },
    };
    let contrast_ok = |text| match &opaque_fill {
        SkinFill::Solid(color) => contrast_ratio(text, *color) >= MIN_CONTRAST,
        SkinFill::LinearGradient { stops, .. } => stops.iter().all(|(color, _)| {
            contrast_ratio(text, *color) >= MIN_CONTRAST
                && is_dark(*color) == is_dark(representative)
        }),
    };
    let ink = preferred_ink
        .filter(|&text| text as u8 == 0xff && contrast_ok(text))
        .unwrap_or_else(|| contrasting_ink(representative));
    let fill = if contrast_ok(ink) {
        opaque_fill
    } else {
        SkinFill::Solid(representative)
    };
    let hover = tint_fill(&fill, contrasting_ink(ink), 0.10);
    (fill, hover, ink)
}

fn contrasting_ink(background: u32) -> u32 {
    if is_dark(background) { WHITE } else { BLACK }
}

#[derive(Clone, Copy)]
struct Surface {
    bg: u32,
    fg: u32,
    muted: u32,
    dark: bool,
}

impl Surface {
    fn new(bg: u32, below: u32, fg: Option<u32>, muted: Option<u32>) -> Self {
        let bg = composite(bg, below | 0xff);
        let dark = is_dark(bg);
        let fg = fg.unwrap_or_else(|| custom_surface_ink(bg));
        Self {
            bg,
            fg,
            muted: muted.unwrap_or_else(|| mix(bg, fg, 0.72)),
            dark,
        }
    }

    fn wash(self, opacity: u8) -> u32 {
        alpha(self.fg, opacity)
    }

    fn raised(self, strength: f32) -> u32 {
        mix(self.bg, self.fg | 0xff, strength)
    }

    fn accent(self) -> u32 {
        if self.dark { 0x84bbffff } else { 0x225da7ff }
    }

    fn danger(self) -> u32 {
        if self.dark { 0xff9184ff } else { 0xa12e27ff }
    }

    fn shadow(self) -> u32 {
        if self.dark { 0x00000061 } else { 0x00000029 }
    }
}

pub fn resolve_builtin_skin(theme: AppTheme, revision: u64) -> Arc<ResolvedSkin> {
    let palette = *theme.palette();
    let ThemePalette {
        sidebar,
        tabs,
        workspace,
        chrome,
        cards,
        settings,
        footer,
        terminal,
        ..
    } = palette;
    let dark = theme == AppTheme::Dark;
    let sidebar_surface = Surface::new(
        sidebar.background,
        WHITE,
        Some(sidebar.heading),
        Some(sidebar.toolbar_text),
    );
    let terminal_surface = Surface::new(
        rgb_to_rgba(terminal.background),
        WHITE,
        Some(rgb_to_rgba(terminal.foreground)),
        None,
    );
    let drawer_bg = if dark { 0x212121ff } else { WHITE };
    let drawer_text = if dark { 0xdfdfdfff } else { 0x2f3547ff };
    let drawer_card_bg = if dark { 0xffffff0a } else { 0xf7f8faff };
    let (popover_bg, popover_border, popover_text, popover_muted, popover_hover, popover_danger) =
        if dark {
            (
                0x1c2128ff, 0x30363dff, 0xc9d1d9ff, 0x6e7681ff, 0x21262dff, 0xef7770ff,
            )
        } else {
            (WHITE, 0, 0x2f3547ff, 0x57606aff, 0xeceef3ff, 0xc5443eff)
        };
    Arc::new(ResolvedSkin {
        revision,
        id: None,
        display_name: if dark { "Dark" } else { "Light" }.into(),
        author: None,
        description: None,
        is_custom: false,
        palette_summary: vec![
            sidebar.background,
            chrome.background,
            cards.header,
            rgb_to_rgba(terminal.background),
            workspace.accent,
        ],
        palette,
        sidebar_backdrop: if cfg!(target_os = "macos") {
            SidebarBackdrop::Vibrant
        } else {
            SidebarBackdrop::Solid
        },
        fills: ResolvedFills {
            sidebar_bg: SkinFill::Solid(sidebar.background),
            sidebar_active_rail: SkinFill::LinearGradient {
                angle_deg: 180.,
                stops: vec![(0x67b9ffff, 0.), (0x287cffff, 0.42), (0x71bfffff, 1.)],
            },
            canvas_bg: SkinFill::Solid(cards.canvas),
            settings_primary: SkinFill::Solid(settings.language_primary),
            settings_primary_hover: SkinFill::Solid(settings.language_primary_hover),
            notification_drawer_bg: SkinFill::Solid(drawer_bg),
            topbar_bg: SkinFill::Solid(chrome.background),
            footer_bg: SkinFill::Solid(footer.background),
            card_header_bg: SkinFill::Solid(cards.header),
            card_body_bg: SkinFill::Solid(cards.background),
            terminal_bg: SkinFill::Solid(rgb_to_rgba(terminal.background)),
            settings_bg: SkinFill::Solid(workspace.panel),
            settings_nav_bg: SkinFill::Solid(settings.nav),
            settings_table_header_bg: SkinFill::Solid(settings.tabs),
            settings_provider_card_bg: SkinFill::Solid(workspace.panel),
            settings_allocation_card_bg: SkinFill::Solid(workspace.panel_muted),
        },
        sidebar_ext: SidebarExtendedStyles {
            active_rail_width: 2.,
            unread_dot: 0x58a6ffff,
            footer_text: sidebar.toolbar_text,
            footer_active_bg: sidebar.task_active,
            footer_active_text: sidebar.task_active_text,
            scrollbar_thumb: sidebar_surface.wash(0x40),
            scrollbar_track: 0,
        },
        topbar_ext: TopbarExtendedStyles {
            path_text: chrome.muted,
            tab_hover_bg: tabs.action_hover,
            tab_unread_dot: 0x58a6ffff,
            close_hover_bg: tabs.action_hover,
            add_hover_bg: tabs.action_hover,
            icon: tabs.action_text,
            icon_hover_bg: tabs.action_hover,
            icon_active_bg: workspace.accent_soft,
            icon_active_fg: workspace.accent,
            window_controls_fg: chrome.text,
            window_controls_hover_bg: tabs.action_hover,
            window_controls_close_hover_bg: 0xc42b1cff,
            window_controls_close_hover_fg: WHITE,
        },
        canvas_ext: CanvasExtendedStyles {
            split_divider: workspace.line,
        },
        card_states: CardStateStyles {
            header_border_bottom: workspace.line,
            title_text: cards.title,
            title_unread_text: workspace.accent,
            provider_mark: workspace.accent,
            env_pill_bg: cards.child_badge_background,
            env_pill_text: cards.environment_text,
            unread_pill_bg: workspace.accent_soft,
            unread_pill_text: workspace.accent,
            radius: 10.,
            border_width: 1.,
            border_normal: workspace.line,
            border_focused: workspace.accent,
            border_unread: workspace.accent_line,
            border_unread_focused: workspace.accent,
            shadow_normal: 0x00000029,
            shadow_unread: workspace.accent_soft,
        },
        terminal_ext: TerminalExtendedStyles {
            scrollbar_thumb: terminal_surface.wash(0x40),
            scrollbar_track: 0,
        },
        history: HistoryStyles {
            background: if dark {
                terminal_surface.bg
            } else {
                0xf7f8fbff
            },
            text: if dark {
                terminal_surface.fg
            } else {
                0x303848ff
            },
            muted: 0x8d95a7ff,
            quote_bg: workspace.panel_muted,
            quote_border: workspace.accent_line,
            code_bg: workspace.panel_muted,
            code_text: workspace.text,
            link_text: workspace.accent,
            divider: workspace.line,
            selection_bg: if dark { 0x264f78ff } else { 0xb5d5ffff },
        },
        settings_ext: SettingsExtendedStyles {
            nav_active_bg: settings.selected_tab,
            nav_active_text: workspace.accent,
            card_bg: workspace.panel,
            card_muted_bg: workspace.panel_muted,
            primary_text: WHITE,
            primary_shadow: alpha(settings.language_primary, 0x40),
            secondary_btn_bg: settings.provider_action_background,
            secondary_btn_hover_bg: settings.provider_hover,
            secondary_btn_border: workspace.line,
            secondary_btn_text: settings.provider_action_text,
            table_header_bg: settings.tabs,
            table_header_text: settings.provider_text,
            table_header_radius: 8.,
            badge_warm_bg: 0xd99d3c26,
            badge_warm_text: sidebar.relink_text,
            badge_cool_bg: workspace.accent_soft,
            badge_cool_text: workspace.accent,
            input_border: workspace.line_strong,
        },
        notification_drawer: NotificationDrawerStyles {
            outer_radius: 12.,
            shadow: if dark { 0x00000061 } else { 0x0000001a },
            title_text: drawer_text,
            icon: 0xdfdfdfff,
            icon_hover_bg: 0xffffff0f,
            card_bg: drawer_card_bg,
            card_border: 0,
            card_radius: 8.,
            card_source_text: drawer_text,
            card_title_text: drawer_text,
            card_body_text: drawer_text,
            card_time_text: 0x898989ff,
            scrollbar_thumb: 0xffffff33,
            scrollbar_track: 0,
            switch_on_bg: workspace.accent,
            switch_on_knob: WHITE,
            switch_off_bg: 0xffffff33,
            switch_knob: WHITE,
            footer_text: 0x7b7b7bff,
            frame: NotificationDrawerFrameSpec::default(),
        },
        popover: PopoverSurfaceStyles {
            background: popover_bg,
            border: popover_border,
            shadow: if dark { 0x00000080 } else { 0x0000001a },
            text: popover_text,
            muted: popover_muted,
            hover_bg: popover_hover,
            selected_bg: 0x58a6ff1a,
            selected_text: 0x58a6ffff,
            danger_text: popover_danger,
            danger_hover_bg: alpha(popover_danger, 0x18),
        },
        footer_ext: FooterExtendedStyles {
            branch_text: footer.breadcrumb,
            cache_pill_bg: workspace.accent_soft,
            cache_pill_border: workspace.accent_line,
            cache_pill_text: footer.usage_accent,
            cache_pill_dot: footer.usage_accent,
        },
        decorations: ResolvedDecorations::default(),
        raw_validated_zip: None,
        macos_traffic_lights: None,
        has_card_header_fill: false,
        has_card_body_fill: false,
        has_topbar_fill: false,
        has_settings_nav_fill: false,
        has_provider_card_fill: false,
        has_allocation_card_fill: false,
        resolved_tokens: OnceLock::new(),
        has_authored_accent: false,
        provider_add_action: None,
    })
}

/// Run on a background executor. The pack already contains the effective typed
/// values of whitelisted overrides, so derivation sees the final base colors.
pub fn resolve_custom_skin(
    pack: ValidatedSkinPack,
    revision: u64,
    scale_factor: f32,
) -> Result<Arc<ResolvedSkin>, SkinRenderError> {
    let ValidatedSkinPack {
        id,
        manifest,
        assets,
        raw_zip_bytes,
        ..
    } = pack;
    let zones = manifest.effective_zones();
    let sidebar = zones.sidebar;
    let topbar = zones.topbar;
    let settings = zones.settings;
    let card = zones.card;
    let terminal = zones.terminal;
    let drawer = zones.notification_drawer;
    let footer = zones.footer;
    let history = zones.history;
    let popover = zones.popover;
    let stock = AppTheme::Light.palette();

    let has_sidebar_fill = sidebar.background.is_some();
    let sidebar_bg = sidebar
        .background
        .unwrap_or(SkinFill::Solid(CUSTOM_SIDEBAR_BG));
    let side = Surface::new(sample(&sidebar_bg, 0.5), WHITE, sidebar.text, sidebar.muted);
    let side_accent = sidebar.accent_icon.unwrap_or_else(|| side.accent());
    let sidebar_active_rail = sidebar.active_rail.unwrap_or(SkinFill::Solid(side_accent));
    let side_hover = sidebar.task_hover_bg.unwrap_or_else(|| side.wash(0x14));
    let side_active = sidebar.task_active_bg.unwrap_or_else(|| side.wash(0x22));
    let side_active_text = sidebar.task_active_text.unwrap_or(side.fg);
    let side_badge = sidebar.badge_bg.unwrap_or_else(|| side.raised(0.12));

    let topbar_bg = topbar.background.unwrap_or(stock.chrome.background);
    let top = Surface::new(topbar_bg, WHITE, topbar.text, topbar.muted);
    let top_hover = topbar.tab_hover_bg.unwrap_or_else(|| top.wash(0x14));
    let top_border = topbar.border.unwrap_or_else(|| top.wash(0x24));
    let top_icon = topbar.icon.unwrap_or(top.muted);
    let top_icon_hover = topbar.icon_hover_bg.unwrap_or(top_hover);
    let top_active_bg = topbar.active_tab_bg.unwrap_or_else(|| top.raised(0.09));

    let canvas_bg = zones
        .canvas
        .background
        .unwrap_or(SkinFill::Solid(stock.cards.canvas));
    let canvas_color = sample(&canvas_bg, 0.5);
    let canvas = Surface::new(canvas_color, WHITE, None, None);

    let terminal_bg = terminal.background.unwrap_or(CUSTOM_TERMINAL_BG);
    let terminal_default = if is_dark(terminal_bg) {
        Theme::DARK
    } else {
        Theme::LIGHT
    };
    let terminal_fg = terminal
        .foreground
        .unwrap_or_else(|| custom_terminal_ink(terminal_bg));
    let term = Surface::new(
        terminal_bg | 0xff,
        canvas.bg,
        Some(terminal_fg | 0xff),
        None,
    );
    let terminal_theme = Theme {
        background: terminal_bg >> 8,
        foreground: terminal_fg >> 8,
        cursor: terminal
            .cursor
            .map_or(terminal_default.cursor, |color| color >> 8),
        cursor_accent: terminal
            .cursor_accent
            .map_or(terminal_bg >> 8, |color| color >> 8),
        selection_background: terminal
            .selection_background
            .map_or(terminal_default.selection_background, |color| color >> 8),
        selection_background_rgba: terminal.selection_background,
        selection_foreground: terminal.selection_foreground.map(|color| color >> 8),
        default_cursor_style: match terminal.cursor_style {
            Some(SkinCursorStyle::Bar) => CursorStyle::Bar,
            Some(SkinCursorStyle::Block) => CursorStyle::Block,
            Some(SkinCursorStyle::Underline) => CursorStyle::Underline,
            Some(SkinCursorStyle::BlockHollow) => CursorStyle::BlockHollow,
            None => terminal_default.default_cursor_style,
        },
        search_match_background: terminal
            .search_match_bg
            .unwrap_or(terminal_default.search_match_background),
        search_active_background: terminal
            .search_active_bg
            .unwrap_or(terminal_default.search_active_background),
        ansi: terminal.ansi.map_or(terminal_default.ansi, |colors| {
            colors.map(|color| color >> 8)
        }),
    };

    let card_header = card.header_bg.unwrap_or(stock.cards.header);
    let card_body = card.body_bg.unwrap_or(terminal_bg);
    let body = Surface::new(card_body, canvas.bg, None, None);
    let header = Surface::new(card_header, body.bg, card.title_text, None);
    let card_accent = card.provider_mark.unwrap_or_else(|| header.accent());
    let card_unread = card.title_unread_text.unwrap_or_else(|| header.danger());
    let header_icon = card.header_icon.unwrap_or(header.muted);
    let header_hover = card
        .header_icon_hover_bg
        .unwrap_or_else(|| header.wash(0x18));
    let env_pill_bg = card.env_pill_bg.unwrap_or_else(|| header.raised(0.12));
    let unread_pill_bg = card
        .unread_pill_bg
        .unwrap_or_else(|| mix(header.bg, card_unread, 0.18));
    let card_states = CardStateStyles {
        header_border_bottom: card
            .header_border_bottom
            .unwrap_or_else(|| header.wash(0x22)),
        title_text: header.fg,
        title_unread_text: card_unread,
        provider_mark: card_accent,
        env_pill_bg,
        env_pill_text: card
            .env_pill_text
            .unwrap_or_else(|| Surface::new(env_pill_bg, header.bg, None, None).fg),
        unread_pill_bg,
        unread_pill_text: card.unread_pill_text.unwrap_or(card_unread),
        radius: card.radius.unwrap_or(10.),
        border_width: card.border_width.unwrap_or(1.),
        border_normal: card.border_normal.unwrap_or_else(|| canvas.wash(0x44)),
        border_focused: card.border_focused.unwrap_or(card_accent),
        border_unread: card.border_unread.unwrap_or(card_unread),
        border_unread_focused: card
            .border_unread_focused
            .unwrap_or_else(|| mix(card_unread, header.fg | 0xff, 0.20)),
        shadow_normal: card.shadow_normal.unwrap_or_else(|| body.shadow()),
        shadow_unread: card
            .shadow_unread
            .unwrap_or_else(|| alpha(card_unread, 0x44)),
    };

    let settings_bg = settings.background.unwrap_or(stock.workspace.panel);
    let setting = Surface::new(settings_bg, WHITE, settings.text, settings.muted);
    let settings_nav = settings.nav_bg.unwrap_or_else(|| setting.raised(0.05));
    let nav = Surface::new(settings_nav, setting.bg, settings.nav_text, None);
    let settings_card = settings.card_bg.unwrap_or(settings_bg);
    let settings_muted_card = settings
        .card_muted_bg
        .unwrap_or_else(|| setting.raised(0.05));
    let settings_line = settings.line.unwrap_or_else(|| setting.wash(0x24));
    let settings_line_strong = settings.line_strong.unwrap_or_else(|| setting.wash(0x3d));
    let has_primary_fill = settings.primary_fill.is_some();
    let settings_primary = settings
        .primary_fill
        .unwrap_or(SkinFill::Solid(setting.accent()));
    let provider_add_accent = sample(&settings_primary, 0.5);
    let authored_accent = manifest
        .tokens
        .as_ref()
        .and_then(|tokens| tokens.accent.as_ref());
    let settings_accent = authored_accent
        .map(|fill| readable_ink(sample(fill, 0.5), setting.bg))
        .unwrap_or(provider_add_accent);
    let water_color = zones
        .canvas
        .water_color
        .or_else(|| has_primary_fill.then_some(settings_accent))
        .or_else(|| has_sidebar_fill.then(|| sample(&sidebar_bg, 0.5)))
        .unwrap_or(card_accent);
    let button = Surface::new(provider_add_accent, setting.bg, settings.primary_text, None);
    let settings_primary_hover = settings.primary_hover_fill.unwrap_or_else(|| {
        tint_fill(
            &settings_primary,
            if button.dark { WHITE } else { BLACK },
            0.10,
        )
    });
    let provider_shadow = settings
        .primary_shadow
        .unwrap_or_else(|| alpha(provider_add_accent, 0x40));
    let (
        settings_primary,
        settings_primary_hover,
        primary_text,
        primary_shadow,
        provider_add_action,
    ) = if let Some(accent) = authored_accent {
        let (fill, hover, text) = settings_accent_action(
            accent,
            manifest
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.ink_on_accent),
            setting.bg,
        );
        (
            fill,
            hover,
            text,
            alpha(settings_accent, 0x33),
            Some(SettingsActionStyle {
                fill: settings_primary,
                hover_fill: settings_primary_hover,
                text: button.fg,
                shadow: provider_shadow,
            }),
        )
    } else {
        (
            settings_primary,
            settings_primary_hover,
            button.fg,
            provider_shadow,
            None,
        )
    };
    let settings_selection = authored_accent
        .map(|fill| {
            manifest
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.accent_soft)
                .unwrap_or_else(|| alpha(sample(fill, 0.5), 0x22))
        })
        .unwrap_or_else(|| alpha(settings_accent, 0x22));
    let settings_secondary = settings
        .secondary_btn_bg
        .unwrap_or_else(|| setting.raised(0.06));
    let secondary = Surface::new(
        settings_secondary,
        setting.bg,
        settings.secondary_btn_text,
        None,
    );
    let table_header_bg = settings
        .table_header_bg
        .unwrap_or_else(|| setting.raised(0.08));
    let table_header = Surface::new(
        table_header_bg,
        setting.bg,
        settings.table_header_text,
        None,
    );
    let warm_bg =
        settings
            .badge_warm_bg
            .unwrap_or(if setting.dark { 0x50361aff } else { 0xffebbcff });
    let cool_bg =
        settings
            .badge_cool_bg
            .unwrap_or(if setting.dark { 0x20394fff } else { 0xdeeefcff });
    let settings_ext = SettingsExtendedStyles {
        nav_active_bg: settings.nav_active_bg.unwrap_or(settings_card),
        nav_active_text: settings.nav_active_text.unwrap_or(settings_accent),
        card_bg: settings_card,
        card_muted_bg: settings_muted_card,
        primary_text,
        primary_shadow,
        secondary_btn_bg: settings_secondary,
        secondary_btn_hover_bg: settings
            .secondary_btn_hover_bg
            .unwrap_or_else(|| secondary.raised(0.10)),
        secondary_btn_border: settings.secondary_btn_border.unwrap_or(settings_line),
        secondary_btn_text: secondary.fg,
        table_header_bg,
        table_header_text: table_header.fg,
        table_header_radius: settings.table_header_radius.unwrap_or(8.),
        badge_warm_bg: warm_bg,
        badge_warm_text: settings
            .badge_warm_text
            .unwrap_or_else(|| Surface::new(warm_bg, setting.bg, None, None).fg),
        badge_cool_bg: cool_bg,
        badge_cool_text: settings
            .badge_cool_text
            .unwrap_or_else(|| Surface::new(cool_bg, setting.bg, None, None).fg),
        input_border: settings.input_border.unwrap_or(settings_line_strong),
    };
    let input_bg = settings.input_bg.unwrap_or(settings_card);
    let input = Surface::new(input_bg, setting.bg, settings.input_text, None);

    let history_bg = history.background.unwrap_or(terminal_bg);
    let history_text = history.text.or_else(|| {
        (history.background.is_none() || is_dark(history_bg) == term.dark).then_some(terminal_fg)
    });
    let history_surface = Surface::new(history_bg, term.bg, history_text, history.muted);
    let history_styles = HistoryStyles {
        background: history_bg,
        text: history_surface.fg,
        muted: history_surface.muted,
        quote_bg: history
            .quote_bg
            .unwrap_or_else(|| history_surface.wash(0x12)),
        quote_border: history
            .quote_border
            .unwrap_or_else(|| history_surface.wash(0x60)),
        code_bg: history
            .code_bg
            .unwrap_or_else(|| history_surface.raised(0.06)),
        code_text: history.code_text.unwrap_or(history_surface.fg),
        link_text: history
            .link_text
            .unwrap_or_else(|| history_surface.accent()),
        divider: history
            .divider
            .unwrap_or_else(|| history_surface.wash(0x24)),
        selection_bg: history
            .selection_bg
            .unwrap_or_else(|| terminal_theme.effective_selection_rgba()),
    };

    let notification_drawer_bg = drawer.background.unwrap_or_else(|| sidebar_bg.clone());
    let drawer_shell = Surface::new(
        sample(&notification_drawer_bg, 0.5),
        side.bg,
        drawer.title_text,
        None,
    );
    let drawer_card_bg = drawer.card_bg.unwrap_or(card_body);
    let drawer_card = Surface::new(
        drawer_card_bg,
        drawer_shell.bg,
        drawer.card_title_text,
        drawer.card_source_text,
    );
    let outer_radius = drawer.outer_radius.unwrap_or(12.);
    let mut frame = drawer.frame.unwrap_or_default();
    if frame.effective_style() == DrawerFrameStyle::Rounded {
        frame.stroke.get_or_insert_with(|| drawer_shell.wash(0x47));
        frame
            .corner_radius
            .get_or_insert_with(|| (outer_radius - frame.inset.unwrap_or(5.).max(0.)).max(0.));
    }
    let branded_drawer_switch =
        authored_accent.map(|fill| readable_ink(sample(fill, 0.5), drawer_shell.bg));
    let drawer_knob = drawer.switch_knob.unwrap_or(WHITE);
    let notification_drawer = NotificationDrawerStyles {
        outer_radius,
        shadow: drawer.shadow.unwrap_or_else(|| drawer_shell.shadow()),
        title_text: drawer_shell.fg,
        icon: drawer.icon.unwrap_or(drawer_shell.fg),
        icon_hover_bg: drawer
            .icon_hover_bg
            .unwrap_or_else(|| drawer_shell.wash(0x1c)),
        card_bg: drawer_card_bg,
        card_border: drawer.card_border.unwrap_or_else(|| drawer_card.wash(0x22)),
        card_radius: drawer.card_radius.unwrap_or(9.),
        card_source_text: drawer_card.muted,
        card_title_text: drawer_card.fg,
        card_body_text: drawer.card_body_text.unwrap_or(drawer_card.fg),
        card_time_text: drawer.card_time_text.unwrap_or(drawer_card.muted),
        scrollbar_thumb: drawer
            .scrollbar_thumb
            .unwrap_or_else(|| drawer_shell.wash(0x47)),
        scrollbar_track: drawer.scrollbar_track.unwrap_or(0),
        switch_on_bg: branded_drawer_switch
            .or(drawer.switch_on_bg)
            .unwrap_or_else(|| drawer_shell.accent()),
        switch_on_knob: branded_drawer_switch
            .map(|track| readable_ink(drawer_knob, track))
            .unwrap_or(drawer_knob),
        switch_off_bg: drawer
            .switch_off_bg
            .unwrap_or_else(|| drawer_shell.wash(0x33)),
        switch_knob: drawer_knob,
        footer_text: drawer.footer_text.unwrap_or(drawer_shell.fg),
        frame,
    };

    let popover_bg = popover.background.unwrap_or(settings_card);
    let popup = Surface::new(popover_bg, setting.bg, popover.text, popover.muted);
    let popup_selected_bg = if authored_accent.is_some() {
        settings_selection
    } else {
        popover
            .selected_bg
            .unwrap_or_else(|| alpha(popup.accent(), 0x22))
    };
    let selected_surface = composite(popup_selected_bg, popup.bg);
    let popup_selected_text = if let Some(fill) = authored_accent {
        readable_ink(sample(fill, 0.5), selected_surface)
    } else {
        popover.selected_text.unwrap_or_else(|| {
            let accent = popup.accent();
            if contrast_ratio(accent, selected_surface) >= 4.5 {
                accent
            } else {
                contrasting_ink(selected_surface)
            }
        })
    };
    let popup_danger = popover.danger_text.unwrap_or_else(|| popup.danger());
    let popover_styles = PopoverSurfaceStyles {
        background: popover_bg,
        border: popover.border.unwrap_or_else(|| popup.wash(0x2e)),
        shadow: popover.shadow.unwrap_or_else(|| popup.shadow()),
        text: popup.fg,
        muted: popup.muted,
        hover_bg: popover.hover_bg.unwrap_or_else(|| popup.raised(0.07)),
        selected_bg: popup_selected_bg,
        selected_text: popup_selected_text,
        danger_text: popup_danger,
        danger_hover_bg: popover
            .danger_hover_bg
            .unwrap_or_else(|| alpha(popup_danger, 0x18)),
    };

    let footer_bg = footer.background.unwrap_or(card_header);
    let foot = Surface::new(footer_bg, body.bg, footer.text, footer.muted);
    let footer_accent = footer.accent.unwrap_or_else(|| foot.accent());
    let footer_ext = FooterExtendedStyles {
        branch_text: footer.branch_text.unwrap_or(footer_accent),
        cache_pill_bg: footer
            .cache_pill_bg
            .unwrap_or_else(|| alpha(footer_accent, 0x26)),
        cache_pill_border: footer
            .cache_pill_border
            .unwrap_or_else(|| alpha(footer_accent, 0x66)),
        cache_pill_text: footer.cache_pill_text.unwrap_or(footer_accent),
        cache_pill_dot: footer.cache_pill_dot.unwrap_or(footer_accent),
    };
    let sidebar_divider = sidebar.divider.unwrap_or_else(|| side.wash(0x28));
    let sidebar_icon_muted = sidebar.icon_muted.unwrap_or(side.muted);
    let palette = ThemePalette {
        workspace: WorkspacePalette {
            canvas: canvas_color,
            panel: settings_bg,
            panel_muted: settings_muted_card,
            text: setting.fg,
            muted: setting.muted,
            faint: setting.raised(0.50),
            line: settings_line,
            line_strong: settings_line_strong,
            accent: settings_accent,
            accent_soft: settings_selection,
            accent_line: alpha(settings_accent, 0x47),
        },
        chrome: ChromePalette {
            shell: side.bg,
            stage: canvas_color,
            background: topbar_bg,
            text: top.fg,
            muted: top.muted,
            divider: top_border,
        },
        sidebar: SidebarPalette {
            divider: sidebar_divider,
            glass_stops: [0., 0.5, 1.].map(|position| sample(&sidebar_bg, position)),
            glass_highlight: side.wash(0x16),
            heading: side.fg,
            new_workspace: side.fg,
            workspace_name: sidebar.workspace_text.unwrap_or(side.fg),
            task_text: sidebar.task_text.unwrap_or(side.muted),
            task_active_text: side_active_text,
            task_active: side_active,
            task_hover: side_hover,
            badge_background: side_badge,
            badge_text: sidebar
                .badge_text
                .unwrap_or_else(|| Surface::new(side_badge, side.bg, None, None).fg),
            background: side.bg,
            action_hover: side_hover,
            control_hover: side_hover,
            icon: sidebar.icon.unwrap_or(side.fg),
            icon_muted: sidebar_icon_muted,
            chevron: sidebar_icon_muted,
            accent_icon: side_accent,
            toolbar_text: sidebar.footer_text.unwrap_or(side.muted),
            relink_text: side_accent,
            relink_background: side.raised(0.06),
            relink_line: alpha(side_accent, 0x40),
            relink_hover: alpha(side_accent, 0x26),
            invalid_text: side.danger(),
            invalid_background: alpha(side.danger(), 0x1a),
            bell: sidebar.icon.unwrap_or(side.fg),
            bell_badge_border: sidebar.bell_badge_border.unwrap_or(side.bg),
        },
        tabs: TabPalette {
            bar: topbar_bg,
            inactive_text: top.muted,
            hover_text: top.fg,
            active_text: topbar
                .active_tab_text
                .unwrap_or_else(|| Surface::new(top_active_bg, top.bg, None, None).fg),
            active_background: top_active_bg,
            action_text: top_icon,
            action_hover_text: top.fg,
            action_hover: top_hover,
            add_background: topbar.add_bg.unwrap_or_else(|| top.raised(0.06)),
        },
        cards: CardPalette {
            canvas: canvas_color,
            background: card_body,
            header: card_header,
            title: header.fg,
            environment_text: card_states.env_pill_text,
            compact_background: card_header,
            compact_text: header.muted,
            compact_title: header.fg,
            child_badge_text: card_states.env_pill_text,
            child_badge_background: card_states.env_pill_bg,
            child_badge_line: card_states.header_border_bottom,
            fork_text: card_accent,
            edge_intent: alpha(card_accent, 0x24),
            edge_intent_progress: card_accent,
            action_text: header_icon,
            action_text_hover: header.fg,
            action_hover: header_hover,
            remove_hover: alpha(header.danger(), 0x24),
            stopped_background: card_body,
            stopped_text: body.muted,
            stopped_header: card_header,
            stopped_remove_text: header_icon,
        },
        footer: FooterPalette {
            background: footer_bg,
            top_line: footer.top_line.unwrap_or_else(|| foot.wash(0x24)),
            text: foot.fg,
            divider: footer.divider.unwrap_or_else(|| foot.wash(0x24)),
            breadcrumb: foot.fg,
            breadcrumb_count: foot.muted,
            breadcrumb_hover: foot.wash(0x14),
            breadcrumb_hover_text: foot.fg,
            model: footer_accent,
            session_name: foot.muted,
            usage: foot.muted,
            usage_accent: footer_accent,
            account: foot.fg,
        },
        settings: SettingsPalette {
            nav: settings_nav,
            nav_text: nav.fg >> 8,
            tabs: settings_muted_card,
            selected_tab: settings_ext.nav_active_bg,
            current_summary: settings_muted_card,
            providers: settings_card,
            provider_hover: secondary.raised(0.10),
            provider_selected: settings_selection,
            provider_text: setting.fg,
            provider_action_text: settings_ext.secondary_btn_text,
            provider_action_background: settings_secondary,
            provider_disabled_text: setting.muted,
            provider_disabled_background: setting.wash(0x14),
            switch_off: setting.wash(0x33),
            switch_thumb: WHITE,
            language_list: settings_card,
            language_text: setting.fg,
            language_hover: secondary.raised(0.10),
            language_selected: settings_selection,
            impact_title: setting.muted,
            dialog: settings_card,
            dialog_label: setting.fg,
            input_text: input.fg,
            input_background: input_bg,
            input_focus_line: settings.input_focus_border.unwrap_or(settings_accent),
            input_focus_ring: settings
                .input_focus_ring
                .unwrap_or_else(|| alpha(settings_accent, 0x26)),
            language_radio_border: settings_ext.input_border,
            language_error: setting.danger(),
            language_button_hover: settings_ext.secondary_btn_hover_bg,
            language_primary: sample(&settings_primary, 0.5),
            language_primary_hover: sample(&settings_primary_hover, 0.5),
            language_menu_text: settings_ext.nav_active_text,
            language_menu_background: settings_card,
            language_menu_active_background: settings_ext.nav_active_bg,
        },
        recovery_water: RecoveryWaterPalette {
            base: terminal_bg | 0xff,
            native_base: terminal_bg | 0xff,
            tint_rgb: water_color >> 8,
            tint_alpha: 0.07,
            center: [0.5, 0.35],
            fade_end: 0.48,
            inner_border: alpha(water_color, 0x16),
            inner_shadow: alpha(water_color, 0x12),
            overlay: alpha(terminal_bg, 0xeb),
            overlay_failed: popover_styles.danger_hover_bg,
            overlay_text: history_styles.text,
            panel: popover_styles.background,
            panel_line: popover_styles.border,
            panel_muted: popover_styles.muted,
        },
        terminal: terminal_theme,
        ..*stock
    };

    let defaults = [
        sample(&sidebar_bg, 0.5),
        topbar_bg,
        card_header,
        terminal_bg,
        settings_accent,
        canvas_color,
        drawer_shell.bg,
        popover_bg,
        footer_bg,
    ];
    let mut palette_summary = manifest.palette_summary;
    palette_summary.truncate(5);
    for color in defaults {
        if palette_summary.len() == 5 {
            break;
        }
        if !palette_summary.contains(&color) {
            palette_summary.push(color);
        }
    }
    if palette_summary.len() < 5 {
        palette_summary.extend(defaults.into_iter().take(5 - palette_summary.len()));
    }
    let extended = manifest.extensions;
    let decorations =
        ResolvedDecorations::resolve(manifest.decorations, extended.layers, assets, scale_factor)?;
    let fills = extended.fills;
    let skin = ResolvedSkin {
        revision,
        id: Some(id),
        display_name: manifest.name,
        author: manifest.author,
        description: manifest.description,
        is_custom: true,
        palette_summary,
        palette,
        sidebar_backdrop: sidebar.backdrop.unwrap_or(SidebarBackdrop::Solid),
        has_card_header_fill: fills.card_header_bg.is_some(),
        has_card_body_fill: fills.card_body_bg.is_some(),
        has_topbar_fill: fills.topbar_bg.is_some(),
        has_settings_nav_fill: fills.settings_nav_bg.is_some(),
        has_provider_card_fill: fills.settings_provider_card_bg.is_some(),
        has_allocation_card_fill: fills.settings_allocation_card_bg.is_some()
            || fills.settings_table_header_bg.is_some(),
        fills: ResolvedFills {
            sidebar_bg,
            sidebar_active_rail,
            canvas_bg,
            settings_primary,
            settings_primary_hover,
            notification_drawer_bg,
            topbar_bg: fills.topbar_bg.unwrap_or(SkinFill::Solid(topbar_bg)),
            footer_bg: fills.footer_bg.unwrap_or(SkinFill::Solid(footer_bg)),
            card_header_bg: fills.card_header_bg.unwrap_or(SkinFill::Solid(card_header)),
            card_body_bg: fills.card_body_bg.unwrap_or(SkinFill::Solid(card_body)),
            terminal_bg: fills
                .terminal_bg
                .unwrap_or(SkinFill::Solid(terminal_bg | 0xff)),
            settings_bg: fills.settings_bg.unwrap_or(SkinFill::Solid(settings_bg)),
            settings_nav_bg: fills
                .settings_nav_bg
                .unwrap_or(SkinFill::Solid(settings_nav)),
            settings_table_header_bg: fills
                .settings_table_header_bg
                .unwrap_or(SkinFill::Solid(table_header_bg)),
            settings_provider_card_bg: fills
                .settings_provider_card_bg
                .unwrap_or(SkinFill::Solid(settings_bg)),
            settings_allocation_card_bg: fills
                .settings_allocation_card_bg
                .unwrap_or(SkinFill::Solid(settings_muted_card)),
        },
        sidebar_ext: SidebarExtendedStyles {
            active_rail_width: sidebar.active_rail_width.unwrap_or(2.),
            unread_dot: sidebar.unread_dot.unwrap_or_else(|| side.danger()),
            footer_text: sidebar.footer_text.unwrap_or(side.muted),
            footer_active_bg: sidebar.footer_active_bg.unwrap_or(side_active),
            footer_active_text: sidebar.footer_active_text.unwrap_or(side_active_text),
            scrollbar_thumb: sidebar.scrollbar_thumb.unwrap_or_else(|| side.wash(0x40)),
            scrollbar_track: sidebar.scrollbar_track.unwrap_or(0),
        },
        topbar_ext: TopbarExtendedStyles {
            path_text: topbar.path_text.unwrap_or(top.muted),
            tab_hover_bg: top_hover,
            tab_unread_dot: topbar.tab_unread_dot.unwrap_or_else(|| top.danger()),
            close_hover_bg: topbar.close_hover_bg.unwrap_or(top_hover),
            add_hover_bg: topbar.add_hover_bg.unwrap_or(top_hover),
            icon: top_icon,
            icon_hover_bg: top_icon_hover,
            icon_active_bg: topbar
                .icon_active_bg
                .unwrap_or_else(|| alpha(top.accent(), 0x22)),
            icon_active_fg: topbar.icon_active_fg.unwrap_or_else(|| top.accent()),
            window_controls_fg: topbar.window_controls_fg.unwrap_or(top.fg),
            window_controls_hover_bg: topbar.window_controls_hover_bg.unwrap_or(top_icon_hover),
            window_controls_close_hover_bg: topbar
                .window_controls_close_hover_bg
                .unwrap_or(0xc42b1cff),
            window_controls_close_hover_fg: topbar.window_controls_close_hover_fg.unwrap_or(WHITE),
        },
        canvas_ext: CanvasExtendedStyles {
            split_divider: zones
                .canvas
                .split_divider
                .unwrap_or_else(|| canvas.wash(0x28)),
        },
        card_states,
        terminal_ext: TerminalExtendedStyles {
            scrollbar_thumb: terminal.scrollbar_thumb.unwrap_or_else(|| term.wash(0x40)),
            scrollbar_track: terminal.scrollbar_track.unwrap_or(0),
        },
        history: history_styles,
        settings_ext,
        notification_drawer,
        popover: popover_styles,
        footer_ext,
        decorations,
        raw_validated_zip: Some(Arc::new(raw_zip_bytes)),
        macos_traffic_lights: extended
            .window_chrome
            .and_then(|hint| hint.macos_traffic_lights),
        resolved_tokens: OnceLock::new(),
        has_authored_accent: authored_accent.is_some(),
        provider_add_action,
    };
    if let Some(tokens) = manifest.tokens.as_ref() {
        skin.resolved_tokens
            .get_or_init(|| ResolvedTokens::from_skin(&skin, Some(tokens)));
    }
    Ok(Arc::new(skin))
}

#[derive(Debug, Clone, PartialEq)]
pub enum SkinReloadError {
    Pack(Box<SkinPackError>),
    Render(SkinRenderError),
}

impl SkinReloadError {
    pub fn diagnostic(&self, locale: InterfaceLocale) -> String {
        match self {
            Self::Pack(error) => error.diagnostic(locale),
            Self::Render(error) => match locale {
                InterfaceLocale::Chinese => format!("无法渲染皮肤资源。{error}"),
                InterfaceLocale::English => format!("Could not render the skin asset. {error}"),
            },
        }
    }

    fn library_error(&self) -> SkinPackError {
        match self {
            Self::Pack(error) => error.as_ref().clone(),
            Self::Render(error) => SkinPackError::asset_render(&error.asset, &error.message),
        }
    }
}

impl fmt::Display for SkinReloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.diagnostic(InterfaceLocale::English))
    }
}

impl std::error::Error for SkinReloadError {}

/// The host owns the selection and persistence. One manager commits snapshots
/// on the UI thread, while its requests and results may travel across threads.
pub struct SkinManager {
    active: Arc<ResolvedSkin>,
    request_seq: u64,
    last_reload_error: Option<SkinReloadError>,
    installed: Vec<InstalledSkinEntry>,
    failed_decodes: FailedSkinDecodes,
}

type FailedSkinDecodes = BTreeMap<String, ([u8; 32], SkinRenderError)>;

/// A scan can have at most one successor waiting. Keep the newest window
/// inputs so the follow-up resolves the current appearance and display scale.
#[derive(Default)]
pub struct SkinScanQueue {
    running: bool,
    pending_rescan: Option<(gpui::WindowAppearance, f32)>,
}

impl SkinScanQueue {
    pub fn begin(&mut self, appearance: gpui::WindowAppearance, scale: f32) -> bool {
        if self.running {
            self.pending_rescan = Some((appearance, scale));
            return false;
        }
        self.running = true;
        true
    }

    pub fn finish(&mut self) -> Option<(gpui::WindowAppearance, f32)> {
        self.running = false;
        self.pending_rescan.take()
    }
}

/// Reserved for the escape controls and reload banner, which must remain
/// readable independently of the currently selected skin.
pub mod safety_colors {
    pub const BACKGROUND: u32 = 0xfaf4e7ff;
    pub const INK: u32 = 0x2b2116ff;
    pub const BORDER: u32 = 0xa8814fff;
    pub const HOVER: u32 = 0xecd9b9ff;
    pub const SELECTED: u32 = 0x49331dff;
    pub const SELECTED_INK: u32 = 0xffffffff;
}

impl SkinManager {
    pub fn new(theme: AppTheme) -> Self {
        Self {
            active: resolve_builtin_skin(theme, 0),
            request_seq: 0,
            last_reload_error: None,
            installed: Vec::new(),
            failed_decodes: BTreeMap::new(),
        }
    }

    pub fn active(&self) -> &Arc<ResolvedSkin> {
        &self.active
    }

    pub fn request_seq(&self) -> u64 {
        self.request_seq
    }

    pub fn last_reload_error(&self) -> Option<&SkinReloadError> {
        self.last_reload_error.as_ref()
    }

    pub fn installed(&self) -> &[InstalledSkinEntry] {
        &self.installed
    }

    pub fn update_installed_skin(&mut self, entry: InstalledSkinEntry) {
        match self
            .installed
            .binary_search_by(|installed| installed.id.cmp(&entry.id))
        {
            Ok(index) => self.installed[index] = entry,
            Err(index) => self.installed.insert(index, entry),
        }
    }

    /// Allocate a sequence before dispatching to the background executor.
    pub fn request(
        &mut self,
        config: &ThemeConfig,
        system: gpui::WindowAppearance,
    ) -> SkinLoadRequest {
        self.request_seq = self
            .request_seq
            .checked_add(1)
            .expect("skin request sequence exhausted");
        SkinLoadRequest {
            seq: self.request_seq,
            desired_id: config.active_skin.clone(),
            fallback: ThemePreference::from(config.preference).resolve(system),
            previous: Arc::clone(&self.active),
            failed_decodes: self.failed_decodes.clone(),
        }
    }

    pub fn apply(&mut self, reply: SkinLoadResult) -> SkinLoadOutcome {
        if reply.seq != self.request_seq {
            return SkinLoadOutcome::Stale;
        }
        self.installed = reply.installed;
        self.failed_decodes = reply.failed_decodes;
        match reply.skin {
            Ok(skin) => {
                self.last_reload_error = None;
                let changed = !Arc::ptr_eq(&self.active, &skin);
                self.active = skin;
                SkinLoadOutcome::Ready {
                    changed,
                    removed_skin: reply.removed_skin,
                }
            }
            Err(error) => {
                self.last_reload_error = Some(error);
                SkinLoadOutcome::Failed
            }
        }
    }
}

pub struct SkinLoadRequest {
    seq: u64,
    desired_id: Option<String>,
    fallback: AppTheme,
    previous: Arc<ResolvedSkin>,
    failed_decodes: FailedSkinDecodes,
}

pub struct SkinLoadResult {
    seq: u64,
    skin: Result<Arc<ResolvedSkin>, SkinReloadError>,
    installed: Vec<InstalledSkinEntry>,
    removed_skin: Option<String>,
    failed_decodes: FailedSkinDecodes,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkinLoadOutcome {
    Stale,
    Failed,
    Ready {
        changed: bool,
        /// A missing installed file restored the official selection. The host
        /// can clear this ID in its config if it is still the selected ID.
        removed_skin: Option<String>,
    },
}

impl SkinLoadRequest {
    /// Rescan the directory and resolve the desired selection against the same
    /// request. A live file is always read through the secure core loader.
    pub fn scan(self, data_root: &Path, scale_factor: f32) -> SkinLoadResult {
        self.scan_with_missing_retry(data_root, scale_factor, || {
            thread::sleep(Duration::from_millis(200))
        })
    }

    fn scan_with_missing_retry(
        self,
        data_root: &Path,
        scale_factor: f32,
        retry_delay: impl FnOnce(),
    ) -> SkinLoadResult {
        let mut failed_decodes = BTreeMap::new();
        let mut selected_entry = None;
        let mut removed_skin = None;
        let missing = |error: &SkinPackError| error.io_kind == Some(io::ErrorKind::NotFound);
        let skin = match self.desired_id.as_deref() {
            None => Ok(self.builtin()),
            Some(id) => {
                let mut result = load_installed_skin(data_root, id);
                if result.as_ref().is_err_and(missing) {
                    retry_delay();
                    result = load_installed_skin(data_root, id);
                }
                let path = skins_directory(data_root).join(format!("{id}.{SKIN_EXTENSION}"));
                match result {
                    Ok(pack) => {
                        let mut entry = InstalledSkinEntry {
                            id: id.to_owned(),
                            path,
                            manifest: Some(pack.manifest.clone()),
                            audit: Some(pack.audit.clone()),
                            error: None,
                        };
                        let resolved = if self.previous.id.as_deref() == Some(id)
                            && self.previous.raw_validated_zip.as_deref()
                                == Some(&pack.raw_zip_bytes)
                        {
                            Ok(Arc::clone(&self.previous))
                        } else {
                            check_critical_skin_contrast(&pack.manifest)
                                .map_err(|error| SkinReloadError::Pack(Box::new(error)))
                                .and_then(|()| {
                                    let digest = pack.content_digest();
                                    resolve_custom_skin(pack, self.seq, scale_factor).map_err(
                                        |error| {
                                            failed_decodes
                                                .insert(id.to_owned(), (digest, error.clone()));
                                            SkinReloadError::Render(error)
                                        },
                                    )
                                })
                        };
                        if let Err(error) = &resolved {
                            entry.error = Some(error.library_error());
                        }
                        selected_entry = Some(entry);
                        resolved
                    }
                    Err(error) if missing(&error) && self.previous.id.as_deref() == Some(id) => {
                        removed_skin = Some(id.to_owned());
                        Ok(self.builtin())
                    }
                    Err(error) => {
                        if is_valid_skin_id(id) && !missing(&error) {
                            selected_entry = Some(InstalledSkinEntry::from_result(
                                id.to_owned(),
                                path,
                                Err(error.clone()),
                            ));
                        }
                        Err(SkinReloadError::Pack(Box::new(error)))
                    }
                }
            }
        };
        let mut installed =
            scan_installed_skins(data_root, self.desired_id.as_deref(), |id, path, pack| {
                let pack = pack.and_then(|pack| {
                    check_critical_skin_contrast(&pack.manifest)?;
                    if let Some((digest, error)) = self.failed_decodes.get(&id)
                        && *digest == pack.content_digest()
                    {
                        failed_decodes.insert(id.clone(), (*digest, error.clone()));
                        return Err(SkinPackError::asset_render(&error.asset, &error.message));
                    }
                    Ok(pack)
                });
                InstalledSkinEntry::from_result(id, path, pack)
            });
        if let Some(entry) = selected_entry {
            let position = installed.partition_point(|other| other.id < entry.id);
            installed.insert(position, entry);
        }
        SkinLoadResult {
            seq: self.seq,
            skin,
            installed,
            removed_skin,
            failed_decodes,
        }
    }

    fn builtin(&self) -> Arc<ResolvedSkin> {
        if !self.previous.is_custom && self.previous.palette == *self.fallback.palette() {
            Arc::clone(&self.previous)
        } else {
            resolve_builtin_skin(self.fallback, self.seq)
        }
    }
}

const WATCH_DEBOUNCE: Duration = Duration::from_millis(150);
const WATCH_RECOVERY_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkinWatchEvent {
    DirectoryChanged,
}

pub struct SkinWatcher {
    signals: async_channel::Receiver<SkinWatchEvent>,
    input: mpsc::Sender<WatchInput>,
    worker: Option<thread::JoinHandle<()>>,
}

enum WatchInput {
    Notification(notify::Result<Event>),
    Rescan,
    Stop,
}

impl SkinWatcher {
    /// Signal an initial rescan, then emit one event after each quiet period of
    /// relevant filesystem changes. A periodic rescan covers missed events
    /// (including sleep/wake) and retries an unavailable backend.
    pub fn new(data_root: &Path) -> io::Result<Self> {
        fs::create_dir_all(data_root)?;
        let data_root = data_root.canonicalize()?;
        let (input, inputs) = mpsc::channel();
        let (events, signals) = async_channel::bounded(1);
        let callback_input = input.clone();
        let worker = thread::Builder::new()
            .name("matou-skins".into())
            .spawn(move || {
                watch_skins(data_root, inputs, callback_input, events);
            })?;
        Ok(Self {
            signals,
            input,
            worker: Some(worker),
        })
    }

    /// The callback should dispatch `SkinLoadRequest::scan` on a background executor.
    pub fn events(&self) -> async_channel::Receiver<SkinWatchEvent> {
        self.signals.clone()
    }

    /// Request a full scan now, for example when the app resumes.
    pub fn rescan(&self) {
        let _ = self.input.send(WatchInput::Rescan);
    }
}

impl Drop for SkinWatcher {
    fn drop(&mut self) {
        let _ = self.input.send(WatchInput::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn watch_skins(
    root: PathBuf,
    inputs: mpsc::Receiver<WatchInput>,
    callback_input: mpsc::Sender<WatchInput>,
    signals: async_channel::Sender<SkinWatchEvent>,
) {
    let directory = skins_directory(&root);
    let attach_parent = || -> notify::Result<RecommendedWatcher> {
        let callback_input = callback_input.clone();
        let mut watcher = notify::recommended_watcher(move |event| {
            let _ = callback_input.send(WatchInput::Notification(event));
        })?;
        watcher.watch(&root, RecursiveMode::NonRecursive)?;
        Ok(watcher)
    };
    let attach_directory = |watcher: &mut RecommendedWatcher| {
        fs::symlink_metadata(&directory)
            .is_ok_and(|metadata| metadata.is_dir() && !metadata.is_symlink())
            && watcher
                .watch(&directory, RecursiveMode::NonRecursive)
                .is_ok()
    };

    let mut watcher = attach_parent().ok();
    let mut attached = watcher.as_mut().is_some_and(attach_directory);
    let mut pending = Some(Instant::now());
    let mut recovery = Instant::now() + WATCH_RECOVERY_INTERVAL;

    loop {
        let deadline = pending.map_or(recovery, |pending| pending.min(recovery));
        match inputs.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(WatchInput::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(WatchInput::Rescan) => pending = Some(Instant::now()),
            Ok(WatchInput::Notification(Ok(event))) => {
                if event.need_rescan() {
                    watcher = None;
                    attached = false;
                    pending = Some(Instant::now() + WATCH_DEBOUNCE);
                } else if relevant_watch_event(&event, &directory) {
                    // A rename or deletion can invalidate the native directory handle.
                    if event.paths.contains(&directory)
                        && matches!(
                            event.kind,
                            EventKind::Create(_)
                                | EventKind::Remove(_)
                                | EventKind::Modify(notify::event::ModifyKind::Name(_))
                        )
                    {
                        if let Some(watcher) = watcher.as_mut() {
                            let _ = watcher.unwatch(&directory);
                        }
                        attached = false;
                    }
                    pending = Some(Instant::now() + WATCH_DEBOUNCE);
                }
            }
            Ok(WatchInput::Notification(Err(_))) => {
                // Retry after the debounce instead of a tight reattach loop.
                watcher = None;
                attached = false;
                pending = Some(Instant::now() + WATCH_DEBOUNCE);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }

        let now = Instant::now();
        let periodic = now >= recovery;
        let quiet = pending.is_some_and(|deadline| now >= deadline);
        if periodic {
            recovery = now + WATCH_RECOVERY_INTERVAL;
        }
        if quiet || (periodic && pending.is_none()) {
            pending = None;
            if watcher.is_none() {
                watcher = attach_parent().ok();
            }
            if !attached {
                attached = watcher.as_mut().is_some_and(attach_directory);
            }
            // A queued event already means "scan the whole directory".
            let _ = signals.try_send(SkinWatchEvent::DirectoryChanged);
        }
    }
}

fn relevant_watch_event(event: &Event, directory: &Path) -> bool {
    !matches!(
        event.kind,
        EventKind::Access(_)
            | EventKind::Modify(notify::event::ModifyKind::Metadata(
                notify::event::MetadataKind::AccessTime
            ))
    ) && (event.paths.is_empty()
        || event.paths.iter().any(|path| {
            path == directory
                || (path.parent() == Some(directory)
                    && path.extension().is_some_and(|ext| ext == SKIN_EXTENSION))
        }))
}

#[cfg(test)]
pub(crate) fn test_warm_popover_skin() -> Arc<ResolvedSkin> {
    crate::quick_skin_popover::test_skin(serde_json::json!({
        "popover": {
            "background": "#FFF2E4", "border": "#DAB99E", "text": "#2D1B18",
            "muted": "#5D483F", "hover_bg": "#F1DEC8", "selected_bg": "#781F1A",
            "selected_text": "#FFFFFF", "danger_text": "#A5241C", "danger_hover_bg": "#F4D5C6"
        },
        "settings": {
            "background": "#FCF0E2", "nav_bg": "#F6E7D7", "nav_active_text": "#321C18",
            "card_bg": "#FCF1E2", "card_muted_bg": "#F7E8D7",
            "primary_fill": {"type": "linear", "angle": 180, "stops": [
                ["#D23A25", 0.0], ["#C62C18", 0.53], ["#AF2517", 1.0]
            ]}, "primary_text": "#FFF8F0",
            "secondary_btn_bg": "#FFF3E3", "secondary_btn_hover_bg": "#F0DDC7",
            "secondary_btn_text": "#35251F", "input_bg": "#FDF3E6",
            "input_border": "#D5B798", "input_text": "#251819", "input_focus_border": "#9B513C"
        },
        "history": {
            "background": "#F8EFE0", "text": "#211A19", "muted": "#65554E",
            "quote_bg": "#F2E5D5", "code_bg": "#EFDCCB", "code_text": "#452926"
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use matou_native_core::skin_pack::{
        SkinPackErrorKind, ThemePreferenceValue, parse_and_validate_skin_pack,
    };
    use serde_json::json;
    use std::io::{Cursor, Write};

    #[test]
    fn authored_accent_separates_global_actions_from_the_provider_button() {
        let manifest = json!({
            "schema": "matou-skin/v2",
            "name": "Authored accent",
            "tokens": {"accent": "#F4AB14", "ink_on_accent": "#221405"},
            "zones": {
                "settings": {"background": "#FAF1E1", "nav_active_text": "#140504",
                    "primary_fill": "#A82D1E", "primary_text": "#FFFFFF"},
                "popover": {"background": "#FFF5E7", "border": "#D6CCB8"}
            }
        });
        let pack = zip(manifest.to_string().as_bytes(), None);
        let resolve = |pack: &[u8]| {
            resolve_custom_skin(parse_and_validate_skin_pack("orbit", pack).unwrap(), 1, 1.)
                .unwrap()
        };
        let skin = resolve(&pack);
        let provider = skin.provider_add_action.as_ref().unwrap();
        assert_eq!(provider.fill, SkinFill::Solid(0xa82d1eff));
        assert_eq!(provider.text, WHITE);
        assert_eq!(skin.fills.settings_primary, SkinFill::Solid(0xf4ab14ff));
        assert_eq!(skin.popover_primary_bg(), 0xf4ab14ff);
        assert_eq!(skin.popover_primary_text(), 0x221405ff);
        assert!(contrast_ratio(skin.popover_accent(), skin.popover.background) >= MIN_CONTRAST);
        assert_ne!(skin.popover_accent(), skin.settings_ext.nav_active_text);
        assert_eq!(
            skin.popover_card_active_border(),
            mix(skin.popover.border, 0xf4ab14ff, 0.55)
        );
        assert!(
            contrast_ratio(
                skin.notification_drawer.switch_on_knob,
                skin.notification_drawer.switch_on_bg
            ) >= MIN_CONTRAST
        );
        for role in [
            SurfaceRole::Overlay,
            SurfaceRole::WorkspacePage,
            SurfaceRole::Chrome,
        ] {
            assert_eq!(skin.surface(role).accent, 0xf4ab14ff);
            assert_eq!(skin.surface(role).accent_text, 0x221405ff);
        }

        let mut legacy_manifest = manifest;
        legacy_manifest.as_object_mut().unwrap().remove("tokens");
        let legacy = resolve(&zip(legacy_manifest.to_string().as_bytes(), None));
        assert!(!legacy.has_authored_accent());
        assert!(legacy.provider_add_action.is_none());
        assert_eq!(legacy.popover_accent(), 0x140504ff);
        assert_eq!(legacy.popover_card_active_border(), 0x140504ff);
        assert_eq!(legacy.popover_primary_bg(), 0xa82d1eff);
    }

    #[test]
    fn warm_popover_text_and_control_pairs_keep_wcag_contrast() {
        let skin = test_warm_popover_skin();
        let popover = skin.popover;
        let settings = skin.settings_ext;
        let history = skin.history;
        let accent = skin.popover_accent();
        let active = skin.popover_card_active_bg();
        let input = skin.popover_input();
        let pairs = [
            ("popover text", popover.text, popover.background),
            ("popover muted text", popover.muted, popover.background),
            (
                "popover selected row",
                popover.selected_text,
                popover.selected_bg,
            ),
            ("popover accent", accent, popover.background),
            (
                "primary action",
                skin.popover_primary_text(),
                skin.popover_primary_bg(),
            ),
            (
                "secondary action",
                settings.secondary_btn_text,
                settings.secondary_btn_bg,
            ),
            (
                "secondary action hovered",
                settings.secondary_btn_text,
                settings.secondary_btn_hover_bg,
            ),
            ("active card title", popover.text, active),
            ("active card detail", popover.muted, active),
            (
                "active card border",
                skin.popover_card_active_border(),
                active,
            ),
            ("session card title", popover.text, settings.card_bg),
            ("session card detail", popover.muted, settings.card_bg),
            (
                "session list labels",
                popover.muted,
                skin.palette.settings.nav,
            ),
            ("provider tab label", popover.muted, settings.card_muted_bg),
            ("history message", history.text, history.background),
            ("history quoted message", history.text, history.quote_bg),
            ("history code", history.code_text, history.code_bg),
            ("history code metadata", history.muted, history.code_bg),
            ("input text", input.text, input.background),
            ("input placeholder", input.placeholder, input.background),
            ("input cursor", input.cursor, input.background),
            (
                "highlighted input text",
                input.text,
                composite(input.selection, input.background),
            ),
        ];
        assert_eq!(accent, settings.nav_active_text);
        assert_eq!(skin.popover_primary_bg(), 0xaf2517ff);
        assert_eq!(skin.popover_primary_text(), settings.primary_text);
        assert_ne!(active, popover.selected_bg);
        assert_ne!(active, popover.background);
        for (label, foreground, background) in pairs {
            let ratio = contrast_ratio(foreground, background);
            assert!(ratio >= 4.5, "{label} contrast is {ratio:.2}");
        }
    }

    #[test]
    fn popover_accent_and_primary_choose_readable_fallbacks() {
        let mut skin = test_warm_popover_skin();
        let skin = Arc::get_mut(&mut skin).unwrap();
        // Neither an almost transparent accent nor pale text on a light
        // surface should color interactive UI.
        skin.popover.background = 0xfbf1e9ff;
        skin.popover.selected_bg = 0xfffbf8ff;
        skin.settings_ext.nav_active_text = 0x38181502;
        skin.palette.workspace.accent = 0xffffff12;
        skin.fills.settings_primary = SkinFill::Solid(0xfffbf8ff);
        skin.settings_ext.primary_text = WHITE;
        assert_eq!(skin.popover_accent(), BLACK);
        assert_eq!(skin.popover_primary_text(), BLACK);
        assert!(contrast_ratio(skin.popover_primary_text(), skin.popover_primary_bg()) >= 4.5);

        skin.popover.background = 0x241918ff;
        skin.popover.selected_bg = 0x341e1dff;
        skin.fills.settings_primary = SkinFill::Solid(0x38181580);
        skin.settings_ext.primary_text = BLACK;
        assert_eq!(skin.popover_accent(), WHITE);
        assert_eq!(skin.popover_primary_text(), WHITE);
        assert_eq!(skin.popover_primary_bg() as u8, 0xff);
    }

    #[test]
    fn recovery_water_uses_an_explicit_tint_then_authored_skin_colors() {
        for (zones, expected) in [
            (
                json!({
                    "canvas": {"water_color": "#C9372A"},
                    "settings": {"primary_fill": "#A83226"},
                    "sidebar": {"background": "#671C18"},
                    "card": {"provider_mark": "#573741"}
                }),
                0xc9372a,
            ),
            (
                json!({
                    "settings": {"primary_fill": "#A83226"},
                    "sidebar": {"background": "#671C18"},
                    "card": {"provider_mark": "#573741"}
                }),
                0xa83226,
            ),
            (
                json!({
                    "sidebar": {"background": "#671C18"},
                    "card": {"provider_mark": "#573741"}
                }),
                0x671c18,
            ),
            (json!({"card": {"provider_mark": "#573741"}}), 0x573741),
        ] {
            let skin = crate::quick_skin_popover::test_skin(zones);
            let water = skin.palette.recovery_water;
            assert_eq!(water.tint_rgb, expected);
            assert_eq!(water.inner_border >> 8, expected);
            assert_eq!(water.inner_shadow >> 8, expected);
        }
    }

    struct SkinDir(PathBuf);

    impl SkinDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("matou-skins-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(skins_directory(&path)).unwrap();
            Self(path)
        }

        fn file(&self, id: &str) -> PathBuf {
            skins_directory(&self.0).join(format!("{id}.{SKIN_EXTENSION}"))
        }
    }

    impl Drop for SkinDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn zip(manifest: &[u8], asset: Option<(&str, &[u8])>) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (path, bytes) in [Some(("skin.json", manifest)), asset].into_iter().flatten() {
            writer
                .start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    fn pack_bytes(name: &str) -> Vec<u8> {
        zip(
            &serde_json::to_vec(&json!({"schema": "matou-skin/v2", "name": name})).unwrap(),
            None,
        )
    }

    fn custom() -> ThemeConfig {
        ThemeConfig {
            preference: ThemePreferenceValue::System,
            active_skin: Some("orbit".to_owned()),
        }
    }

    fn request(manager: &mut SkinManager, config: &ThemeConfig, root: &SkinDir) -> SkinLoadResult {
        manager
            .request(config, gpui::WindowAppearance::Dark)
            .scan(&root.0, 2.)
    }

    #[test]
    fn builtin_light_and_dark_match_frozen_theme_tokens_exactly() {
        for (theme, expected) in [
            (AppTheme::Light, crate::theme_tokens::LIGHT),
            (AppTheme::Dark, crate::theme_tokens::DARK),
        ] {
            let resolved = resolve_builtin_skin(theme, 91);
            assert_eq!(resolved.revision, 91);
            assert_eq!(resolved.palette, expected);
            assert_eq!(resolved.id, None);
            assert!(!resolved.is_custom);
            assert!(resolved.raw_validated_zip.is_none());
            assert!(resolved.decorations.sidebar.is_empty());
            assert!(resolved.notification_drawer.frame.enabled.is_none());
        }
    }

    const SURFACE_ROLES: [SurfaceRole; 5] = [
        SurfaceRole::Chrome,
        SurfaceRole::WorkspacePage,
        SurfaceRole::Document,
        SurfaceRole::Overlay,
        SurfaceRole::Bar,
    ];

    fn assert_readable_roles(skin: &ResolvedSkin) {
        for role in SURFACE_ROLES {
            let palette = skin.surface(role);
            for (ink, background) in [
                (palette.text, palette.background),
                (palette.muted, palette.background),
                (palette.selected_text, palette.selected_bg),
                (palette.accent_text, palette.accent),
            ] {
                assert_eq!(background as u8, 255, "{role:?}");
                assert!(
                    contrast_ratio(ink, background) >= 4.5,
                    "{role:?}: {palette:?}"
                );
            }
        }
    }

    #[test]
    fn new_roles_inherit_existing_surfaces_without_feeding_back_into_legacy_colors() {
        const LEGACY: &[u8] = include_bytes!("../fixtures/skins/crimson-02.matouskin");
        let skin = resolve_custom_skin(
            parse_and_validate_skin_pack("crimson-02", LEGACY).unwrap(),
            1,
            1.,
        )
        .unwrap();
        let before = skin.palette;
        assert_eq!(skin.tokens().surface_base, before.workspace.panel);
        assert_eq!(skin.tokens().surface_chrome, before.sidebar.background);
        assert_eq!(skin.tokens().accent, skin.fills.settings_primary);
        assert_eq!(
            skin.surface(SurfaceRole::Chrome).background,
            before.sidebar.background
        );
        assert_eq!(
            skin.surface(SurfaceRole::WorkspacePage).background,
            before.workspace.panel
        );
        assert_eq!(
            skin.surface(SurfaceRole::Document).background,
            rgb_to_rgba(before.terminal.background)
        );
        assert_eq!(
            skin.surface(SurfaceRole::Overlay).background,
            skin.popover.background
        );
        assert_eq!(
            skin.surface(SurfaceRole::Bar).background,
            before.footer.background
        );
        assert_eq!(
            skin.fills.topbar_bg,
            SkinFill::Solid(before.chrome.background)
        );
        assert_eq!(
            skin.fills.footer_bg,
            SkinFill::Solid(before.footer.background)
        );
        assert_eq!(
            skin.fills.card_header_bg,
            SkinFill::Solid(before.cards.header)
        );
        assert_eq!(
            skin.fills.card_body_bg,
            SkinFill::Solid(before.cards.background)
        );
        assert_eq!(
            skin.fills.terminal_bg,
            SkinFill::Solid(rgb_to_rgba(before.terminal.background))
        );
        assert_eq!(
            skin.fills.settings_bg,
            SkinFill::Solid(before.workspace.panel)
        );
        assert_eq!(
            skin.fills.settings_nav_bg,
            SkinFill::Solid(before.settings.nav)
        );
        assert_eq!(
            skin.fills.settings_table_header_bg,
            SkinFill::Solid(skin.settings_ext.table_header_bg)
        );
        assert_eq!(
            skin.fills.settings_provider_card_bg,
            SkinFill::Solid(before.workspace.panel)
        );
        assert_eq!(
            skin.fills.settings_allocation_card_bg,
            SkinFill::Solid(skin.settings_ext.card_muted_bg)
        );
        assert_readable_roles(&skin);
        assert_eq!(skin.palette, before);
        for theme in [AppTheme::Light, AppTheme::Dark] {
            let stock = resolve_builtin_skin(theme, 0);
            assert_readable_roles(&stock);
            assert_eq!(stock.palette, *theme.palette());
        }
    }

    #[test]
    fn skin_tokens_yield_to_explicit_zones_overrides_and_extended_fills() {
        let raw = json!({
            "schema": "matou-skin/v2", "name": "Orbit",
            "tokens": {
                "surface_base": "#EAE1D7", "surface_elevated": "#FEFAF3", "surface_sunken": "#DCCFD9",
                "surface_chrome": "#30213D", "ink_primary": "#EAE1D7", "ink_secondary": "#EAE1D760",
                "ink_on_chrome": "#30213D", "ink_on_accent": "#808080",
                "accent": {"type":"linear","stops":[["#110F12",0],["#BBA9C1",0.5],["#FFFFFF",1]]},
                "accent_soft": "#33114D40", "border": "#45235744", "border_strong": "#452357AA",
                "success": "#004500", "warning": "#514100", "danger": "#991042", "info": "#204A66",
                "radius_sm": 6, "radius_md": 9, "radius_lg": 15
            },
            "zones": {
                "topbar": {"background": "#111222", "text": "#F9F6F0"},
                "card": {"header_bg": "#271929"},
                "settings": {"nav_bg": "#232031"},
                "notification_drawer": {"frame": {"style":"rounded","inset":4}}
            },
            "overrides": {"zones.topbar.background": "#222333"},
            "extensions": {
                "fills": {
                    "topbar_bg": {"type":"linear","stops":[["#302040",0],["#3C294B",1]]},
                    "settings_provider_card_bg": "#D2BFC780",
                    "settings_allocation_card_bg": "#D0B0C540"
                },
                "window_chrome": {"macos_traffic_lights": "light"}
            }
        });
        let skin = resolve_custom_skin(
            parse_and_validate_skin_pack("orbit", &zip(&serde_json::to_vec(&raw).unwrap(), None))
                .unwrap(),
            1,
            1.,
        )
        .unwrap();
        assert_eq!(skin.palette.sidebar.background, 0x30213dff);
        assert_eq!(skin.palette.cards.background, 0xfefaf3ff);
        assert_eq!(skin.palette.cards.header, 0x271929ff);
        assert_eq!(skin.palette.terminal.background, 0xeae1d7);
        assert_eq!(skin.palette.chrome.background, 0x222333ff);
        assert_eq!(skin.palette.chrome.text, 0xf9f6f0ff);
        assert_eq!(skin.palette.settings.nav, 0x232031ff);
        assert_eq!(skin.palette.settings.input_background, 0xdccfd9ff);
        assert_eq!(skin.popover.background, 0xfefaf3ff);
        assert_eq!(skin.card_states.radius, 9.);
        assert_eq!(skin.notification_drawer.outer_radius, 15.);
        assert_eq!(skin.notification_drawer.frame.corner_radius, Some(11.));
        assert_eq!(skin.macos_traffic_lights, Some(ChromeTone::Light));
        assert_eq!(
            skin.fills.settings_provider_card_bg,
            SkinFill::Solid(0xd2bfc780)
        );
        assert_eq!(
            skin.fills.settings_allocation_card_bg,
            SkinFill::Solid(0xd0b0c540)
        );
        assert!(matches!(
            skin.fills.topbar_bg,
            SkinFill::LinearGradient { .. }
        ));
        assert!(matches!(
            skin.tokens().accent,
            SkinFill::LinearGradient { .. }
        ));
        assert_eq!(skin.tokens().warning, 0x514100ff);
        assert_eq!(skin.surface(SurfaceRole::Overlay).radius_sm, 6.);
        assert_readable_roles(&skin);
    }

    #[test]
    fn legacy_terminal_fill_matches_the_opaque_terminal_grid_background() {
        let raw = br##"{"schema":"matou-skin/v2","name":"Orbit","zones":{"terminal":{"background":"#22334440"}}}"##;
        let skin = resolve_custom_skin(
            parse_and_validate_skin_pack("orbit", &zip(raw, None)).unwrap(),
            1,
            1.,
        )
        .unwrap();
        assert_eq!(skin.palette.terminal.background, 0x223344);
        assert_eq!(skin.fills.terminal_bg, SkinFill::Solid(0x223344ff));
    }

    #[test]
    fn extended_skin_layers_append_or_replace_only_with_a_matching_nonempty_slot() {
        let src = "art.svg";
        let art = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10"/></svg>"#;
        let mut raw = json!({
            "schema": "matou-skin/v2", "name": "Orbit",
            "decorations": {
                "sidebar": [{"src": src}],
                "notification_drawer": [{"src": src, "kind":"footer-decal"}]
            }
        });
        let new = json!({"src": src, "width": "100%", "height": "100%"});
        for (replace, layers, expected) in [
            (false, json!([]), (1, 1, 0)),
            (true, json!([]), (1, 1, 0)),
            (false, json!([new]), (2, 1, 1)),
            (true, json!([new]), (1, 0, 1)),
        ] {
            raw["extensions"]["layers"] = json!({
                "sidebar_replace": replace, "notification_drawer_replace": replace,
                "sidebar": layers, "drawer_bg": layers, "terminal_bg": [new]
            });
            let bytes = zip(
                &serde_json::to_vec(&raw).unwrap(),
                Some((src, art.as_slice())),
            );
            let skin = resolve_custom_skin(
                parse_and_validate_skin_pack("orbit", &bytes).unwrap(),
                1,
                1.,
            )
            .unwrap();
            let d = &skin.decorations;
            assert_eq!(
                (
                    d.sidebar.len(),
                    d.notification_drawer.len(),
                    d.drawer_bg.len()
                ),
                expected
            );
            assert!(d.terminal_bg[0].extended_spec().is_some());
            assert_eq!(
                d.sidebar[0].extended_spec().is_some(),
                replace && expected.2 != 0
            );
        }
    }

    #[test]
    fn custom_skins_resolve_mixed_surfaces_metadata_and_typed_overrides() {
        let manifest = br##"{
            "schema":"matou-skin/v2","name":"Orbit","author":"Matou","description":"Custom skin",
            "palette_summary":["#c02030","#f0d8c3aa"],
            "zones":{
                "sidebar":{"backdrop":"solid","background":{"type":"linear","stops":[["#661f19",0],["#9d2820",0.45],["#661515",1]]}},
                "topbar":{"background":"#fff4e9","window_controls_fg":"#554030"},
                "canvas":{"background":"#212121"},
                "card":{"header_bg":"#291f25","body_bg":"#fdf4e8","border_unread":"#ff4411"},
                "terminal":{"background":"#f9f0db","foreground":"#332218","selection_background":"#aa771199","selection_foreground":"#3a2911","cursor_style":"block-hollow","search_match_bg":"#ffcc4466"},
                "settings":{"background":"#291b20","card_bg":"#3d2026"},
                "notification_drawer":{"frame":{"enabled":true,"cut_size":12}},
                "footer":{"cache_pill_dot":"#f6a453"}
            },
            "overrides":{"zones.canvas.split_divider":"#11443366","zones.notification_drawer.frame.cut_size":15,"zones.card.border_unread":"#ff5511"}
        }"##;
        let bytes = zip(manifest, None);
        let pack = parse_and_validate_skin_pack("orbit", &bytes).unwrap();
        let skin = resolve_custom_skin(pack, 9, 1.).unwrap();
        assert_eq!(skin.id.as_deref(), Some("orbit"));
        assert_eq!(skin.display_name, "Orbit");
        assert_eq!(skin.author.as_deref(), Some("Matou"));
        assert_eq!(skin.description.as_deref(), Some("Custom skin"));
        assert_eq!(skin.palette_summary.len(), 5);
        assert_eq!(&skin.palette_summary[..2], &[0xc02030ff, 0xf0d8c3aa]);
        assert!(skin.sidebar_is_dark() && skin.card_header_is_dark() && skin.settings_is_dark());
        assert!(!skin.topbar_is_dark() && !skin.terminal_is_dark());
        assert!(skin.notification_drawer_is_dark() && skin.popover_is_dark());
        assert_eq!(skin.topbar_ext.window_controls_fg, 0x554030ff);
        assert_eq!(skin.canvas_ext.split_divider, 0x11443366);
        assert_eq!(skin.card_states.border_unread, 0xff5511ff);
        assert_eq!(skin.notification_drawer.frame.cut_size, Some(15.));
        assert_eq!(skin.fills.notification_drawer_bg, skin.fills.sidebar_bg);
        assert_eq!(skin.notification_drawer.card_bg, 0xfdf4e8ff);
        assert_eq!(skin.popover.background, 0x3d2026ff);
        assert_eq!(skin.palette.footer.background, 0x291f25ff);
        assert_eq!(skin.footer_ext.cache_pill_dot, 0xf6a453ff);
        let terminal = skin.palette.terminal;
        assert_eq!(terminal.ansi, Theme::LIGHT.ansi);
        assert_eq!(terminal.default_cursor_style, CursorStyle::BlockHollow);
        assert_eq!(terminal.effective_selection_rgba(), 0xaa771199);
        assert_eq!(terminal.selection_foreground, Some(0x3a2911));
        assert_eq!(terminal.search_match_background, 0xffcc4466);
        assert_eq!(skin.history.background, 0xf9f0dbff);
        assert_eq!(skin.history.text, 0x332218ff);
        assert_eq!(
            skin.history.selection_bg,
            terminal.effective_selection_rgba()
        );
        assert_eq!(skin.raw_validated_zip.as_deref().unwrap(), &bytes);
    }

    #[test]
    fn stale_decode_completion_is_dropped_by_revision_gate() {
        let directory = SkinDir::new();
        let mut manager = SkinManager::new(AppTheme::Light);
        fs::write(directory.file("orbit"), pack_bytes("Old")).unwrap();
        let old = request(&mut manager, &custom(), &directory);
        fs::write(directory.file("orbit"), pack_bytes("New")).unwrap();
        let new = request(&mut manager, &custom(), &directory);
        assert_eq!(manager.request_seq(), 2);
        assert_eq!(
            manager.apply(new),
            SkinLoadOutcome::Ready {
                changed: true,
                removed_skin: None
            }
        );
        assert_eq!(manager.apply(old), SkinLoadOutcome::Stale);
        assert_eq!(manager.active().display_name, "New");
        assert_eq!(manager.active().revision, 2);
        assert_eq!(
            manager.installed()[0].manifest.as_ref().unwrap().name,
            "New"
        );

        let background = request(&mut manager, &custom(), &directory);
        let builtin = request(&mut manager, &ThemeConfig::default(), &directory);
        assert!(matches!(
            manager.apply(builtin),
            SkinLoadOutcome::Ready { changed: true, .. }
        ));
        assert_eq!(manager.apply(background), SkinLoadOutcome::Stale);
        assert_eq!(manager.active().palette, crate::theme_tokens::DARK);
    }

    #[test]
    fn corrupt_zip_and_failed_asset_decode_preserve_previous_skin_and_export_bytes() {
        let directory = SkinDir::new();
        let mut manager = SkinManager::new(AppTheme::Light);
        let bytes = pack_bytes("Working");
        fs::write(directory.file("orbit"), &bytes).unwrap();
        let valid = request(&mut manager, &custom(), &directory);
        assert!(matches!(
            manager.apply(valid),
            SkinLoadOutcome::Ready { changed: true, .. }
        ));
        let previous = Arc::clone(manager.active());
        let export = previous.raw_validated_zip.as_ref().unwrap();

        let check = |manager: &mut SkinManager, broken: &[u8]| {
            fs::write(directory.file("orbit"), broken).unwrap();
            let response = request(manager, &custom(), &directory);
            assert_eq!(manager.apply(response), SkinLoadOutcome::Failed);
            assert!(Arc::ptr_eq(manager.active(), &previous));
            assert!(Arc::ptr_eq(
                manager.active().raw_validated_zip.as_ref().unwrap(),
                export
            ));
        };
        check(&mut manager, b"PK half-written");
        assert!(
            matches!(manager.last_reload_error(), Some(SkinReloadError::Pack(error)) if error.kind == SkinPackErrorKind::InvalidZip)
        );
        check(&mut manager, &zip(b"{\n\x22schema\x22: }", None));
        assert!(
            matches!(manager.last_reload_error(), Some(SkinReloadError::Pack(error)) if error.line == Some(2))
        );

        // Core validates PNG dimensions; this truncated body fails on actual decode.
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend([0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0, 0, 0, 0, 0, 0, 0]);
        check(&mut manager, &zip(br#"{"schema":"matou-skin/v2","name":"Broken","decorations":{"sidebar":[{"src":"art.png"}]}}"#, Some(("art.png", &png))));
        assert!(
            matches!(manager.last_reload_error(), Some(SkinReloadError::Render(error)) if error.asset == "art.png")
        );

        fs::write(directory.file("orbit"), &bytes).unwrap();
        let restored = request(&mut manager, &custom(), &directory);
        assert_eq!(
            manager.apply(restored),
            SkinLoadOutcome::Ready {
                changed: false,
                removed_skin: None
            }
        );
        assert!(manager.last_reload_error().is_none());
    }

    #[test]
    fn first_decode_failure_stays_with_its_id_through_rollback_and_clears_on_fix() {
        let directory = SkinDir::new();
        let mut manager = SkinManager::new(AppTheme::Light);
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        png.extend([0, 0, 0, 2, 0, 0, 0, 2, 8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let bytes = zip(br#"{"schema":"matou-skin/v2","name":"Broken","decorations":{"sidebar":[{"src":"art.png"}]}}"#, Some(("art.png", &png)));
        fs::write(directory.file("orbit"), bytes).unwrap();
        let first = request(&mut manager, &custom(), &directory);
        assert_eq!(manager.apply(first), SkinLoadOutcome::Failed);
        let diagnostic = manager.installed()[0].error.clone().unwrap();
        assert_eq!(diagnostic.entry.as_deref(), Some("art.png"));
        assert!(manager.active().id.is_none());

        let rolled_back = request(&mut manager, &ThemeConfig::default(), &directory);
        assert!(matches!(
            manager.apply(rolled_back),
            SkinLoadOutcome::Ready { .. }
        ));
        assert_eq!(manager.installed()[0].error.as_ref(), Some(&diagnostic));

        fs::write(directory.file("orbit"), pack_bytes("Fixed")).unwrap();
        let repaired = request(&mut manager, &ThemeConfig::default(), &directory);
        assert!(matches!(
            manager.apply(repaired),
            SkinLoadOutcome::Ready { .. }
        ));
        assert!(manager.installed()[0].error.is_none());
        assert!(manager.active().id.is_none());
    }

    #[test]
    fn a_delete_then_write_recovers_in_the_same_scan_and_a_removal_is_rechecked() {
        let dir = SkinDir::new();
        let path = dir.file("orbit");
        fs::write(&path, pack_bytes("Original")).unwrap();
        let mut manager = SkinManager::new(AppTheme::Light);
        let first = request(&mut manager, &custom(), &dir);
        manager.apply(first);

        fs::remove_file(&path).unwrap();
        let result = manager
            .request(&custom(), gpui::WindowAppearance::Light)
            .scan_with_missing_retry(&dir.0, 1., || {
                fs::write(&path, pack_bytes("Rewritten")).unwrap();
            });
        assert_eq!(
            manager.apply(result),
            SkinLoadOutcome::Ready {
                changed: true,
                removed_skin: None
            }
        );
        assert_eq!(manager.active().display_name, "Rewritten");
        assert_eq!(
            manager.installed()[0].manifest.as_ref().unwrap().name,
            "Rewritten"
        );

        let unavailable = ThemeConfig { active_skin: Some("missing".into()), ..custom() };
        let result = manager
            .request(&unavailable, gpui::WindowAppearance::Light)
            .scan_with_missing_retry(&dir.0, 1., || {});
        assert_eq!(manager.apply(result), SkinLoadOutcome::Failed);
        assert_eq!(manager.active().display_name, "Rewritten");

        fs::remove_file(path).unwrap();
        let mut checked_again = false;
        let result = manager
            .request(&custom(), gpui::WindowAppearance::Light)
            .scan_with_missing_retry(&dir.0, 1., || checked_again = true);
        assert!(checked_again);
        assert_eq!(
            manager.apply(result),
            SkinLoadOutcome::Ready {
                changed: true,
                removed_skin: Some("orbit".into())
            }
        );
    }

    #[test]
    fn skin_scan_queue_coalesces_a_burst_into_one_successor() {
        use gpui::WindowAppearance::{Dark, Light};
        let mut queue = SkinScanQueue::default();
        assert!(queue.begin(Light, 1.));
        for index in 0..100 {
            assert!(!queue.begin(Light, index as f32));
        }
        assert!(!queue.begin(Dark, 2.));
        let (appearance, scale) = queue.finish().unwrap();
        assert_eq!((appearance, scale), (Dark, 2.));
        assert!(queue.begin(appearance, scale));
        assert!(queue.finish().is_none());
    }

    #[test]
    fn concurrent_atomic_overwrite_then_deletion_restores_latest_valid_selection() {
        let directory = SkinDir::new();
        let mut manager = SkinManager::new(AppTheme::Light);
        let path = directory.file("orbit");
        fs::write(&path, pack_bytes("First")).unwrap();
        let first = request(&mut manager, &custom(), &directory);
        let writer = manager.request(&custom(), gpui::WindowAppearance::Dark);
        let root = &directory.0;
        let latest = thread::scope(|scope| {
            let ready = scope.spawn(move || {
                let staged = skins_directory(root).join(".orbit.pending");
                fs::write(&staged, pack_bytes("Second")).unwrap();
                fs::rename(staged, path).unwrap();
                writer.scan(root, 1.)
            });
            ready.join().unwrap()
        });
        assert!(matches!(
            manager.apply(latest),
            SkinLoadOutcome::Ready { changed: true, .. }
        ));
        assert_eq!(manager.apply(first), SkinLoadOutcome::Stale);
        assert_eq!(manager.active().display_name, "Second");

        // System appearance changes keep the custom snapshot and its export bytes.
        let selected = Arc::clone(manager.active());
        let stock = manager
            .request(&custom(), gpui::WindowAppearance::Light)
            .scan(&directory.0, 1.);
        assert!(matches!(
            manager.apply(stock),
            SkinLoadOutcome::Ready { changed: false, .. }
        ));
        assert!(Arc::ptr_eq(manager.active(), &selected));

        fs::remove_file(directory.file("orbit")).unwrap();
        let deleted = request(&mut manager, &custom(), &directory);
        assert_eq!(
            manager.apply(deleted),
            SkinLoadOutcome::Ready {
                changed: true,
                removed_skin: Some("orbit".into())
            }
        );
        assert_eq!(manager.active().palette, crate::theme_tokens::DARK);
        assert!(manager.installed().is_empty());
    }

    #[test]
    fn watcher_detects_real_rename_deletion_and_explicit_rescan() {
        let directory = SkinDir::new();
        let watcher = SkinWatcher::new(&directory.0).unwrap();
        let events = watcher.events();
        let expect_event = || {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(event) = events.try_recv() {
                    assert_eq!(event, SkinWatchEvent::DirectoryChanged);
                    break;
                }
                assert!(Instant::now() < deadline, "watcher did not signal");
                thread::sleep(Duration::from_millis(10));
            }
        };
        expect_event();
        let staged = skins_directory(&directory.0).join(".agent-tmp");
        fs::write(&staged, pack_bytes("New")).unwrap();
        let started = Instant::now();
        fs::rename(&staged, directory.file("orbit")).unwrap();
        expect_event();
        assert!(started.elapsed() >= WATCH_DEBOUNCE);

        fs::remove_file(directory.file("orbit")).unwrap();
        expect_event();
        watcher.rescan();
        expect_event();
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore = "requires MATOU_SKIN_REFERENCE and the original macOS font environment"]
fn skin_reference_legacy_snapshot() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let path = std::env::var_os("MATOU_SKIN_REFERENCE").expect("path to the legacy reference skin");
    let bytes = std::fs::read(path).unwrap();
    let pack =
        matou_native_core::skin_pack::parse_and_validate_skin_pack("reference", &bytes).unwrap();
    let skin = resolve_custom_skin(pack, 1, 2.).unwrap();
    let mut state = DefaultHasher::new();
    macro_rules! fields {
        ($($field:expr),+) => { $(format!("{:?}", $field).hash(&mut state);)+ };
    }
    fields!(
        skin.palette_summary,
        skin.palette,
        skin.sidebar_backdrop,
        skin.fills.sidebar_bg,
        skin.fills.sidebar_active_rail,
        skin.fills.canvas_bg,
        skin.fills.settings_primary,
        skin.fills.settings_primary_hover,
        skin.fills.notification_drawer_bg,
        skin.sidebar_ext,
        skin.topbar_ext,
        skin.canvas_ext,
        skin.card_states,
        skin.terminal_ext,
        skin.history,
        skin.settings_ext,
        skin.notification_drawer.outer_radius,
        skin.notification_drawer.shadow,
        skin.notification_drawer.title_text,
        skin.notification_drawer.icon,
        skin.notification_drawer.icon_hover_bg,
        skin.notification_drawer.card_bg,
        skin.notification_drawer.card_border,
        skin.notification_drawer.card_radius,
        skin.notification_drawer.card_source_text,
        skin.notification_drawer.card_title_text,
        skin.notification_drawer.card_body_text,
        skin.notification_drawer.card_time_text,
        skin.notification_drawer.scrollbar_thumb,
        skin.notification_drawer.scrollbar_track,
        skin.notification_drawer.switch_on_bg,
        skin.notification_drawer.switch_off_bg,
        skin.notification_drawer.switch_knob,
        skin.notification_drawer.footer_text,
        skin.notification_drawer.frame.enabled,
        skin.notification_drawer.frame.stroke,
        skin.notification_drawer.frame.stroke_width,
        skin.notification_drawer.frame.inset,
        skin.notification_drawer.frame.cut_size,
        skin.notification_drawer.frame.top_left_accent,
        skin.notification_drawer.frame.header_divider_notch,
        skin.notification_drawer.frame.footer_divider_gap,
        skin.popover,
        skin.footer_ext
    );
    // Captured with the same pack against the pre-extension resolver.
    assert_eq!(state.finish(), 0x8bfc8ad32a42ba28, "legacy zone colors");
    assert!(skin.decorations.drawer_bg.is_empty());
    assert_eq!(
        skin.notification_drawer.frame.effective_style(),
        DrawerFrameStyle::Chamfer
    );
    let decorations = &skin.decorations;
    // The text-bearing legacy SVGs use system fonts. The reference run uses
    // the same host and 2x scale for both implementations.
    let mut hashes = Vec::new();
    for layer in decorations
        .sidebar
        .iter()
        .chain(&decorations.topbar)
        .chain(&decorations.settings_header)
        .chain(&decorations.notification_drawer)
        .chain(&decorations.canvas)
    {
        let mut state = DefaultHasher::new();
        layer
            .rasterize(layer.logical_size(), 2.)
            .unwrap()
            .as_bytes(0)
            .unwrap()
            .hash(&mut state);
        hashes.push(state.finish());
    }
    assert_eq!(
        hashes,
        [
            0xce9ecb30f0917fe3,
            0x00148e52e0fc06c6,
            0x74dbaa1b7e31610d,
            0xd6c0fb60eecf8236,
            0xa344ac68cb3c9bc9,
        ],
        "legacy decoration pixels"
    );
}
