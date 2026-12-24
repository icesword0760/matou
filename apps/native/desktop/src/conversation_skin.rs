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

#[derive(Clone, Debug, PartialEq)]
struct MarkdownTable {
    alignments: Vec<pulldown_cmark::Alignment>,
    header: Vec<SharedString>,
    rows: Vec<Vec<SharedString>>,
    column_shares: Vec<f32>,
}

struct MarkdownBlock {
    offset: usize,
    text: SharedString,
    top_gap: f32,
    marker: Option<String>,
    heading_size: Option<f32>,
    table: Option<MarkdownTable>,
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
                    table: None,
                });
                number = number.map(|n| n.saturating_add(1));
                item_gap = 6.;
            }
            continue;
        }

        if let Event::Start(Tag::Table(alignments)) = event {
            let mut header = Vec::<SharedString>::new();
            let mut rows = Vec::<Vec<SharedString>>::new();
            let mut col_weights = vec![4.0_f32; alignments.len()];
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
                        for (cell_ev, cell_sp) in events.by_ref() {
                            if cell_ev == Event::End(TagEnd::TableCell) && cell_sp == table_span {
                                break;
                            }
                            match &cell_ev {
                                Event::Text(t) => cell_units += visual_text_units(t),
                                Event::Code(c) => cell_units += visual_text_units(c) + 1.5,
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
                        }
                        col_weights[col_ix] =
                            col_weights[col_ix].max(cell_units.clamp(4.0, 72.0));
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
                    heading_size: None,
                    table: Some(MarkdownTable {
                        alignments,
                        header,
                        rows,
                        column_shares,
                    }),
                });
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
            table: None,
        });
    }
    blocks
}

fn render_markdown_table(
    key: &SharedString,
    offset: usize,
    table: &MarkdownTable,
    base_style: &TextViewStyle,
    skin: &ResolvedSkin,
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

    div()
        .debug_selector(move || format!("conversation-md-table-{offset}"))
        .w_full()
        .min_w_0()
        .h_auto()
        .flex()
        .flex_col()
        .border_1()
        .border_color(rgba(colors.border))
        .rounded(px(colors.radius_sm))
        .overflow_hidden()
        .children(rendered_rows)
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
                        window,
                        cx,
                    ));
            }
            let rich = TextView::markdown(
                SharedString::from(format!("{key}:block:{}", block.offset)),
                block.text.clone(),
                window,
                cx,
            )
            .style(style.clone())
            .selectable(true)
            .min_w_0()
            .w_full()
            .h_auto();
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
        let table = blocks[7].table.as_ref().expect("parsed markdown table");
        assert_eq!(table.header, vec![SharedString::from("A"), SharedString::from("B")]);
        assert_eq!(table.rows, vec![vec![SharedString::from("1"), SharedString::from("2")]]);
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
}
