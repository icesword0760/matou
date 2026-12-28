use std::sync::{Arc, Weak};
use std::time::Duration;

use gpui::{prelude::*, *};
use gpui_component::{
    Sizable,
    button::{Button, ButtonVariants},
    highlighter::HighlightTheme,
    scroll::{Scrollbar, ScrollbarShow},
    text::TextViewStyle,
    theme::{Theme, ThemeMode},
};
use unicode_segmentation::UnicodeSegmentation;

use crate::{
    conversation_style::{ConversationStyle, RADIUS_LG, RADIUS_SM},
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
    theme.mono_font_size = px(12.5);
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
        rgb(0x6b6d72).into()
    } else {
        rgb(0xa8a8a8).into()
    };
    theme.scrollbar_thumb_hover = if skin.is_custom {
        rgba(colors.text).into()
    } else if dark {
        rgb(0x8e9199).into()
    } else {
        rgb(0x787878).into()
    };
    theme.scrollbar = if dark {
        rgba(0xffffff12).into()
    } else {
        rgba(0x0000000d).into()
    };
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
                .border_1()
                .border_color(rgba(style.border_l2))
                .rounded(px(RADIUS_SM))
                .p(px(12.))
                .style()
                .clone(),
        );
    text_style.heading_base_font_size = px(body_size);
    text_style.is_dark = theme.is_dark();
    text_style.highlight_theme = theme.highlight_theme.clone();
    text_style
}

#[derive(Clone, Debug, PartialEq)]
struct MarkdownTable {
    alignments: Vec<pulldown_cmark::Alignment>,
    header: Vec<SharedString>,
    rows: Vec<Vec<SharedString>>,
    column_shares: Vec<f32>,
    min_width_px: f32,
}

#[derive(Clone, Debug, PartialEq)]
struct MarkdownCodeBlock {
    language: SharedString,
    fence_title: Option<SharedString>,
    highlight_lang: Option<&'static str>,
    code: SharedString,
    diagram_code: Option<SharedString>,
}

struct CodeBlockUiState {
    wrap_override: Option<bool>,
    copied: bool,
    copied_epoch: u64,
    scroll: ScrollHandle,
}

impl Default for CodeBlockUiState {
    fn default() -> Self {
        Self {
            wrap_override: None,
            copied: false,
            copied_epoch: 0,
            scroll: ScrollHandle::new(),
        }
    }
}

struct MarkdownBlock {
    offset: usize,
    text: SharedString,
    top_gap: f32,
    marker: Option<String>,
    list_depth: u8,
    heading_size: Option<f32>,
    table: Option<MarkdownTable>,
    code_block: Option<MarkdownCodeBlock>,
}

fn normalize_highlight_language(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "text" | "txt" | "plain" | "plaintext" | "ascii" | "diagram" | "tree" | "log"
        | "output" | "raw" => None,
        "bash" | "sh" | "zsh" | "shell" | "console" => Some("bash"),
        "c" | "h" => Some("c"),
        "cmake" => Some("cmake"),
        "cpp" | "c++" | "cc" | "cxx" | "hpp" => Some("cpp"),
        "csharp" | "cs" | "c#" => Some("csharp"),
        "css" | "scss" | "less" => Some("css"),
        "diff" | "patch" => Some("diff"),
        "ejs" => Some("ejs"),
        "elixir" | "ex" | "exs" => Some("elixir"),
        "erb" => Some("erb"),
        "go" | "golang" => Some("go"),
        "graphql" | "gql" => Some("graphql"),
        "html" | "htm" | "xml" | "svg" => Some("html"),
        "java" => Some("java"),
        "javascript" | "js" | "mjs" | "cjs" => Some("javascript"),
        "jsx" | "tsx" => Some("tsx"),
        "jsdoc" => Some("jsdoc"),
        "json" | "jsonc" | "jsonl" => Some("json"),
        "make" | "makefile" => Some("make"),
        "markdown" | "md" | "mdx" => Some("markdown"),
        "proto" | "protobuf" => Some("proto"),
        "python" | "py" => Some("python"),
        "ruby" | "rb" => Some("ruby"),
        "rust" | "rs" => Some("rust"),
        "scala" => Some("scala"),
        "sql" | "sqlite" | "postgres" | "postgresql" | "mysql" => Some("sql"),
        "swift" => Some("swift"),
        "toml" => Some("toml"),
        "typescript" | "ts" | "mts" | "cts" => Some("typescript"),
        "yaml" | "yml" => Some("yaml"),
        "zig" => Some("zig"),
        _ => None,
    }
}

fn looks_like_filename_token(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ','));
    if trimmed.is_empty() || trimmed.contains(char::is_whitespace) || trimmed.starts_with('-') {
        return false;
    }
    if let Some(dot_pos) = trimmed.rfind('.') {
        let base = &trimmed[..dot_pos];
        let ext = &trimmed[dot_pos + 1..];
        let valid_ext = !ext.is_empty()
            && ext.len() <= 10
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
            && ext.chars().any(|c| c.is_ascii_alphabetic());
        let valid_base = !base.is_empty()
            && !base.ends_with('/')
            && base.chars().all(|c| {
                c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\' | '@' | '+' | '[' | ']' | '(' | ')')
            });
        valid_ext && valid_base
    } else {
        false
    }
}

fn extract_fence_title_attr(meta: &str) -> Option<String> {
    for key in ["title=", "filename=", "file="] {
        for (idx, _) in meta.match_indices(key) {
            if idx > 0 && !meta.as_bytes()[idx - 1].is_ascii_whitespace() {
                continue;
            }
            let rest = &meta[idx + key.len()..];
            if let Some(quoted) = rest.strip_prefix('"') {
                if let Some(end) = quoted.find('"') {
                    let val = quoted[..end].trim();
                    if !val.is_empty() {
                        return Some(val.to_owned());
                    }
                }
            } else if let Some(quoted) = rest.strip_prefix('\'') {
                if let Some(end) = quoted.find('\'') {
                    let val = quoted[..end].trim();
                    if !val.is_empty() {
                        return Some(val.to_owned());
                    }
                }
            } else {
                let val = rest.split_whitespace().next().unwrap_or("");
                if !val.is_empty() {
                    return Some(val.to_owned());
                }
            }
        }
    }
    meta.split_whitespace()
        .find(|tok| looks_like_filename_token(tok))
        .map(|tok| tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',')).to_owned())
}

fn parse_code_fence_info(info: &str) -> (SharedString, Option<SharedString>, Option<&'static str>) {
    let trimmed = info.trim();
    if trimmed.is_empty() {
        return ("text".into(), None, None);
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let first = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();

    if first.starts_with("title=") || first.starts_with("file=") || first.starts_with("filename=") {
        let title = extract_fence_title_attr(trimmed).map(SharedString::from);
        let inferred = title
            .as_ref()
            .and_then(|t| t.rsplit_once('.').map(|(_, ext)| ext))
            .and_then(normalize_highlight_language);
        return ("text".into(), title, inferred);
    }

    let clean_first = first.trim_matches(',');
    if looks_like_filename_token(clean_first) {
        let ext = clean_first.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        let hl = normalize_highlight_language(ext);
        let lang_label = if ext.is_empty() {
            "text".into()
        } else {
            ext.to_ascii_lowercase().into()
        };
        return (lang_label, Some(clean_first.to_owned().into()), hl);
    }

    let lang_lower = clean_first.to_ascii_lowercase();
    let hl = normalize_highlight_language(&lang_lower);
    let title = if rest.is_empty() {
        None
    } else {
        extract_fence_title_attr(rest).map(SharedString::from)
    };
    (lang_lower.into(), title, hl)
}

const DIAGRAM_TAB_COLUMNS: usize = 4;

fn is_zero_width_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x206F
            | 0x20D0..=0x20FF
            | 0xFE00..=0xFE0F
            | 0xFE20..=0xFE2F
            | 0xE0100..=0xE01EF
    )
}

fn is_wide_char(ch: char) -> bool {
    matches!(
        ch as u32,
        0x1100..=0x115F
            | 0x2E80..=0x303E
            | 0x3041..=0x33FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xA000..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F000..=0x1FAFF
            | 0x20000..=0x3FFFD
    )
}

fn char_display_columns(ch: char) -> usize {
    let code = ch as u32;
    if code < 0x20 || (0x7F..=0x9F).contains(&code) {
        return 0;
    }
    if ch == '\t' {
        return DIAGRAM_TAB_COLUMNS;
    }
    if is_zero_width_char(ch) {
        return 0;
    }
    if is_wide_char(ch) { 2 } else { 1 }
}

fn grapheme_display_columns(grapheme: &str) -> usize {
    grapheme.chars().map(char_display_columns).sum()
}

fn line_display_columns(line: &str) -> usize {
    line.graphemes(true).map(grapheme_display_columns).sum()
}

fn expand_diagram_tabs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut col = 0usize;
    for g in text.graphemes(true) {
        if g == "\n" || g == "\r\n" {
            out.push('\n');
            col = 0;
        } else if g == "\t" {
            let spaces = DIAGRAM_TAB_COLUMNS - (col % DIAGRAM_TAB_COLUMNS);
            for _ in 0..spaces {
                out.push(' ');
            }
            col += spaces;
        } else {
            out.push_str(g);
            col += grapheme_display_columns(g);
        }
    }
    out
}

fn is_diagram_code_block(code: &str, highlight_lang: Option<&str>) -> bool {
    if highlight_lang.is_some() {
        return false;
    }
    let has_box_drawing = code.chars().any(|c| ('\u{2500}'..='\u{257F}').contains(&c));
    if has_box_drawing {
        return true;
    }
    code.chars().any(is_wide_char)
        && code
            .lines()
            .any(|l| matches!(l.trim_start().chars().next(), Some('↓' | '↑')))
}

#[derive(Clone, Copy)]
struct SimpleBoxFrame {
    indent: usize,
    horiz: char,
    vert: char,
    bot_left: char,
    bot_right: char,
    tee_left: char,
    tee_right: char,
}

fn parse_simple_box_top(line: &str) -> Option<SimpleBoxFrame> {
    let trimmed = line.trim_end_matches(' ');
    let indent = trimmed.bytes().take_while(|&b| b == b' ').count();
    let body = &trimmed[indent..];
    let mut chars = body.chars();
    let tl = chars.next()?;
    let tr = chars.next_back()?;
    let (horiz, vert, bot_left, bot_right, tee_left, tee_right) = match (tl, tr) {
        ('┌', '┐') => ('─', '│', '└', '┘', '├', '┤'),
        ('╭', '╮') => ('─', '│', '╰', '╯', '├', '┤'),
        ('╔', '╗') => ('═', '║', '╚', '╝', '╠', '╣'),
        _ => return None,
    };
    let mut count = 0usize;
    for c in chars {
        if c != horiz {
            return None;
        }
        count += 1;
    }
    (count >= 2).then_some(SimpleBoxFrame {
        indent,
        horiz,
        vert,
        bot_left,
        bot_right,
        tee_left,
        tee_right,
    })
}

fn matches_horiz_span(line: &str, indent: usize, left: char, horiz: char, right: char) -> bool {
    let trimmed = line.trim_end_matches(' ');
    let leading = trimmed.bytes().take_while(|&b| b == b' ').count();
    if leading != indent {
        return false;
    }
    let mut chars = trimmed[indent..].chars();
    if chars.next() != Some(left) || chars.next_back() != Some(right) {
        return false;
    }
    let mut count = 0usize;
    for c in chars {
        if c != horiz {
            return false;
        }
        count += 1;
    }
    count >= 2
}

fn matches_box_content_row(line: &str, indent: usize, vert: char) -> bool {
    let trimmed = line.trim_end_matches(' ');
    let leading = trimmed.bytes().take_while(|&b| b == b' ').count();
    if leading != indent {
        return false;
    }
    let mut chars = trimmed[indent..].chars();
    if chars.next() != Some(vert) || chars.next_back() != Some(vert) {
        return false;
    }
    chars.all(|c| c != vert)
}

fn equalize_closed_boxes(code: &str) -> String {
    let expanded = expand_diagram_tabs(code);
    let mut lines: Vec<String> = expanded
        .split('\n')
        .map(|l| l.trim_end_matches(' ').to_owned())
        .collect();
    let mut i = 0usize;
    while i < lines.len() {
        let Some(frame) = parse_simple_box_top(&lines[i]) else {
            i += 1;
            continue;
        };
        let mut bottom = None;
        let mut j = i + 1;
        while j < lines.len() {
            if matches_horiz_span(
                &lines[j],
                frame.indent,
                frame.bot_left,
                frame.horiz,
                frame.bot_right,
            ) {
                if j > i + 1 {
                    bottom = Some(j);
                }
                break;
            }
            if matches_box_content_row(&lines[j], frame.indent, frame.vert)
                || matches_horiz_span(
                    &lines[j],
                    frame.indent,
                    frame.tee_left,
                    frame.horiz,
                    frame.tee_right,
                )
            {
                j += 1;
            } else {
                break;
            }
        }
        let Some(bot_idx) = bottom else {
            i += 1;
            continue;
        };
        let widths: Vec<usize> = (i..=bot_idx)
            .map(|k| line_display_columns(&lines[k]))
            .collect();
        let min_w = widths.iter().copied().min().unwrap_or(0);
        let max_w = widths.iter().copied().max().unwrap_or(0);
        if max_w > min_w && max_w - min_w <= 8 {
            for (offset, k) in (i..=bot_idx).enumerate() {
                let deficit = max_w - widths[offset];
                if deficit == 0 {
                    continue;
                }
                let is_horiz = k == i
                    || k == bot_idx
                    || matches_horiz_span(
                        &lines[k],
                        frame.indent,
                        frame.tee_left,
                        frame.horiz,
                        frame.tee_right,
                    );
                let fill = if is_horiz { frame.horiz } else { ' ' };
                if let Some((last_idx, _)) = lines[k].char_indices().next_back() {
                    let pad: String = std::iter::repeat_n(fill, deficit).collect();
                    lines[k].insert_str(last_idx, &pad);
                }
            }
        }
        i = bot_idx + 1;
    }
    lines.join("\n")
}

fn visual_text_units(text: &str) -> f32 {
    text.chars()
        .map(|ch| {
            if ch.is_control() {
                0.0
            } else if (ch as u32) >= 0x1100 {
                1.85
            } else {
                1.0
            }
        })
        .sum()
}

fn table_column_weight(max_units: f32) -> f32 {
    // Include fixed cell-padding overhead and compress long prose columns
    // sublinearly so short label/tag columns in narrow cards never collapse
    // into single-letter vertical ribbons.
    let clamped = max_units.clamp(4.0, 64.0);
    10.0 + (clamped - 4.0).powf(0.58) * 1.35
}

fn restrict_scroll_to_axis<E: Styled>(mut el: E) -> E {
    el.style().restrict_scroll_to_axis = Some(true);
    el
}

fn table_column_min_px(max_units: f32, token_units: f32) -> f32 {
    // Keep short code/identifier tokens (e.g. EX-CAP-A, CHK-7712) and compact
    // CJK headers (e.g. 核定上限（元）) unbroken on narrow cards while still
    // letting 2-3 column tables fit comfortably without horizontal scrolling.
    let token_px = (token_units.clamp(5.0, 18.0) * 9.4 + 26.0).clamp(88.0, 180.0);
    let prose_floor = if max_units >= 16.0 { 128.0 } else { 88.0 };
    token_px.max(prose_floor)
}

fn list_item_marker(number: Option<u64>, depth: u8) -> String {
    match number {
        Some(n) => format!("{n}."),
        None => match depth {
            0 => "•".to_owned(),
            1 => "▪".to_owned(),
            _ => "◦".to_owned(),
        },
    }
}

fn dedent_list_segment(segment: &str, indent: usize, references: &str) -> SharedString {
    let trimmed = segment.trim_end();
    let mut lines = trimmed.lines();
    let mut text = lines.next().unwrap_or_default().trim_start_matches([' ', '\t']).to_owned();
    for line in lines {
        let spaces = line.bytes().take(indent).take_while(|b| *b == b' ').count();
        text.push('\n');
        text.push_str(&line[spaces..]);
    }
    text.push_str(references);
    text.into()
}

#[allow(clippy::too_many_arguments)]
fn push_markdown_list<'a>(
    source: &'a str,
    events: &mut pulldown_cmark::OffsetIter<'a, pulldown_cmark::DefaultBrokenLinkCallback>,
    list_span: std::ops::Range<usize>,
    mut number: Option<u64>,
    depth: u8,
    initial_gap: f32,
    references: &str,
    blocks: &mut Vec<MarkdownBlock>,
) {
    use pulldown_cmark::{Event, Tag, TagEnd};

    let mut item_gap = initial_gap;
    while let Some((event, item)) = events.next() {
        if event == Event::End(TagEnd::List(number.is_some())) && item == list_span {
            break;
        }
        if event != Event::Start(Tag::Item) {
            continue;
        }

        let line_start = source[..item.start].rfind('\n').map_or(0, |i| i + 1);
        let col = item.start - line_start;
        let raw_item = &source[item.clone()];
        let marker_end = raw_item.find(char::is_whitespace).unwrap_or(raw_item.len());
        let after_marker = raw_item[marker_end..].trim_start_matches([' ', '\t']);
        let body_offset = item.start + (raw_item.len() - after_marker.len());
        let dedent = col + (body_offset - item.start);

        let mut marker = Some(list_item_marker(number, depth));
        let mut seg_start = body_offset;
        let mut seg_offset = item.start;
        let mut emitted_any = false;

        while let Some((child, span)) = events.next() {
            if child == Event::End(TagEnd::Item) && span == item {
                break;
            }
            if let Event::TaskListMarker(checked) = child
                && span.start == body_offset
            {
                marker = Some(if checked { "☑" } else { "☐" }.into());
                let ws = source[span.end..item.end]
                    .bytes()
                    .take_while(|b| *b == b' ' || *b == b'\t')
                    .count();
                seg_start = span.end + ws;
            } else if let Event::Start(Tag::List(sub_number)) = child {
                let before = source
                    .get(seg_start..span.start)
                    .unwrap_or_default()
                    .trim_matches(['\r', '\n']);
                if !before.trim().is_empty() || !emitted_any {
                    blocks.push(MarkdownBlock {
                        offset: seg_offset,
                        text: dedent_list_segment(before, dedent, references),
                        top_gap: if emitted_any { 4. } else { item_gap },
                        marker: marker.take().or_else(|| Some(String::new())),
                        list_depth: depth,
                        heading_size: None,
                        table: None,
                        code_block: None,
                    });
                    emitted_any = true;
                }
                push_markdown_list(
                    source,
                    events,
                    span.clone(),
                    sub_number,
                    depth.saturating_add(1),
                    4.,
                    references,
                    blocks,
                );
                seg_start = span.end;
                seg_offset = span.end;
            }
        }

        let tail = source
            .get(seg_start..item.end)
            .unwrap_or_default()
            .trim_matches(['\r', '\n']);
        if !tail.trim().is_empty() || !emitted_any {
            blocks.push(MarkdownBlock {
                offset: seg_offset,
                text: dedent_list_segment(tail, dedent, references),
                top_gap: if emitted_any { 4. } else { item_gap },
                marker: marker.take().or_else(|| Some(String::new())),
                list_depth: depth,
                heading_size: None,
                table: None,
                code_block: None,
            });
        }
        number = number.map(|n| n.saturating_add(1));
        item_gap = if depth == 0 { 6. } else { 4. };
    }
}

// The non-scrollable TextView passes is_last=true to every root child, and
// gpui-component's nested ListItem reuses a constant "li" element ID that drops
// text on items 2..N. Flatten lists recursively here so every item gets its
// own unique offset and TextView block.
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
        if let Event::Start(Tag::List(number)) = event {
            push_markdown_list(
                source,
                &mut events,
                range,
                number,
                0,
                gap,
                &references,
                &mut blocks,
            );
            continue;
        }

        if let Event::Start(Tag::Table(alignments)) = event {
            let mut header = Vec::<SharedString>::new();
            let mut rows = Vec::<Vec<SharedString>>::new();
            let mut col_weights = vec![4.0_f32; alignments.len()];
            let mut col_token_units = vec![4.0_f32; alignments.len()];
            let mut in_head = false;
            let mut current_row = Vec::<SharedString>::new();

            while let Some((table_event, table_span)) = events.next() {
                match table_event {
                    Event::End(TagEnd::Table) if table_span == range => break,
                    Event::Start(Tag::TableHead) => {
                        in_head = true;
                        current_row.clear();
                    }
                    Event::End(TagEnd::TableHead) => {
                        in_head = false;
                        header = std::mem::take(&mut current_row);
                    }
                    Event::Start(Tag::TableRow) => {
                        current_row.clear();
                    }
                    Event::End(TagEnd::TableRow) => {
                        if in_head {
                            header = std::mem::take(&mut current_row);
                        } else {
                            rows.push(std::mem::take(&mut current_row));
                        }
                    }
                    Event::Start(Tag::TableCell) => {
                        let col_ix = current_row.len();
                        let mut cell_inner = None::<std::ops::Range<usize>>;
                        let mut cell_units = 0.0_f32;
                        let mut cell_token_units = 0.0_f32;
                        for (cell_ev, cell_sp) in events.by_ref() {
                            if cell_ev == Event::End(TagEnd::TableCell) && cell_sp == table_span {
                                break;
                            }
                            match &cell_ev {
                                Event::Text(t) => {
                                    let units = visual_text_units(t);
                                    cell_units += units;
                                    if in_head {
                                        cell_token_units = cell_token_units.max(units.min(14.0));
                                    } else {
                                        for part in t.split_whitespace() {
                                            if part.is_ascii() {
                                                cell_token_units = cell_token_units
                                                    .max(visual_text_units(part).min(16.0));
                                            }
                                        }
                                    }
                                }
                                Event::Code(c) => {
                                    let units = visual_text_units(c) + 1.5;
                                    cell_units += units;
                                    cell_token_units = cell_token_units.max(units.min(18.0));
                                }
                                _ => {}
                            }
                            if let Some(inner) = &mut cell_inner {
                                inner.start = inner.start.min(cell_sp.start);
                                inner.end = inner.end.max(cell_sp.end);
                            } else {
                                cell_inner = Some(cell_sp);
                            }
                        }
                        if col_weights.len() <= col_ix {
                            col_weights.resize(col_ix + 1, 4.0);
                            col_token_units.resize(col_ix + 1, 4.0);
                        }
                        col_weights[col_ix] =
                            col_weights[col_ix].max(cell_units.clamp(4.0, 72.0));
                        col_token_units[col_ix] = col_token_units[col_ix].max(cell_token_units);
                        let raw_cell = cell_inner
                            .map_or("", |sp| source[sp].trim())
                            .replace("\\|", "|");
                        let cell_md = if raw_cell.is_empty() {
                            SharedString::default()
                        } else if references.is_empty() {
                            raw_cell.into()
                        } else {
                            format!("{raw_cell}{references}").into()
                        };
                        current_row.push(cell_md);
                    }
                    _ => {}
                }
            }

            let num_cols = col_weights
                .len()
                .max(header.len())
                .max(rows.iter().map(Vec::len).max().unwrap_or(0));
            if num_cols > 0 {
                col_weights.resize(num_cols, 4.0);
                col_token_units.resize(num_cols, 4.0);
                let min_width_px: f32 = col_weights
                    .iter()
                    .zip(col_token_units.iter())
                    .map(|(&u, &tok)| table_column_min_px(u, tok))
                    .sum();
                let weights: Vec<f32> = col_weights
                    .into_iter()
                    .map(table_column_weight)
                    .collect();
                let sum: f32 = weights.iter().sum::<f32>().max(1.0);
                let column_shares = weights.into_iter().map(|w| w / sum).collect();
                blocks.push(MarkdownBlock {
                    offset: range.start,
                    text: SharedString::default(),
                    top_gap: gap,
                    marker: None,
                    list_depth: 0,
                    heading_size: None,
                    table: Some(MarkdownTable {
                        alignments,
                        header,
                        rows,
                        column_shares,
                        min_width_px,
                    }),
                    code_block: None,
                });
            }
            continue;
        }

        if let Event::Start(Tag::CodeBlock(kind)) = event {
            let info = match &kind {
                pulldown_cmark::CodeBlockKind::Fenced(info) => info.as_ref(),
                pulldown_cmark::CodeBlockKind::Indented => "",
            };
            let (language, fence_title, highlight_lang) = parse_code_fence_info(info);
            let mut code_buf = String::new();
            for (nested, span) in events.by_ref() {
                if nested == Event::End(TagEnd::CodeBlock) && span == range {
                    break;
                }
                if let Event::Text(chunk) = nested {
                    code_buf.push_str(&chunk);
                }
            }
            let clean_code = code_buf
                .strip_suffix("\r\n")
                .or_else(|| code_buf.strip_suffix('\n'))
                .unwrap_or(&code_buf)
                .to_owned();
            let diagram_code = is_diagram_code_block(&clean_code, highlight_lang)
                .then(|| equalize_closed_boxes(&clean_code).into());
            let raw = source[range.clone()].trim_end();
            blocks.push(MarkdownBlock {
                offset: range.start,
                text: format!("{raw}{references}").into(),
                top_gap: gap,
                marker: None,
                list_depth: 0,
                heading_size: None,
                table: None,
                code_block: Some(MarkdownCodeBlock {
                    language,
                    fence_title,
                    highlight_lang,
                    code: clean_code.into(),
                    diagram_code,
                }),
            });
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
            list_depth: 0,
            heading_size,
            table: None,
            code_block: None,
        });
    }
    blocks
}

pub(super) type MarkdownScrollMap =
    std::cell::RefCell<std::collections::HashMap<SharedString, ScrollHandle>>;

pub(super) type MarkdownLinkHandler = std::rc::Rc<dyn Fn(String, &mut Window, &mut App)>;

struct ParsedInlineMarkdownLinks {
    text: String,
    highlights: Vec<(std::ops::Range<usize>, HighlightStyle)>,
    links: Vec<(std::ops::Range<usize>, SharedString)>,
}

fn parse_inline_markdown_with_links(
    source: &str,
    skin: &ResolvedSkin,
    cx: &App,
) -> Option<ParsedInlineMarkdownLinks> {
    use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(source, options);

    let conv_style = ConversationStyle::resolve(skin);
    let link_color: Hsla = Theme::global(cx).link;

    let mut text = String::new();
    let mut highlights: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
    let mut links: Vec<(std::ops::Range<usize>, SharedString)> = Vec::new();

    let mut bold = 0usize;
    let mut italic = 0usize;
    let mut strike = 0usize;
    let mut active_link: Option<(usize, String)> = None;
    let mut has_any_link = false;

    let push_run = |text: &mut String,
                    highlights: &mut Vec<(std::ops::Range<usize>, HighlightStyle)>,
                    slice: &str,
                    is_code: bool,
                    bold: usize,
                    italic: usize,
                    strike: usize,
                    in_link: bool| {
        if slice.is_empty() {
            return;
        }
        let start = text.len();
        text.push_str(slice);
        let end = text.len();
        if bold > 0 || italic > 0 || strike > 0 || is_code || in_link {
            let mut hs = HighlightStyle::default();
            if bold > 0 {
                hs.font_weight = Some(FontWeight::BOLD);
            }
            if italic > 0 {
                hs.font_style = Some(FontStyle::Italic);
            }
            if strike > 0 {
                hs.strikethrough = Some(StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                });
            }
            if is_code {
                hs.background_color = Some(rgba(conv_style.code_bg).into());
            }
            if in_link {
                hs.color = Some(link_color);
                hs.underline = Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(link_color),
                    wavy: false,
                });
            }
            highlights.push((start..end, hs));
        }
    };

    for event in parser {
        match event {
            Event::Start(Tag::Strong) => bold += 1,
            Event::End(TagEnd::Strong) => bold = bold.saturating_sub(1),
            Event::Start(Tag::Emphasis) => italic += 1,
            Event::End(TagEnd::Emphasis) => italic = italic.saturating_sub(1),
            Event::Start(Tag::Strikethrough) => strike += 1,
            Event::End(TagEnd::Strikethrough) => strike = strike.saturating_sub(1),
            Event::Start(Tag::Link { dest_url, .. }) => {
                has_any_link = true;
                active_link = Some((text.len(), dest_url.into_string()));
            }
            Event::End(TagEnd::Link) => {
                if let Some((start, dest)) = active_link.take() {
                    if start < text.len() && !dest.is_empty() {
                        links.push((start..text.len(), dest.into()));
                    }
                }
            }
            Event::Text(s) => {
                push_run(
                    &mut text,
                    &mut highlights,
                    &s,
                    false,
                    bold,
                    italic,
                    strike,
                    active_link.is_some(),
                );
            }
            Event::Code(s) => {
                push_run(
                    &mut text,
                    &mut highlights,
                    &s,
                    true,
                    bold,
                    italic,
                    strike,
                    active_link.is_some(),
                );
            }
            Event::SoftBreak | Event::HardBreak => {
                text.push('\n');
            }
            Event::End(TagEnd::Paragraph) => {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
            }
            _ => {}
        }
    }

    while text.ends_with('\n') {
        text.pop();
    }
    if !has_any_link || links.is_empty() || text.is_empty() {
        return None;
    }
    let len = text.len();
    highlights.retain(|(r, _)| r.start < r.end && r.end <= len);
    links.retain(|(r, _)| r.start < r.end && r.end <= len);
    if links.is_empty() {
        return None;
    }
    Some(ParsedInlineMarkdownLinks {
        text,
        highlights,
        links,
    })
}

fn render_inline_markdown_with_links(
    element_id: SharedString,
    source: &str,
    skin: &ResolvedSkin,
    on_link: &MarkdownLinkHandler,
    cx: &App,
) -> Option<AnyElement> {
    let parsed = parse_inline_markdown_with_links(source, skin, cx)?;
    let styled = StyledText::new(parsed.text).with_highlights(parsed.highlights);
    let (ranges, targets): (Vec<_>, Vec<_>) = parsed.links.into_iter().unzip();
    let handler = on_link.clone();
    Some(
        div()
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .child(
                InteractiveText::new(ElementId::from(element_id), styled).on_click(
                    ranges,
                    move |index, window, cx| {
                        if let Some(target) = targets.get(index) {
                            handler(target.to_string(), window, cx);
                        }
                    },
                ),
            )
            .into_any_element(),
    )
}

fn resolve_hscroll_handle(
    store: Option<&MarkdownScrollMap>,
    scroll_key: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> ScrollHandle {
    if let Some(store) = store {
        let mut map = store.borrow_mut();
        if let Some(existing) = map.get(&scroll_key) {
            return existing.clone();
        }
        if map.len() < 128 {
            let handle = ScrollHandle::new();
            map.insert(scroll_key, handle.clone());
            return handle;
        }
    }
    window
        .use_keyed_state(scroll_key, cx, |_, _| ScrollHandle::new())
        .read(cx)
        .clone()
}

fn render_markdown_table(
    key: &SharedString,
    offset: usize,
    table: &MarkdownTable,
    base_style: &TextViewStyle,
    skin: &ResolvedSkin,
    hscroll_store: Option<&MarkdownScrollMap>,
    on_link: Option<&MarkdownLinkHandler>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    use gpui_component::text::TextView;
    use pulldown_cmark::Alignment;

    let colors = skin.surface(SurfaceRole::Document);
    let mut cell_style = base_style.clone().paragraph_gap(rems(0.));
    cell_style.heading_base_font_size = base_style.heading_base_font_size;

    let num_cols = table.column_shares.len();
    let total_rows = usize::from(!table.header.is_empty()) + table.rows.len();
    let mut rendered_rows = Vec::with_capacity(total_rows);

    let all_rows = (!table.header.is_empty())
        .then_some((0_usize, true, table.header.as_slice()))
        .into_iter()
        .chain(
            table
                .rows
                .iter()
                .enumerate()
                .map(|(ix, r)| (ix + 1, false, r.as_slice())),
        );

    for (visual_row_ix, (row_key_ix, is_header, cells)) in all_rows.enumerate() {
        let is_last_row = visual_row_ix + 1 == total_rows;
        let mut row_cells = Vec::with_capacity(num_cols);
        for col_ix in 0..num_cols {
            let share = table
                .column_shares
                .get(col_ix)
                .copied()
                .unwrap_or(1.0 / (num_cols.max(1) as f32));
            let align = table
                .alignments
                .get(col_ix)
                .copied()
                .unwrap_or(Alignment::None);
            let is_last_col = col_ix + 1 == num_cols;
            let cell_md = cells.get(col_ix).cloned().unwrap_or_default();

            let cell_content = if cell_md.is_empty() {
                div().min_w_0().w_full().h_auto()
            } else if let Some(linked) = on_link.and_then(|handler| {
                render_inline_markdown_with_links(
                    SharedString::from(format!(
                        "{key}:table:{offset}:r{row_key_ix}:c{col_ix}:links"
                    )),
                    &cell_md,
                    skin,
                    handler,
                    cx,
                )
            }) {
                div().min_w_0().w_full().h_auto().child(linked)
            } else {
                div().min_w_0().w_full().h_auto().child(
                    TextView::markdown(
                        SharedString::from(format!(
                            "{key}:table:{offset}:r{row_key_ix}:c{col_ix}"
                        )),
                        cell_md,
                        window,
                        cx,
                    )
                    .style(cell_style.clone())
                    .selectable(true)
                    .min_w_0()
                    .w_full()
                    .h_auto(),
                )
            };

            row_cells.push(
                div()
                    .w(relative(share))
                    .flex_none()
                    .min_w_0()
                    .h_auto()
                    .px(px(8.))
                    .py(px(6.))
                    .whitespace_normal()
                    .when(is_header, |cell| cell.font_weight(FontWeight::SEMIBOLD))
                    .when(align == Alignment::Center, |cell| {
                        cell.flex().justify_center().text_center()
                    })
                    .when(align == Alignment::Right, |cell| {
                        cell.flex().justify_end().text_right()
                    })
                    .when(!is_last_col, |cell| {
                        cell.border_r_1().border_color(rgba(colors.border))
                    })
                    .child(cell_content),
            );
        }

        let r_ix = visual_row_ix;
        rendered_rows.push(
            div()
                .debug_selector(move || format!("conversation-md-table-{offset}-r{r_ix}"))
                .w_full()
                .min_w_0()
                .h_auto()
                .flex_none()
                .flex()
                .flex_row()
                .when(is_header, |r| r.bg(rgba(colors.surface_sunken)))
                .when(!is_last_row, |r| {
                    r.border_b_1().border_color(rgba(colors.border))
                })
                .children(row_cells),
        );
    }

    let table_scroll = resolve_hscroll_handle(
        hscroll_store,
        SharedString::from(format!("{key}:table-scroll:{offset}")),
        window,
        cx,
    );

    let inner_table = div()
        .min_w_full()
        .w(px(table.min_width_px))
        .h_auto()
        .flex()
        .flex_col()
        .children(rendered_rows);

    let scroll_body = restrict_scroll_to_axis(
        div()
            .id(SharedString::from(format!("{key}:tablescroll:{offset}")))
            .w_full()
            .min_w_0()
            .h_auto()
            .overflow_x_scroll()
            .track_scroll(&table_scroll)
            .when(num_cols >= 4, |el| el.pb(px(14.)))
            .child(inner_table),
    );

    let table_hbar = div()
        .debug_selector(move || format!("conversation-md-tablehbar-{offset}"))
        .absolute()
        .left_0()
        .right_0()
        .bottom_0()
        .h(px(16.))
        .child(
            Scrollbar::horizontal(&table_scroll)
                .id(SharedString::from(format!("{key}:tablehbar:{offset}")))
                .scroll_size(size(px(table.min_width_px), px(0.)))
                .scrollbar_show(ScrollbarShow::Always),
        );

    div()
        .debug_selector(move || format!("conversation-md-table-{offset}"))
        .relative()
        .w_full()
        .min_w_0()
        .h_auto()
        .flex()
        .flex_col()
        .border_1()
        .border_color(rgba(colors.border))
        .rounded(px(colors.radius_sm))
        .overflow_hidden()
        .child(scroll_body)
        .child(table_hbar)
}

fn longest_backtick_run(text: &str) -> usize {
    let mut best = 0usize;
    let mut cur = 0usize;
    for b in text.bytes() {
        if b == b'`' {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

fn measure_mono_cell_width(
    mono_family: &SharedString,
    font_size: Pixels,
    color: u32,
    window: &Window,
) -> Pixels {
    let mut font = window.text_style().font();
    font.family = mono_family.clone();
    let run = TextRun {
        len: 1,
        font,
        color: rgba(color).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let measured = window
        .text_system()
        .shape_line("0".into(), font_size, &[run], None)
        .width;
    if measured > px(2.) {
        measured
    } else {
        px(7.5)
    }
}

fn render_diagram_grid(
    offset: usize,
    text: &str,
    mono_family: SharedString,
    font_size: Pixels,
    line_height: Pixels,
    text_color: u32,
    cell_width: Pixels,
) -> Div {
    let mut rows = Vec::new();
    for (line_ix, line) in text.split('\n').enumerate() {
        let mut cells = Vec::new();
        let mut ascii_start = 0usize;
        for (byte_ix, grapheme) in line.grapheme_indices(true) {
            if grapheme.is_ascii() {
                continue;
            }
            if ascii_start < byte_ix {
                let run = &line[ascii_start..byte_ix];
                cells.push(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .w(cell_width * run.len() as f32)
                        .child(run.to_owned()),
                );
            }
            let cols = grapheme_display_columns(grapheme).max(1);
            cells.push(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .w(cell_width * cols as f32)
                    .when(cols >= 2, |cell| cell.flex().justify_center())
                    .child(grapheme.to_owned()),
            );
            ascii_start = byte_ix + grapheme.len();
        }
        if ascii_start < line.len() {
            let run = &line[ascii_start..];
            cells.push(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .w(cell_width * run.len() as f32)
                    .child(run.to_owned()),
            );
        }
        rows.push(
            div()
                .debug_selector(move || {
                    format!("conversation-md-diagram-{offset}-r{line_ix}")
                })
                .flex()
                .items_center()
                .h(line_height)
                .whitespace_nowrap()
                .children(cells),
        );
    }
    let max_cols = text
        .lines()
        .map(line_display_columns)
        .max()
        .unwrap_or(1);
    let diagram_width = cell_width * (max_cols as f32);
    div()
        .w(diagram_width)
        .min_w(diagram_width)
        .flex_none()
        .flex()
        .flex_col()
        .font_family(mono_family)
        .text_size(font_size)
        .line_height(line_height)
        .text_color(rgba(text_color))
        .children(rows)
}

fn render_markdown_code_block(
    key: &SharedString,
    offset: usize,
    block: &MarkdownCodeBlock,
    base_style: &TextViewStyle,
    skin: &ResolvedSkin,
    hscroll_store: Option<&MarkdownScrollMap>,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    use gpui_component::text::TextView;

    let style = ConversationStyle::resolve(skin);
    let mono_family = Theme::global(cx).mono_font_family.clone();
    let mono_size = Theme::global(cx).mono_font_size;
    let line_height = px(19.);

    let ui_state = window.use_keyed_state(
        SharedString::from(format!("{key}:codeblock-ui:{offset}")),
        cx,
        |_, _| CodeBlockUiState::default(),
    );
    let is_diagram = block.diagram_code.is_some();
    let wrapped = ui_state.read(cx).wrap_override.unwrap_or(!is_diagram);
    let copied = ui_state.read(cx).copied;

    let title_label = block
        .fence_title
        .clone()
        .unwrap_or_else(|| block.language.clone());

    let copy_code = block.code.clone();
    let ui_for_copy = ui_state.clone();
    let copy_tip = if copied { "已复制" } else { "复制代码" };
    let copy_button = Button::new(SharedString::from(format!("{key}:codecopy:{offset}")))
        .debug_selector(move || format!("conversation-md-codecopy-{offset}"))
        .ghost()
        .with_size(px(24.))
        .size(px(24.))
        .rounded(px(6.))
        .p_0()
        .tooltip(copy_tip)
        .child(
            svg()
                .size(px(13.5))
                .text_color(rgba(if copied { style.text } else { style.tertiary }))
                .path(if copied {
                    "icons/check.svg"
                } else {
                    "icons/copy.svg"
                }),
        )
        .on_click(move |_, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(copy_code.to_string()));
            let next_epoch = ui_for_copy.read(cx).copied_epoch.wrapping_add(1);
            ui_for_copy.update(cx, |s, _| {
                s.copied = true;
                s.copied_epoch = next_epoch;
            });
            window.refresh();
            let ui_reset = ui_for_copy.clone();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
                let _ = cx.update(|cx| {
                    let changed = ui_reset.update(cx, |s, _| {
                        if s.copied_epoch == next_epoch {
                            s.copied = false;
                            true
                        } else {
                            false
                        }
                    });
                    if changed {
                        cx.refresh_windows();
                    }
                });
            })
            .detach();
        });

    let mut actions = div().flex().flex_none().items_center().gap(px(3.));
    if !is_diagram {
        let ui_for_wrap = ui_state.clone();
        let wrap_tip = if wrapped {
            "取消自动换行"
        } else {
            "自动换行"
        };
        let wrap_btn = Button::new(SharedString::from(format!("{key}:codewrap:{offset}")))
            .debug_selector(move || format!("conversation-md-codewrap-{offset}"))
            .ghost()
            .with_size(px(24.))
            .size(px(24.))
            .rounded(px(6.))
            .p_0()
            .tooltip(wrap_tip)
            .when(wrapped, |btn| btn.bg(rgba(style.selector_bg)))
            .child(
                div()
                    .font_family(mono_family.clone())
                    .text_size(px(12.))
                    .line_height(px(14.))
                    .text_color(rgba(if wrapped { style.text } else { style.tertiary }))
                    .child("↵"),
            )
            .on_click(move |_, window, cx| {
                ui_for_wrap.update(cx, |s, _| {
                    let cur = s.wrap_override.unwrap_or(true);
                    s.wrap_override = Some(!cur);
                });
                window.refresh();
            });
        actions = actions.child(wrap_btn);
    }
    actions = actions.child(copy_button);

    let header = div()
        .debug_selector(move || format!("conversation-md-codeheader-{offset}"))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .pt(px(6.))
        .pb(px(2.))
        .pl(px(12.))
        .pr(px(6.))
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(mono_family.clone())
                .text_size(px(11.5))
                .line_height(px(16.))
                .text_color(rgba(style.tertiary))
                .debug_selector(move || format!("conversation-md-codelang-{offset}"))
                .child(title_label),
        )
        .child(actions);

    let cell_width = measure_mono_cell_width(&mono_family, mono_size, style.text, window);
    let code_scroll = resolve_hscroll_handle(
        hscroll_store,
        SharedString::from(format!("{key}:code-scroll:{offset}")),
        window,
        cx,
    );

    let body = if let Some(diagram_text) = &block.diagram_code {
        let max_cols = diagram_text
            .lines()
            .map(line_display_columns)
            .max()
            .unwrap_or(1);
        let diagram_content_width = cell_width * (max_cols as f32) + px(24.);
        let scroller = restrict_scroll_to_axis(
            div()
                .id(SharedString::from(format!("{key}:codediagram:{offset}")))
                .w_full()
                .min_w_0()
                .overflow_x_scroll()
                .track_scroll(&code_scroll)
                .px(px(12.))
                .pt(px(4.))
                .pb(px(16.))
                .child(render_diagram_grid(
                    offset,
                    diagram_text,
                    mono_family,
                    mono_size,
                    line_height,
                    style.text,
                    cell_width,
                )),
        );
        let hbar = div()
            .debug_selector(move || format!("conversation-md-codehbar-{offset}"))
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(16.))
            .child(
                Scrollbar::horizontal(&code_scroll)
                    .id(SharedString::from(format!("{key}:codehbar:{offset}")))
                    .scroll_size(size(diagram_content_width, px(0.)))
                    .scrollbar_show(ScrollbarShow::Always),
            );
        div()
            .relative()
            .w_full()
            .min_w_0()
            .child(scroller)
            .child(hbar)
    } else {
        let ticks = "`".repeat(longest_backtick_run(&block.code).max(2) + 1);
        let fenced_md: SharedString = match block.highlight_lang {
            Some(hl) => format!("{ticks}{hl}\n{}\n{ticks}", block.code).into(),
            None => format!("{ticks}\n{}\n{ticks}", block.code).into(),
        };
        let mut inner_style = base_style.clone().paragraph_gap(rems(0.)).code_block(
            div()
                .bg(rgba(style.code_bg))
                .p(px(0.))
                .rounded(px(0.))
                .style()
                .clone(),
        );
        inner_style.heading_base_font_size = base_style.heading_base_font_size;

        let rich = TextView::markdown(
            SharedString::from(format!("{key}:codebody:{offset}")),
            fenced_md,
            window,
            cx,
        )
        .style(inner_style)
        .selectable(true)
        .min_w_0()
        .w_full()
        .h_auto();

        if wrapped {
            div()
                .w_full()
                .min_w_0()
                .px(px(12.))
                .pt(px(4.))
                .pb(px(12.))
                .child(rich)
        } else {
            let max_cols = block
                .code
                .lines()
                .map(line_display_columns)
                .max()
                .unwrap_or(20);
            let unwrapped_width = cell_width * (max_cols as f32) + px(28.);
            let scroller = restrict_scroll_to_axis(
                div()
                    .id(SharedString::from(format!("{key}:codescroll:{offset}")))
                    .w_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&code_scroll)
                    .px(px(12.))
                    .pt(px(4.))
                    .pb(px(16.))
                    .child(div().min_w_full().w(unwrapped_width).flex_none().child(rich)),
            );
            let hbar = div()
                .debug_selector(move || format!("conversation-md-codehbar-{offset}"))
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(16.))
                .child(
                    Scrollbar::horizontal(&code_scroll)
                        .id(SharedString::from(format!("{key}:codehbar:{offset}")))
                        .scroll_size(size(unwrapped_width + px(24.), px(0.)))
                        .scrollbar_show(ScrollbarShow::Always),
                );
            div()
                .relative()
                .w_full()
                .min_w_0()
                .child(scroller)
                .child(hbar)
        }
    };

    div()
        .debug_selector(move || format!("conversation-md-codeblock-{offset}"))
        .w_full()
        .min_w_0()
        .h_auto()
        .flex()
        .flex_col()
        .rounded(px(RADIUS_SM))
        .border_1()
        .border_color(rgba(style.border_l2))
        .bg(rgba(style.code_bg))
        .overflow_hidden()
        .child(header)
        .child(body)
}

pub(super) fn assistant_markdown(
    key: SharedString,
    source: &str,
    skin: &ResolvedSkin,
    hscroll_store: Option<&MarkdownScrollMap>,
    on_link: Option<MarkdownLinkHandler>,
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
            let row = div().mt(px(block.top_gap)).w_full().min_w_0().flex_none();
            if let Some(table) = &block.table {
                return row
                    .debug_selector(|| format!("conversation-md-block-{}", block.offset))
                    .child(render_markdown_table(
                        &key,
                        block.offset,
                        table,
                        &style,
                        skin,
                        hscroll_store,
                        on_link.as_ref(),
                        window,
                        cx,
                    ));
            }
            if let Some(code_block) = &block.code_block {
                return row
                    .debug_selector(|| format!("conversation-md-block-{}", block.offset))
                    .child(render_markdown_code_block(
                        &key,
                        block.offset,
                        code_block,
                        &style,
                        skin,
                        hscroll_store,
                        window,
                        cx,
                    ));
            }
            let rich: AnyElement = if let Some(linked) = on_link.as_ref().and_then(|handler| {
                render_inline_markdown_with_links(
                    SharedString::from(format!("{key}:block:{}:links", block.offset)),
                    &block.text,
                    skin,
                    handler,
                    cx,
                )
            }) {
                linked
            } else {
                TextView::markdown(
                    SharedString::from(format!("{key}:block:{}", block.offset)),
                    block.text.clone(),
                    window,
                    cx,
                )
                .style(style.clone())
                .selectable(true)
                .min_w_0()
                .w_full()
                .h_auto()
                .into_any_element()
            };
            if let Some(marker) = &block.marker {
                let indent_px = f32::from(block.list_depth.min(4)) * 18.;
                row.debug_selector(|| format!("conversation-md-item-{}", block.offset))
                    .when(indent_px > 0., |el| el.pl(px(indent_px)))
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
        assert_eq!(blocks.len(), 9);
        assert_eq!(blocks[0].heading_size, Some(21.));
        assert_eq!(blocks[1].heading_size, Some(19.));
        assert_eq!(blocks[1].text.as_str(), "**B**");
        assert_eq!(blocks[2].heading_size, Some(18.));
        assert_eq!(blocks[3].marker.as_deref(), Some("7."));
        assert_eq!(blocks[3].list_depth, 0);
        assert_eq!(blocks[3].text.as_str(), "First");
        assert_eq!(blocks[4].marker.as_deref(), Some("▪"));
        assert_eq!(blocks[4].list_depth, 1);
        assert_eq!(blocks[4].text.as_str(), "nested");
        assert_eq!(blocks[5].marker.as_deref(), Some("8."));
        assert_eq!(blocks[5].list_depth, 0);
        assert_eq!(blocks[6].text.as_str(), "```rust\n- literal\n```");
        assert_eq!(blocks[7].text.as_str(), "> quote");
        let table = blocks[8].table.as_ref().expect("parsed markdown table");
        assert_eq!(table.header, vec![SharedString::from("A"), SharedString::from("B")]);
        assert_eq!(table.rows, vec![vec![SharedString::from("1"), SharedString::from("2")]]);
    }

    #[::core::prelude::v1::test]
    fn nested_list_with_many_items_renders_every_sub_item_with_distinct_block_and_visible_bounds() {
        use matou_native_runtime::conversation::{
            ConversationEvent, EventEnvelope, EventMeta, ProviderId,
        };
        let md = "**管理层变更摘要（只读核对）**\n\n- 核对结果：共 12 批、异常 27 条。\n- 异常编号：\n  - 第 1 批：B01-TX2；第 2 批：B02-TX2；第 3 批：B03-TX2；第 4 批：B04-TX2\n  - 第 5 批：B05-TX2、B05-TX3\n  - 第 6 批：B06-TX1、B06-TX2、B06-TX3\n  - 第 7 批：B07-TX1、B07-TX2、B07-TX3\n  - 第 8 批：B08-TX1、B08-TX2、B08-TX3\n  - 第 9 批：B09-TX1、B09-TX2、B09-TX3\n  - 第 10 批：B10-TX1、B10-TX2、B10-TX3\n  - 第 11 批：B11-TX1、B11-TX2、B11-TX3\n  - 第 12 批：B12-TX1、B12-TX2、B12-TX3\n- 规则核验：等额交易均触发人工复核。";
        let blocks = markdown_blocks(md);
        let nested: Vec<&MarkdownBlock> = blocks.iter().filter(|b| b.list_depth == 1).collect();
        assert_eq!(nested.len(), 9, "all 9 nested items must be flattened as distinct blocks");
        assert!(nested[0].text.contains("B01-TX2"));
        assert!(nested[1].text.contains("B05-TX2"));
        assert!(nested[8].text.contains("B12-TX3"));
        let offsets: std::collections::HashSet<usize> = blocks.iter().map(|b| b.offset).collect();
        assert_eq!(offsets.len(), blocks.len(), "every flattened block must have a unique offset");

        let mut cx = TestAppContext::single();
        let light = resolve_builtin_skin(AppTheme::Light, 1);
        let host = cx.add_window(|_, cx| {
            let mut v = ConversationView::new(light.clone(), cx);
            v.apply(
                EventEnvelope {
                    meta: EventMeta {
                        provider: ProviderId::Claude,
                        card_id: "card".into(),
                        session_id: "session".into(),
                        generation: 1,
                        sequence: 1,
                    },
                    event: ConversationEvent::MessageDone {
                        turn_id: "t1".into(),
                        item_id: "m1".into(),
                        role: matou_native_runtime::conversation::MessageRole::Assistant,
                        text: md.into(),
                    },
                },
                cx,
            );
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(360.), px(900.)));
        visual.update(|window, cx| window.draw(cx).clear());
        visual.update(|window, cx| window.draw(cx).clear());

        for item in &nested {
            let sel: &'static str =
                Box::leak(format!("conversation-md-item-{}", item.offset).into_boxed_str());
            let bounds = visual
                .debug_bounds(sel)
                .unwrap_or_else(|| panic!("missing rendered bounds for nested item: {}", item.text));
            assert!(
                bounds.size.width > px(100.) && bounds.size.height >= px(18.),
                "nested item '{}' collapsed to invisible bounds: {bounds:?}",
                item.text
            );
        }
    }

    #[::core::prelude::v1::test]
    fn markdown_table_weights_ascii_paths_above_short_cjk_labels_without_truncating() {
        let md = "| 文件 | 改动 |\n|---|---|\n| `src/server.js` | 新增任务路由与请求日志 |\n| `docs/02-API-CONTRACT.md` | 新增中文接口契约 |";
        let blocks = markdown_blocks(md);
        assert_eq!(blocks.len(), 1);
        let table = blocks[0].table.as_ref().expect("table block");
        assert_eq!(table.rows.len(), 2);
        assert_eq!(table.rows[1][0].as_str(), "`docs/02-API-CONTRACT.md`");
        assert_eq!(table.rows[1][1].as_str(), "新增中文接口契约");
        // 23-char inline-code path needs more horizontal share than 10 CJK chars (unlike UTF-8 byte len 23 vs 30).
        assert!(
            table.column_shares[0] > table.column_shares[1],
            "expected path column share ({}) > CJK column share ({})",
            table.column_shares[0],
            table.column_shares[1]
        );
        assert!((table.column_shares.iter().sum::<f32>() - 1.0).abs() < 1e-5);
    }

    #[::core::prelude::v1::test]
    fn markdown_table_four_column_matrix_keeps_short_edge_columns_readable() {
        let md = "| 工具 | 权限与环境实测 | 模型与推理强度实测 | 仅菜单可见 |\n| --- | --- | --- | --- |\n| Claude Code | 跳过权限检查，新卡继承。设置新增 DeepSeek 企业直连 `https://api.deepseek.com/anthropic`。 | Opus 对应 Flash，high 答 703，low 答 731。原卡切到 Sonnet medium 后用订阅续答 742。 | xhigh、max |\n| Codex | 完全免审批。登录后斜杠菜单正常。 | 从 `gpt-6.3-astra` high 切到 `gpt-6.2-sol` low 再切 medium。 | xhigh、max、ultra |\n| DSH | 完全免审批。 | `deepseek-flash` 从 high 切到 low 答 416，换 pro 保留 low 再切 high 答 409。 | off、max |";
        let blocks = markdown_blocks(md);
        assert_eq!(blocks.len(), 1);
        let table = blocks[0].table.as_ref().expect("4-col table");
        assert_eq!(table.column_shares.len(), 4);
        assert!((table.column_shares.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        // Edge label/tier columns must keep >= 15% each so words like "Codex" / "xhigh"
        // never collapse into single-letter vertical ribbons inside narrow cards.
        assert!(
            table.column_shares[0] >= 0.15,
            "first column share too narrow: {}",
            table.column_shares[0]
        );
        assert!(
            table.column_shares[3] >= 0.17,
            "last column share too narrow: {}",
            table.column_shares[3]
        );
        assert!(table.column_shares[1] > table.column_shares[0]);
        assert!(table.column_shares[2] > table.column_shares[3]);
    }

    #[::core::prelude::v1::test]
    fn markdown_table_does_not_overlap_following_paragraph_across_width_changes() {
        use matou_native_runtime::conversation::{
            ConversationEvent, EventEnvelope, EventMeta, ProviderId,
        };
        let mut cx = TestAppContext::single();
        let light = resolve_builtin_skin(AppTheme::Light, 1);
        let reply_md = "已实现 `GET /api/tasks`、优先级筛选、逐项 `riskLevel` 分级及安全实时请求日志。\n\n- **测试全绿**：3 项原统计测试、15 个分级边界用例、14 次回环 HTTP 请求，以及数据不变性检查全部通过。测试监听已关闭。\n- **风险分布**：`high` 1 条、`medium` 1 条、`low` 4 条、`null` 0 条。活动逾期仍为 9 小时。\n- **启动命令**：`node src/server.js`，默认监听 `127.0.0.1:4100`，支持 `PORT` 环境变量。\n\n本次仅改动四个白名单文件：\n\n| 文件 | 改动 |\n|---|---|\n| `src/server.js` | 新增任务路由与请求日志 |\n| `src/risk.js` | 新增风险分级模块 |\n| `test.js` | 增补测试，保留原断言 |\n| `docs/02-API-CONTRACT.md` | 新增中文接口契约 |\n\n已核对 Git 差异及未跟踪文件，`git diff --check` 通过，阶段一成果完整保留，其他文件未改动。未提交、未安装依赖、未访问外网。";
        let blocks = markdown_blocks(reply_md);
        let table_offset = blocks
            .iter()
            .find(|b| b.table.is_some())
            .expect("table block")
            .offset;
        let after_offset = blocks
            .last()
            .expect("trailing paragraph")
            .offset;

        let host = cx.add_window(|_, cx| {
            let mut v = ConversationView::new(light.clone(), cx);
            v.apply(
                EventEnvelope {
                    meta: EventMeta {
                        provider: ProviderId::Codex,
                        card_id: "card".into(),
                        session_id: "session".into(),
                        generation: 1,
                        sequence: 1,
                    },
                    event: ConversationEvent::MessageDelta {
                        turn_id: "t1".into(),
                        item_id: "m1".into(),
                        text: reply_md.into(),
                    },
                },
                cx,
            );
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        let tb_sel: &'static str = Box::leak(format!("conversation-md-table-{table_offset}").into_boxed_str());
        let r4_sel: &'static str = Box::leak(format!("conversation-md-table-{table_offset}-r4").into_boxed_str());
        let pb_sel: &'static str = Box::leak(format!("conversation-md-block-{after_offset}").into_boxed_str());
        for w in [380.0_f32, 760.0_f32, 400.0_f32, 820.0_f32] {
            visual.simulate_resize(size(px(w), px(1200.)));
            visual.update(|window, cx| window.draw(cx).clear());
            let tb = visual
                .debug_bounds(tb_sel)
                .expect("table bounds");
            let r4 = visual
                .debug_bounds(r4_sel)
                .expect("last table row bounds");
            let pb = visual
                .debug_bounds(pb_sel)
                .expect("after paragraph bounds");
            assert!(
                (tb.size.width - pb.size.width).abs() <= px(1.0),
                "width={w}: table width {:?} != paragraph width {:?}",
                tb.size.width,
                pb.size.width
            );
            assert!(
                r4.bottom() <= tb.bottom() + px(1.0) && tb.bottom() <= pb.top() + px(0.5),
                "width={w}: r4={r4:?} table={tb:?} overlapped following paragraph={pb:?}",
            );
        }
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

    #[::core::prelude::v1::test]
    fn code_fence_parsing_separates_plaintext_diagrams_from_typed_languages_and_titles() {
        let md = "```text\n底栏\nDeepSeek-V4.1-Flash ▾\n        ↓\n┌─────────────────────────────┐\n│ 模型                         │\n│ ✓ DeepSeek-V4.1-Flash    1M │\n│   DeepSeek-V4-Pro        1M │\n│                             │\n│ 推理强度                     │\n│ 默认   none   low  high  max │\n└─────────────────────────────┘\n        ↓ 点击 Pro\nDeepSeek-V4-Pro ▾\n```\n\n```rust title=\"src/main.rs\"\nfn main() {\n    println!(\"ok\");\n}\n```\n\n```\nplain unlabeled\n```";
        let blocks = markdown_blocks(md);
        assert_eq!(blocks.len(), 3);

        let diagram = blocks[0].code_block.as_ref().expect("diagram code block");
        assert_eq!(diagram.language.as_str(), "text");
        assert_eq!(diagram.fence_title, None);
        assert_eq!(diagram.highlight_lang, None);
        let equalized = diagram.diagram_code.as_ref().expect("equalized diagram");
        let box_lines: Vec<&str> = equalized.lines().skip(3).take(8).collect();
        assert_eq!(box_lines.len(), 8);
        for line in &box_lines {
            assert_eq!(
                line_display_columns(line),
                32,
                "every row of the closed CJK box must align to 32 columns: {line:?}"
            );
        }

        let rust_block = blocks[1].code_block.as_ref().expect("rust code block");
        assert_eq!(rust_block.language.as_str(), "rust");
        assert_eq!(
            rust_block.fence_title.as_ref().map(|s| s.as_str()),
            Some("src/main.rs")
        );
        assert_eq!(rust_block.highlight_lang, Some("rust"));
        assert!(rust_block.diagram_code.is_none());

        let unlabeled = blocks[2].code_block.as_ref().expect("unlabeled block");
        assert_eq!(unlabeled.language.as_str(), "text");
        assert_eq!(unlabeled.highlight_lang, None);
        assert!(unlabeled.diagram_code.is_none());
    }

    #[::core::prelude::v1::test]
    fn code_block_frame_renders_header_copy_action_and_straight_cjk_diagram_borders() {
        use matou_native_runtime::conversation::{
            ConversationEvent, EventEnvelope, EventMeta, ProviderId,
        };
        let mut cx = TestAppContext::single();
        let light = resolve_builtin_skin(AppTheme::Light, 1);
        let md = "### 正常切换\n\n```text\n底栏\nDeepSeek-V4.1-Flash ▾\n        ↓\n┌─────────────────────────────┐\n│ 模型                         │\n│ ✓ DeepSeek-V4.1-Flash    1M │\n│   DeepSeek-V4-Pro        1M │\n│                             │\n│ 推理强度                     │\n│ 默认   none   low  high  max │\n└─────────────────────────────┘\n        ↓ 点击 Pro\nDeepSeek-V4-Pro ▾\n```";
        let blocks = markdown_blocks(md);
        let code_offset = blocks[1].offset;

        let host = cx.add_window(|_, cx| {
            let mut v = ConversationView::new(light.clone(), cx);
            v.apply(
                EventEnvelope {
                    meta: EventMeta {
                        provider: ProviderId::Codex,
                        card_id: "card".into(),
                        session_id: "session".into(),
                        generation: 1,
                        sequence: 1,
                    },
                    event: ConversationEvent::MessageDone {
                        turn_id: "t1".into(),
                        item_id: "m1".into(),
                        role: matou_native_runtime::conversation::MessageRole::Assistant,
                        text: md.into(),
                    },
                },
                cx,
            );
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(640.), px(900.)));
        visual.update(|window, cx| window.draw(cx).clear());

        let frame_sel: &'static str =
            Box::leak(format!("conversation-md-codeblock-{code_offset}").into_boxed_str());
        let header_sel: &'static str =
            Box::leak(format!("conversation-md-codeheader-{code_offset}").into_boxed_str());
        let copy_sel: &'static str =
            Box::leak(format!("conversation-md-codecopy-{code_offset}").into_boxed_str());
        assert!(visual.debug_bounds(frame_sel).is_some());
        assert!(visual.debug_bounds(header_sel).is_some());

        // Rows 3..=10 are the closed box rows; all 8 rendered row widths must match within 0.5px!
        let mut box_rights = Vec::new();
        for r in 3..=10 {
            let sel: &'static str =
                Box::leak(format!("conversation-md-diagram-{code_offset}-r{r}").into_boxed_str());
            let row_bounds = visual.debug_bounds(sel).expect("diagram box row bounds");
            box_rights.push(row_bounds.right());
        }
        let first_right = box_rights[0];
        for (idx, right) in box_rights.iter().enumerate() {
            assert!(
                (*right - first_right).abs() <= px(0.5),
                "box row {} right edge {:?} misaligned from top border {:?}",
                idx + 3,
                right,
                first_right
            );
        }

        // Clicking the header Copy button copies the clean raw code block without fences.
        let copy_bounds = visual.debug_bounds(copy_sel).expect("copy button bounds");
        visual.simulate_click(copy_bounds.center(), Modifiers::none());
        let clipped = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default();
        assert!(clipped.starts_with("底栏\nDeepSeek-V4.1-Flash ▾"));
        assert!(clipped.ends_with("DeepSeek-V4-Pro ▾"));
        assert!(!clipped.contains("```"));
    }

    #[::core::prelude::v1::test]
    fn wide_five_column_table_preserves_unbroken_codes_and_horizontal_scroll_on_narrow_cards() {
        use matou_native_runtime::conversation::{
            ConversationEvent, EventEnvelope, EventMeta, ProviderId,
        };
        let md = "| 规则编码 | 例外类型 | 适用客户范围 | 核定上限（元） | 终审放行要求 |\n|---|---|---|---|---|\n| `EX-CAP-A` | 常规单笔例外豁免 | 标准研发与运营租户 | `4500` | 运营主管单人复核 |\n| `EX-CAP-B` | 政企大额批量例外 | 政企多租户与集团客户 | `18000` | 必须经过 `复核闸门-R7`（`CHK-7712`） |\n| `EX-CAP-SLA` | 故障赔付联动抵扣 | 联动 `pulse-billing` 账单池 | `360` | 与计费月结快照对齐 |\n\n后续正文不得被表格遮挡。";
        let blocks = markdown_blocks(md);
        let table = blocks[0].table.as_ref().expect("5-col table");
        assert!(
            table.min_width_px >= 560.0,
            "5-col table min_width_px too narrow for unbroken codes: {}",
            table.min_width_px
        );
        let table_offset = blocks[0].offset;
        let after_offset = blocks.last().expect("trailing paragraph").offset;

        let mut cx = TestAppContext::single();
        let light = resolve_builtin_skin(AppTheme::Light, 1);
        let host = cx.add_window(|_, cx| {
            let mut v = ConversationView::new(light.clone(), cx);
            v.apply(
                EventEnvelope {
                    meta: EventMeta {
                        provider: ProviderId::Claude,
                        card_id: "card".into(),
                        session_id: "session".into(),
                        generation: 1,
                        sequence: 1,
                    },
                    event: ConversationEvent::MessageDone {
                        turn_id: "t1".into(),
                        item_id: "m1".into(),
                        role: matou_native_runtime::conversation::MessageRole::Assistant,
                        text: md.into(),
                    },
                },
                cx,
            );
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(380.), px(900.)));
        visual.update(|window, cx| window.draw(cx).clear());

        let tb_sel: &'static str =
            Box::leak(format!("conversation-md-table-{table_offset}").into_boxed_str());
        let r3_sel: &'static str =
            Box::leak(format!("conversation-md-table-{table_offset}-r3").into_boxed_str());
        let pb_sel: &'static str =
            Box::leak(format!("conversation-md-block-{after_offset}").into_boxed_str());
        let tb = visual.debug_bounds(tb_sel).expect("table bounds");
        let r3 = visual.debug_bounds(r3_sel).expect("last row bounds");
        let pb = visual.debug_bounds(pb_sel).expect("after paragraph bounds");
        assert!(
            r3.size.width > tb.size.width + px(120.0),
            "5-col table rows ({:?}) should overflow narrow card viewport ({:?}) horizontally instead of splitting short codes",
            r3.size.width,
            tb.size.width
        );
        assert!(
            tb.bottom() <= pb.top() + px(0.5),
            "table ({tb:?}) must not overlap following paragraph ({pb:?})"
        );

        // Plain vertical mouse wheel over the wide table must NOT drift horizontally!
        let before_left = r3.left();
        visual.simulate_event(ScrollWheelEvent {
            position: tb.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
        });
        visual.update(|window, cx| window.draw(cx).clear());
        let r3_after_wheel = visual.debug_bounds(r3_sel).expect("table row after vertical wheel");
        assert!(
            (r3_after_wheel.left() - before_left).abs() <= px(0.5),
            "plain vertical wheel over table must not scroll horizontally: before={before_left:?}, after={:?}",
            r3_after_wheel.left()
        );

        // Dragging the table's horizontal scrollbar thumb must actually scroll columns leftward!
        let hbar_sel: &'static str =
            Box::leak(format!("conversation-md-tablehbar-{table_offset}").into_boxed_str());
        let hbar = visual.debug_bounds(hbar_sel).expect("table horizontal scrollbar bounds");
        let start = point(hbar.left() + px(28.), hbar.center().y);
        let end = point(hbar.right() - px(24.), hbar.center().y);
        std::thread::sleep(Duration::from_millis(20));
        visual.simulate_mouse_move(start, None, Modifiers::none());
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        std::thread::sleep(Duration::from_millis(20));
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());
        let r3_after = visual.debug_bounds(r3_sel).expect("table row after hbar drag");
        assert!(
            r3_after.left() < before_left - px(80.),
            "dragging table horizontal scrollbar did not scroll content: before={before_left:?}, after={:?}, hbar={hbar:?}, tb={tb:?}, r3={r3:?}",
            r3_after.left()
        );
    }

    #[::core::prelude::v1::test]
    fn wide_cjk_diagram_scrolls_horizontally_when_dragging_visible_scrollbar() {
        use matou_native_runtime::conversation::{
            ConversationEvent, EventEnvelope, EventMeta, ProviderId,
        };
        let md = "```\n┌──────────────────┐     ┌──────────────────┐     ┌────────────────────────┐\n│  1. 交易入池初筛 │ ──▶ │  2. 例外阈值校验 │ ──▶ │  3. 复核闸门-R7 (终审) │\n│   币种 / 时区    │     │  4500 / 18000    │     │   校验码: CHK-7712     │\n└──────────────────┘     └──────────────────┘     └────────────────────────┘\n```";
        let blocks = markdown_blocks(md);
        let code_offset = blocks[0].offset;

        let mut cx = TestAppContext::single();
        let light = resolve_builtin_skin(AppTheme::Light, 1);
        let host = cx.add_window(|_, cx| {
            let mut v = ConversationView::new(light.clone(), cx);
            v.apply(
                EventEnvelope {
                    meta: EventMeta {
                        provider: ProviderId::Claude,
                        card_id: "card".into(),
                        session_id: "session".into(),
                        generation: 1,
                        sequence: 1,
                    },
                    event: ConversationEvent::MessageDone {
                        turn_id: "t1".into(),
                        item_id: "m1".into(),
                        role: matou_native_runtime::conversation::MessageRole::Assistant,
                        text: md.into(),
                    },
                },
                cx,
            );
            v
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(380.), px(900.)));
        visual.update(|window, cx| window.draw(cx).clear());

        let row0_sel: &'static str =
            Box::leak(format!("conversation-md-diagram-{code_offset}-r0").into_boxed_str());
        let hbar_sel: &'static str =
            Box::leak(format!("conversation-md-codehbar-{code_offset}").into_boxed_str());
        let row0_before = visual.debug_bounds(row0_sel).expect("diagram row 0 bounds");
        let hbar = visual.debug_bounds(hbar_sel).expect("diagram horizontal scrollbar bounds");
        let start = point(hbar.left() + px(28.), hbar.center().y);
        let end = point(hbar.right() - px(24.), hbar.center().y);
        std::thread::sleep(Duration::from_millis(20));
        visual.simulate_mouse_move(start, None, Modifiers::none());
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        std::thread::sleep(Duration::from_millis(20));
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());

        let row0_after = visual.debug_bounds(row0_sel).expect("diagram row 0 after drag");
        assert!(
            row0_after.left() < row0_before.left() - px(80.),
            "dragging diagram horizontal scrollbar did not reveal step 3: before={:?}, after={:?}, hbar={hbar:?}, row0={row0_before:?}",
            row0_before.left(),
            row0_after.left()
        );
    }

    #[::core::prelude::v1::test]
    fn wide_table_preserves_horizontal_scroll_offset_across_task_switch_unmount() {
        use matou_native_runtime::conversation::{
            ConversationEvent, EventEnvelope, EventMeta, ProviderId,
        };
        struct SwitchHost {
            show_conversation: bool,
            conversation: gpui::Entity<ConversationView>,
        }
        impl gpui::Render for SwitchHost {
            fn render(&mut self, _window: &mut Window, _cx: &mut gpui::Context<Self>) -> impl IntoElement {
                if self.show_conversation {
                    div().size_full().child(self.conversation.clone())
                } else {
                    div().size_full().child("other task")
                }
            }
        }

        let md = "| 规则编码 | 例外类型 | 适用客户范围 | 核定上限（元） | 终审放行要求 |\n|---|---|---|---|---|\n| `EX-CAP-A` | 常规单笔例外豁免 | 标准研发与运营租户 | `4500` | 运营主管单人复核 |\n| `EX-CAP-B` | 政企大额批量例外 | 政企多租户与集团客户 | `18000` | 必须经过 `复核闸门-R7`（`CHK-7712`） |";
        let blocks = markdown_blocks(md);
        let table_offset = blocks[0].offset;

        let mut cx = TestAppContext::single();
        let light = resolve_builtin_skin(AppTheme::Light, 1);
        let host = cx.add_window(|_, cx| {
            let conversation = cx.new(|cx| {
                let mut v = ConversationView::new(light.clone(), cx);
                v.apply(
                    EventEnvelope {
                        meta: EventMeta {
                            provider: ProviderId::Claude,
                            card_id: "card".into(),
                            session_id: "session".into(),
                            generation: 1,
                            sequence: 1,
                        },
                        event: ConversationEvent::MessageDone {
                            turn_id: "t1".into(),
                            item_id: "m1".into(),
                            role: matou_native_runtime::conversation::MessageRole::Assistant,
                            text: md.into(),
                        },
                    },
                    cx,
                );
                v
            });
            SwitchHost {
                show_conversation: true,
                conversation,
            }
        });
        let mut visual = VisualTestContext::from_window(host.into(), &cx);
        visual.simulate_resize(size(px(380.), px(900.)));
        visual.update(|window, cx| window.draw(cx).clear());

        let r2_sel: &'static str =
            Box::leak(format!("conversation-md-table-{table_offset}-r2").into_boxed_str());
        let hbar_sel: &'static str =
            Box::leak(format!("conversation-md-tablehbar-{table_offset}").into_boxed_str());
        let before_left = visual.debug_bounds(r2_sel).expect("row 2 bounds").left();
        let hbar = visual.debug_bounds(hbar_sel).expect("table hbar bounds");
        let start = point(hbar.left() + px(28.), hbar.center().y);
        let end = point(hbar.right() - px(24.), hbar.center().y);
        std::thread::sleep(Duration::from_millis(20));
        visual.simulate_mouse_move(start, None, Modifiers::none());
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        std::thread::sleep(Duration::from_millis(20));
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
        visual.update(|window, cx| window.draw(cx).clear());

        let after_drag_left = visual.debug_bounds(r2_sel).expect("row 2 after drag").left();
        assert!(
            after_drag_left < before_left - px(80.),
            "drag must scroll table right first: before={before_left:?}, after={after_drag_left:?}"
        );

        // Switch away to another task (unmounts ConversationView for 2 full frames)
        host.update(&mut visual, |h, _window, cx| {
            h.show_conversation = false;
            cx.notify();
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());
        visual.update(|window, cx| window.draw(cx).clear());

        // Switch back to the original task
        host.update(&mut visual, |h, _window, cx| {
            h.show_conversation = true;
            cx.notify();
        })
        .unwrap();
        visual.update(|window, cx| window.draw(cx).clear());

        let after_return_left = visual.debug_bounds(r2_sel).expect("row 2 after return").left();
        assert!(
            (after_return_left - after_drag_left).abs() < px(2.),
            "table horizontal scroll reset across task switch: dragged={after_drag_left:?}, returned={after_return_left:?}"
        );
    }

    #[::core::prelude::v1::test]
    fn inline_markdown_link_parser_extracts_chinese_paths_and_leaves_plain_paragraphs_alone() {
        let cx = gpui::TestAppContext::single();
        let skin = resolve_builtin_skin(AppTheme::Light, 0);
        cx.update(|cx| {
            gpui_component::init(cx);
            assert!(
                parse_inline_markdown_with_links("这是一段没有链接的普通中文文本。", &skin, cx)
                    .is_none()
            );

            let line = "[独立复审报告](</Users/demo/四端复验/复审.md>) · [验收录像](</Users/demo/四端复验/四端补测.html>)";
            let parsed = parse_inline_markdown_with_links(line, &skin, cx)
                .expect("paragraph with links must parse");
            assert_eq!(parsed.text, "独立复审报告 · 验收录像");
            assert_eq!(parsed.links.len(), 2);
            assert_eq!(&parsed.text[parsed.links[0].0.clone()], "独立复审报告");
            assert_eq!(parsed.links[0].1.as_ref(), "/Users/demo/四端复验/复审.md");
            assert_eq!(&parsed.text[parsed.links[1].0.clone()], "验收录像");
            assert_eq!(
                parsed.links[1].1.as_ref(),
                "/Users/demo/四端复验/四端补测.html"
            );
        });
    }
}
