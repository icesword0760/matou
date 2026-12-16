//! Visual tokens for the conversation card, aligned with the reference
//! desktop client. Built-in light/dark skins use the reference's exact
//! palette; authored skins derive the same hierarchy from their own
//! `SurfaceRolePalette` so the alignment does not hard-code one theme.

use gpui::*;

use crate::skin_engine::{ResolvedSkin, SurfaceRole};

/// Message column cap from the reference transcript.
pub(super) const CONTENT_WIDTH: f32 = 748.;
/// Transcript inset on each side of a narrow card.
pub(super) const SCROLL_GUTTER: f32 = 32.;
/// The composer card is the message column plus 32px.
pub(super) const COMPOSER_WIDTH: f32 = CONTENT_WIDTH + 32.;
pub(super) const COMPOSER_GUTTER: f32 = 16.;
pub(super) const COMPOSER_TEXT_MAX_HEIGHT: f32 = 336.;

pub(super) const RADIUS_SM: f32 = 8.;
pub(super) const RADIUS_LG: f32 = 16.;
pub(super) const RADIUS_XL: f32 = 20.;
pub(super) const RADIUS_PANEL: f32 = 28.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ConversationStyle {
    pub content_width: f32,
    pub composer_width: f32,
    pub scroll_gutter: f32,
    pub background: u32,
    pub text: u32,
    pub secondary: u32,
    pub tertiary: u32,
    pub caption: u32,
    pub border_l1: u32,
    pub border_l2: u32,
    pub border_l3: u32,
    pub hover: u32,
    pub question_badge: u32,
    pub question_hover: u32,
    pub code_bg: u32,
    pub user_bubble: u32,
    pub user_bubble_radius: f32,
    pub user_padding_x: f32,
    pub user_padding_y: f32,
    pub user_text_size: f32,
    pub user_line_height: f32,
    pub user_max_ratio: f32,
    pub user_max_width: f32,
    pub body_size: f32,
    pub body_line_height: f32,
    pub meta_size: f32,
    pub meta_line_height: f32,
    pub tool_row_height: f32,
    pub tool_detail_font: f32,
    pub tool_detail_line: f32,
    pub card_radius: f32,
    pub card_bg: u32,
    pub input_bg: u32,
    pub input_border: u32,
    pub input_radius: f32,
    pub input_top_padding: f32,
    pub input_gap: f32,
    pub selector_bg: u32,
    pub selector_hover: u32,
    pub send_bg: u32,
    pub send_hover: u32,
    pub send_fg: u32,
    pub warning: u32,
    pub warning_secondary: u32,
    pub warning_surface: u32,
}

impl ConversationStyle {
    pub(super) fn resolve(skin: &ResolvedSkin) -> Self {
        let colors = skin.surface(SurfaceRole::Document);
        let dark = skin.settings_is_dark();
        // Built-in skins carry no authored id; packs always do.
        let builtin = !skin.is_custom && skin.id.is_none();
        let (text, secondary, tertiary, caption, border_l1, border_l2, border_l3) = if builtin {
            if dark {
                (
                    0xf9fafbff,
                    0xcfd3d6ff,
                    0xadb2b8ff,
                    0x81858cff,
                    0xffffff0f,
                    0xffffff1f,
                    0xffffff29,
                )
            } else {
                (
                    0x0f1115ff,
                    0x61666bff,
                    0x81858cff,
                    0xadb2b8ff,
                    0x0000000a,
                    0x0000001a,
                    0x0000001f,
                )
            }
        } else {
            (
                colors.text,
                colors.muted,
                blend(colors.muted, colors.background, 0.82),
                blend(colors.muted, colors.background, 0.62),
                blend(colors.border, colors.background, 0.55),
                colors.border,
                colors.border_strong,
            )
        };
        let user_bubble = if builtin {
            if dark { 0x2c2c2eff } else { 0xedf3feff }
        } else {
            blend(colors.accent, colors.background, 0.08)
        };
        let code_bg = if builtin {
            if dark { 0x1b1b1cff } else { 0xf9fafbff }
        } else {
            colors.surface_sunken
        };
        let input_bg = if builtin {
            if dark { 0x2c2c2eff } else { 0xffffffff }
        } else {
            colors.surface_elevated
        };
        let (warning, warning_secondary, warning_surface) = if builtin {
            if dark {
                (0xf59e0bff, 0xf7ad31ff, 0x27241fff)
            } else {
                (0xf59e0bff, 0xf7ad31ff, 0xfef5e7ff)
            }
        } else {
            (
                colors.warning,
                blend(colors.warning, colors.background, 0.82),
                blend(colors.warning, colors.background, 0.12),
            )
        };
        let accent = colors.accent;
        Self {
            content_width: CONTENT_WIDTH,
            composer_width: COMPOSER_WIDTH,
            scroll_gutter: SCROLL_GUTTER,
            background: if builtin {
                if dark { 0x151517ff } else { 0xffffffff }
            } else {
                colors.background
            },
            text,
            secondary,
            tertiary,
            caption,
            border_l1,
            border_l2,
            border_l3,
            hover: colors.hover_bg,
            question_badge: if builtin {
                if dark { 0x61666bff } else { 0xe9ecf2ff }
            } else {
                blend(colors.text, input_bg, 0.12)
            },
            question_hover: if builtin {
                if dark { 0xffffff14 } else { 0x2631480f }
            } else {
                colors.hover_bg
            },
            code_bg,
            user_bubble,
            user_bubble_radius: RADIUS_XL,
            user_padding_x: 16.,
            user_padding_y: 10.,
            user_text_size: 14.,
            user_line_height: 22.,
            user_max_ratio: 0.82,
            user_max_width: CONTENT_WIDTH * 0.702,
            body_size: 14.,
            body_line_height: 24.,
            meta_size: 12.,
            meta_line_height: 20.,
            tool_row_height: 24.,
            tool_detail_font: 11.,
            tool_detail_line: 16.,
            card_radius: RADIUS_XL,
            card_bg: input_bg,
            input_bg,
            input_border: border_l2,
            input_radius: RADIUS_PANEL,
            input_top_padding: 8.,
            input_gap: 12.,
            selector_bg: if builtin {
                if dark { 0x353638ff } else { 0xf5f6f7ff }
            } else {
                blend(colors.text, colors.surface_sunken, 0.06)
            },
            selector_hover: if builtin {
                if dark { 0x353638ff } else { 0xf1f3f5ff }
            } else {
                blend(colors.text, colors.surface_sunken, 0.10)
            },
            send_bg: if builtin {
                if dark { 0x7aaaffff } else { 0x4176e6ff }
            } else {
                accent
            },
            send_hover: if builtin {
                if dark { 0x4176e6ff } else { 0x7aaaffff }
            } else {
                blend(colors.accent, colors.text, 0.16)
            },
            send_fg: if builtin { 0xffffffff } else { colors.accent_text },
            warning,
            warning_secondary,
            warning_surface,
        }
    }

    pub(super) fn soft_shadow(&self) -> Vec<BoxShadow> {
        vec![
            BoxShadow {
                color: rgba(0x00000008).into(),
                offset: point(px(0.), px(4.)),
                blur_radius: px(16.),
                spread_radius: px(0.),
            },
            BoxShadow {
                color: rgba(0x00000008).into(),
                offset: point(px(0.), px(0.)),
                blur_radius: px(24.),
                spread_radius: px(0.),
            },
        ]
    }

    pub(super) fn question_shadow(&self, dark: bool) -> Vec<BoxShadow> {
        let stroke = if dark { self.border_l1 } else { self.border_l2 };
        [(stroke, 0., 0., 0.5), (0x00000008, 3., 8., 0.), (0x00000005, 0., 16., 0.)]
            .into_iter()
            .map(|(color, y, blur, spread)| BoxShadow {
                color: rgba(color).into(),
                offset: point(px(0.), px(y)),
                blur_radius: px(blur),
                spread_radius: px(spread),
            })
            .collect()
    }

    pub(super) fn card_shadow(&self) -> Vec<BoxShadow> {
        vec![BoxShadow {
            color: rgba(0x0000000a).into(),
            offset: point(px(0.), px(2.)),
            blur_radius: px(8.),
            spread_radius: px(0.),
        }]
    }
}

fn blend(foreground: u32, background: u32, alpha: f32) -> u32 {
    let channel = |shift: u32| {
        let fg = ((foreground >> shift) & 0xff) as f32;
        let bg = ((background >> shift) & 0xff) as f32;
        (fg * alpha + bg * (1. - alpha)).round() as u32
    };
    (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | 0xff
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        skin_engine::{resolve_builtin_skin, test_warm_popover_skin},
        theme_tokens::AppTheme,
    };
    use matou_native_core::skin_pack::contrast_ratio;

    #[::core::prelude::v1::test]
    fn builtin_light_uses_reference_values() {
        let skin = resolve_builtin_skin(AppTheme::Light, 0);
        let style = ConversationStyle::resolve(&skin);
        assert_eq!(style.content_width, 748.);
        assert_eq!(style.composer_width, 780.);
        assert_eq!(style.background, 0xffffffff);
        assert_eq!(style.user_max_ratio, 0.82);
        assert!((style.user_max_width - 525.096).abs() < 0.01);
        assert_eq!(style.user_bubble, 0xedf3feff);
        assert_eq!(style.user_bubble_radius, 20.);
        assert_eq!(style.user_padding_x, 16.);
        assert_eq!(style.user_padding_y, 10.);
        assert_eq!(style.body_size, 14.);
        assert_eq!(style.body_line_height, 24.);
        assert_eq!(style.text, 0x0f1115ff);
        assert_eq!(style.tertiary, 0x81858cff);
        assert_eq!(style.input_radius, 28.);
        assert_eq!(style.input_bg, 0xffffffff);
        assert_eq!(style.send_bg, 0x4176e6ff);
        assert_eq!(style.send_hover, 0x7aaaffff);
        assert_eq!(style.selector_bg, 0xf5f6f7ff);
        assert_eq!(style.selector_hover, 0xf1f3f5ff);
        assert_eq!(style.border_l2, 0x0000001a);
    }

    #[::core::prelude::v1::test]
    fn builtin_dark_uses_reference_values() {
        let skin = resolve_builtin_skin(AppTheme::Dark, 0);
        let style = ConversationStyle::resolve(&skin);
        assert_eq!(style.user_bubble, 0x2c2c2eff);
        assert_eq!(style.background, 0x151517ff);
        assert_eq!(style.text, 0xf9fafbff);
        assert_eq!(style.tertiary, 0xadb2b8ff);
        assert_eq!(style.input_bg, 0x2c2c2eff);
        assert_eq!(style.send_bg, 0x7aaaffff);
        assert_eq!(style.send_hover, 0x4176e6ff);
        assert_eq!(style.selector_bg, 0x353638ff);
        assert_eq!(style.selector_hover, 0x353638ff);
        assert_eq!(style.border_l2, 0xffffff1f);
    }

    #[::core::prelude::v1::test]
    fn authored_skins_derive_bubble_and_input_from_their_palette() {
        let skin = test_warm_popover_skin();
        let style = ConversationStyle::resolve(&skin);
        let colors = skin.surface(SurfaceRole::Document);
        assert_eq!(style.text, colors.text);
        assert_eq!(style.background, colors.background);
        assert_eq!(style.input_bg, colors.surface_elevated);
        assert_ne!(style.user_bubble, colors.background);
        assert_eq!(style.send_fg, colors.accent_text);
        assert!(contrast_ratio(style.text, colors.background) >= 4.5);
        assert!(contrast_ratio(style.send_fg, style.send_bg) >= 3.);
    }
}
