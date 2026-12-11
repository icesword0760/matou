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
    // The component's default ThemeColor has zero alpha for both thumb states.
    theme.scrollbar_thumb = if skin.is_custom {
        rgba(colors.muted).into()
    } else if dark {
        rgb(0x545557).into()
    } else {
        rgb(0xd4d4d4).into()
    };
    theme.scrollbar_thumb_hover = theme.scrollbar_thumb;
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

struct MarkdownBlock {
    offset: usize,
    text: SharedString,
    top_gap: f32,
    marker: Option<String>,
    heading_size: Option<f32>,
}

// The non-scrollable TextView passes is_last=true to every root child.
// Parse boundaries once per message revision and give TextView the rich text
// inside each block. A fenced example or a nested list stays inside its parent.
fn markdown_blocks(source: &str) -> Vec<MarkdownBlock> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(source, options);
    let references: String = parser
        .reference_definitions()
        .iter()
        .map(|(_, def)| format!("\n\n{}", &source[def.span.clone()]))
        .collect();
    let mut events = parser.into_offset_iter();
    let mut blocks = Vec::new();

    while let Some((event, range)) = events.next() {
        let gap = if blocks.is_empty() { 0. } else { 16. };
        if let Event::Start(Tag::List(mut number)) = event {
            let mut item_gap = gap;
            while let Some((event, item)) = events.next() {
                if event == Event::End(TagEnd::List(number.is_some())) {
                    break;
                }
                if event != Event::Start(Tag::Item) {
                    continue;
                }

                let mut marker = number.map_or_else(|| "•".to_owned(), |n| format!("{n}."));
                let raw = source[item.clone()].trim_end();
                let marker_end = raw.find(char::is_whitespace).unwrap_or(raw.len());
                let mut body = raw[marker_end..].trim_start_matches([' ', '\t']);
                let indent = raw.len() - body.len();
                for (child, span) in events.by_ref() {
                    if child == Event::End(TagEnd::Item) && span == item {
                        break;
                    }
                    if let Event::TaskListMarker(checked) = child
                        && span.start == item.start + indent
                    {
                        marker = if checked { "☑" } else { "☐" }.into();
                        body = source[span.end..item.end].trim_start_matches([' ', '\t']);
                    }
                }
                let mut lines = body.lines();
                let mut text = lines.next().unwrap_or_default().to_owned();
                for line in lines {
                    let spaces = line.bytes().take(indent).take_while(|b| *b == b' ').count();
                    text.push('\n');
                    text.push_str(&line[spaces..]);
                }
                text.push_str(&references);
                blocks.push(MarkdownBlock {
                    offset: item.start,
                    text: text.into(),
                    top_gap: item_gap,
                    marker: Some(marker),
                    heading_size: None,
                });
                number = number.map(|n| n.saturating_add(1));
                item_gap = 6.;
            }
            continue;
        }

        let mut inner = None::<std::ops::Range<usize>>;
        if let Event::Start(tag) = &event {
            for (nested, span) in events.by_ref() {
                if nested == Event::End(tag.to_end()) && span == range {
                    break;
                }
                if let Some(inner) = &mut inner {
                    inner.end = inner.end.max(span.end);
                } else {
                    inner = Some(span);
                }
            }
        }
        let offset = range.start;
        let (raw, heading_size) = if let Event::Start(Tag::Heading { level, .. }) = event {
            let size = match level as u8 {
                1 => 21.,
                2 => 19.,
                _ => 18.,
            };
            (inner.map_or("", |span| &source[span]), Some(size))
        } else {
            (source[range].trim_end(), None)
        };
        blocks.push(MarkdownBlock {
            offset,
            text: format!("{raw}{references}").into(),
            top_gap: gap,
            marker: None,
            heading_size,
        });
    }
    blocks
}

pub(super) fn assistant_markdown(
    key: SharedString,
    source: &str,
    skin: &ResolvedSkin,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    use gpui_component::text::TextView;
    use std::rc::Rc;

    let parse = || (source.to_owned(), Rc::new(markdown_blocks(source)));
    let cache = window.use_keyed_state(SharedString::from(format!("{key}:layout")), cx, |_, _| {
        parse()
    });
    if cache.read(cx).0 != source {
        cache.update(cx, |state, _| *state = parse());
    }
    let blocks = cache.read(cx).1.clone();
    let style = markdown_style(skin, cx);
    div()
        .w_full()
        .min_w_0()
        .flex()
        .flex_col()
        .children(blocks.iter().map(|block| {
            let rich = TextView::markdown(
                SharedString::from(format!("{key}:block:{}", block.offset)),
                block.text.clone(),
                window,
                cx,
            )
            .style(style.clone())
            .selectable(true)
            .min_w_0()
            .w_full();
            let row = div().mt(px(block.top_gap));
            if let Some(marker) = &block.marker {
                row.debug_selector(|| format!("conversation-md-item-{}", block.offset))
                    .flex()
                    .items_start()
                    .child(div().min_w(px(18.)).flex_none().child(marker.clone()))
                    .child(div().flex_1().min_w_0().child(rich))
            } else {
                row.debug_selector(|| format!("conversation-md-block-{}", block.offset))
                    .when_some(block.heading_size, |row, size| {
                        row.text_size(px(size)).font_weight(FontWeight::BOLD)
                    })
                    .child(rich)
            }
        }))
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
    fn markdown_keeps_heading_levels_list_numbers_and_multiline_blocks() {
        let markdown = "# A\n\n## **B**\n\n### C\n\n7. First\n   - nested\n8. Second\n\n```rust\n- literal\n```\n\n> quote\n\n| A | B |\n|---|---|\n| 1 | 2 |";
        let blocks = markdown_blocks(markdown);
        assert_eq!(blocks.len(), 8);
        assert_eq!(blocks[0].heading_size, Some(21.));
        assert_eq!(blocks[1].heading_size, Some(19.));
        assert_eq!(blocks[1].text.as_str(), "**B**");
        assert_eq!(blocks[2].heading_size, Some(18.));
        assert_eq!(blocks[3].marker.as_deref(), Some("7."));
        assert_eq!(blocks[3].text.as_str(), "First\n- nested");
        assert_eq!(blocks[4].marker.as_deref(), Some("8."));
        assert_eq!(blocks[5].text.as_str(), "```rust\n- literal\n```");
        assert_eq!(blocks[6].text.as_str(), "> quote");
        assert!(blocks[7].text.ends_with("| 1 | 2 |"));
    }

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
