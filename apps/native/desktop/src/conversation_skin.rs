use std::sync::{Arc, Weak};

use gpui::{prelude::*, *};
use gpui_component::{
    highlighter::HighlightTheme,
    text::TextViewStyle,
    theme::{Theme, ThemeMode},
};

use crate::{
    conversation_style::{ConversationStyle, RADIUS_LG},
    skin_engine::{ResolvedSkin, SurfaceRole, SurfaceRolePalette},
};

pub(super) type ComponentTheme = Theme;

pub(super) fn apply(skin: &ResolvedSkin) -> ComponentTheme {
    let colors = skin.surface(SurfaceRole::Document);
    let mut theme = Theme::default();
    let dark = matou_native_core::skin_pack::contrast_ratio(0xffffffff, colors.background)
        > matou_native_core::skin_pack::contrast_ratio(0x000000ff, colors.background);
    let highlight = if dark {
        HighlightTheme::default_dark()
    } else {
        HighlightTheme::default_light()
    };
    let mut highlight = (*highlight).clone();
    highlight.style.editor_background = Some(rgba(colors.surface_sunken).into());
    highlight.style.editor_foreground = Some(rgba(colors.text).into());

    theme.mode = if dark {
        ThemeMode::Dark
    } else {
        ThemeMode::Light
    };
    theme.highlight_theme = Arc::new(highlight);
    theme.font_size = px(13.);
    theme.radius = px(colors.radius_sm);
    theme.radius_lg = px(colors.radius_md);
    theme.shadow = false;
    theme.foreground = rgba(colors.text).into();
    theme.background = rgba(colors.background).into();
    theme.border = rgba(colors.border).into();
    theme.input = rgba(colors.input_border).into();
    theme.ring = rgba(colors.input_focus_border).into();
    theme.selection = rgba(colors.selected_bg).into();
    theme.muted = rgba(colors.surface_sunken).into();
    theme.muted_foreground = rgba(colors.muted).into();
    theme.accent = rgba(colors.hover_bg).into();
    theme.accent_foreground = rgba(colors.text).into();
    theme.primary = rgba(primary_button_background(colors)).into();
    theme.primary_foreground = rgba(primary_button_foreground()).into();
    theme.primary_hover = theme.primary;
    theme.primary_active = theme.primary;
    theme.secondary = rgba(colors.surface_elevated).into();
    theme.secondary_foreground = rgba(colors.text).into();
    theme.secondary_hover = theme.accent;
    theme.secondary_active = rgba(colors.selected_bg).into();
    theme.link = rgba(colors.accent).into();
    theme.link_active = theme.link;
    theme.link_hover = theme.link;
    theme.list = theme.background;
    theme.list_hover = theme.accent;
    theme.list_active = theme.selection;
    theme.list_active_border = theme.ring;
    theme.popover = theme.secondary;
    theme.popover_foreground = theme.foreground;
    theme
}

struct MountedConversationTheme(Weak<ResolvedSkin>);
impl Global for MountedConversationTheme {}

pub(super) fn mount(skin: &Arc<ResolvedSkin>, cx: &mut App) {
    let target = Arc::downgrade(skin);
    if cx
        .try_global::<MountedConversationTheme>()
        .is_some_and(|mounted| mounted.0.ptr_eq(&target))
    {
        return;
    }
    if !cx.has_global::<MountedConversationTheme>() {
        gpui_component::init(cx);
    }
    cx.set_global(apply(skin));
    cx.set_global(MountedConversationTheme(target));
}

pub(super) fn label(text: impl Into<SharedString>, color: u32) -> Div {
    div().min_w_0().text_color(rgba(color)).child(text.into())
}

pub(super) fn primary_button_text(colors: SurfaceRolePalette) -> Hsla {
    let _ = colors;
    rgba(primary_button_foreground()).into()
}

pub(super) const fn primary_button_foreground() -> u32 {
    0xffffffff
}

pub(super) fn primary_button_background(colors: SurfaceRolePalette) -> u32 {
    let red = ((colors.accent >> 24) & 0xff) as u16;
    let green = ((colors.accent >> 16) & 0xff) as u16;
    let blue = ((colors.accent >> 8) & 0xff) as u16;
    ((red * 82 / 100) as u32) << 24
        | ((green * 82 / 100) as u32) << 16
        | ((blue * 82 / 100) as u32) << 8
        | 0xff
}

pub(super) fn markdown_style(skin: &ResolvedSkin, cx: &App) -> TextViewStyle {
    let style = ConversationStyle::resolve(skin);
    let body_size = style.body_size;
    let theme = Theme::global(cx);
    let mut text_style = TextViewStyle::default()
        .paragraph_gap(rems(1.0))
        .heading_font_size(move |level, _| match level {
            1 => px(21.),
            2 => px(19.),
            3 => px(18.),
            _ => px(body_size),
        })
        .code_block(
            div()
                .bg(rgba(style.code_bg))
                .border_color(rgba(style.border_l1))
                .rounded(px(RADIUS_LG))
                .p(px(16.))
                .style()
                .clone(),
        );
    text_style.heading_base_font_size = px(body_size);
    text_style.is_dark = theme.is_dark();
    text_style.highlight_theme = theme.highlight_theme.clone();
    text_style
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        conversation_view::ConversationView,
        skin_engine::{resolve_builtin_skin, test_warm_popover_skin},
        theme_tokens::AppTheme,
    };
    use matou_native_core::skin_pack::contrast_ratio;

    #[::core::prelude::v1::test]
    fn conversation_skin_refreshes_component_colors_and_preserves_the_editor_and_scroll_mode() {
        let mut cx = TestAppContext::single();
        let light = resolve_builtin_skin(AppTheme::Light, 1);
        let dark = resolve_builtin_skin(AppTheme::Dark, 2);
        let custom = test_warm_popover_skin();
        let host = cx.add_window(|_, cx| ConversationView::new(light.clone(), cx));
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        host.update(&mut cx, |view, window, cx| {
            view.set_follow_tail(false);
            window.focus(view.focus());
            view.input.draft.update(cx, |editor, cx| {
                editor.replace_text_in_range(None, "跨皮肤保留的草稿", window, cx);
            });
        })
        .unwrap();

        for skin in [light, dark, custom] {
            host.update(&mut cx, |view, _, cx| view.set_skin(skin.clone(), cx))
                .unwrap();
            visual.update(|window, cx| window.draw(cx).clear());
            host.update(&mut cx, |view, window, cx| {
                let colors = skin.surface(SurfaceRole::Document);
                let component = Theme::global(cx);
                assert_eq!(
                    component.primary,
                    rgba(primary_button_background(colors)).into()
                );
                assert_eq!(component.foreground, rgba(colors.text).into());
                assert!(
                    contrast_ratio(
                        primary_button_foreground(),
                        primary_button_background(colors)
                    ) >= 4.5
                );
                assert!(contrast_ratio(colors.text, colors.background) >= 4.5);
                assert_eq!(view.input.draft.read(cx).text, "跨皮肤保留的草稿");
                assert!(view.focus().is_focused(window));
                assert!(!view.follows_tail());
            })
            .unwrap();
        }
    }
}
