//! Native text editing shared by the single-line inputs and instruction files.
//! GPUI's EntityInputHandler supplies platform text composition and selection.
use gpui::{prelude::*, *};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

use crate::terminal_input::read_clipboard_text;

pub fn trim_name(value: &str) -> &str {
    value.trim_matches(|c: char| c.is_whitespace() && c != '\u{0085}' || c == '\u{feff}')
}

pub enum RenameInputEvent {
    Changed,
    Confirm,
    Cancel,
}

struct EditState {
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

const EDITOR_LINE_HEIGHT: Pixels = px(20.8);
const COMPOSER_BOTTOM_PADDING: Pixels = px(8.);
pub const INSTRUCTIONS_MAX_BYTES: usize = 2 * 1024 * 1024;

struct DocumentLayout {
    lines: Vec<WrappedLine>,
    height: Pixels,
    line_height: Pixels,
}

impl DocumentLayout {
    fn position(&self, index: usize) -> Point<Pixels> {
        let mut offset = 0;
        let mut y = px(0.);
        for line in &self.lines {
            if index <= offset + line.len() {
                return line
                    .position_for_index(index - offset, self.line_height)
                    .unwrap_or_default()
                    + point(px(0.), y);
            }
            offset += line.len() + 1;
            y += line.size(self.line_height).height;
        }
        point(px(0.), y)
    }

    fn index(&self, position: Point<Pixels>, len: usize) -> usize {
        let mut offset = 0;
        let mut y = px(0.);
        for line in &self.lines {
            let height = line.size(self.line_height).height;
            if position.y < y + height {
                let index = line
                    .closest_index_for_position(
                        point(position.x, (position.y - y).max(px(0.))),
                        self.line_height,
                    )
                    .unwrap_or_else(|index| index);
                return (offset + index).min(len);
            }
            offset += line.len() + 1;
            y += height;
        }
        len
    }
}

struct DocumentEditor {
    layout: Option<DocumentLayout>,
    scroll: Pixels,
    follow_cursor: bool,
    read_only: bool,
    padding: Pixels,
    font_size: Pixels,
    line_height: Pixels,
    scroll_parent_at_edge: bool,
    composer_cursor: Option<Rgba>,
}

pub struct RenameInput {
    pub focus: FocusHandle,
    pub text: String,
    pub placeholder: String,
    pub search_style: bool,
    /// Optional paint overrides used by themed settings fields. `None` keeps
    /// the frozen default colors for every other caller.
    pub text_color: Option<Rgba>,
    pub placeholder_color: Option<Rgba>,
    dialog_dark: Option<bool>,
    popover_skin: Option<crate::skin_engine::PopoverInputStyles>,
    session_loader_search_style: bool,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    before_composition: Option<EditState>,
    undo: Vec<EditState>,
    redo: Vec<EditState>,
    typing: bool,
    layout: Option<ShapedLine>,
    bounds: Option<Bounds<Pixels>>,
    scroll: Pixels,
    selecting: bool,
    document: Option<DocumentEditor>,
}
impl EventEmitter<RenameInputEvent> for RenameInput {}
impl RenameInput {
    pub fn new(text: String, cx: &mut Context<Self>) -> Self {
        let end = text.len();
        Self {
            focus: cx.focus_handle().tab_stop(true),
            text,
            placeholder: "输入标签页名称".into(),
            search_style: false,
            text_color: None,
            placeholder_color: None,
            dialog_dark: None,
            popover_skin: None,
            session_loader_search_style: false,
            selection: end..end,
            reversed: false,
            marked: None,
            before_composition: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            layout: None,
            bounds: None,
            scroll: px(0.),
            selecting: false,
            document: None,
        }
    }

    pub fn set_dialog_theme(&mut self, dark: bool) {
        self.popover_skin = None;
        self.dialog_dark = Some(dark);
        self.text_color = Some(if dark {
            rgb(0xe8e8e8)
        } else {
            rgba(0x000000d9)
        });
        self.placeholder_color = Some(if dark {
            rgba(0xffffff66)
        } else {
            rgba(0x00000066)
        });
    }

    pub fn set_dialog_skin(&mut self, skin: &crate::skin_engine::ResolvedSkin) {
        self.set_dialog_theme(skin.popover_is_dark());
        self.set_popover_skin(skin);
    }

    pub fn set_popover_skin(&mut self, skin: &crate::skin_engine::ResolvedSkin) {
        self.popover_skin = skin.is_custom.then(|| skin.popover_input());
        if let Some(colors) = self.popover_skin {
            self.text_color = Some(rgba(colors.text));
            self.placeholder_color = Some(rgba(colors.placeholder));
        }
    }

    pub fn instructions(text: String, focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        let mut input = Self::new(text, cx);
        input.focus = focus;
        input.placeholder.clear();
        input.selection = 0..0;
        input.document = Some(DocumentEditor {
            layout: None,
            scroll: px(0.),
            follow_cursor: true,
            read_only: false,
            padding: px(18.),
            font_size: px(13.),
            line_height: EDITOR_LINE_HEIGHT,
            scroll_parent_at_edge: false,
            composer_cursor: None,
        });
        input
    }

    #[cfg(debug_assertions)]
    pub fn document_viewport(&self) -> Option<(Bounds<Pixels>, Pixels, Pixels)> {
        let bounds = self.bounds?;
        let document = self.document.as_ref()?;
        let height = document.layout.as_ref()?.height;
        Some((
            bounds,
            document.scroll,
            (height - bounds.size.height).max(px(0.)),
        ))
    }

    pub fn set_composer_skin(&mut self, skin: &crate::skin_engine::ResolvedSkin) {
        self.set_popover_skin(skin);
        if let Some(document) = &mut self.document {
            document.composer_cursor = Some(if skin.settings_is_dark() {
                rgb(0x7aaaff)
            } else {
                rgb(0x4176e6)
            });
        }
    }

    pub fn set_inline_document_layout(&mut self, padding: Pixels) {
        if let Some(document) = &mut self.document {
            document.padding = padding;
            document.scroll_parent_at_edge = true;
        }
    }

    /// The conversation composer opts into the reference's 14/24 rhythm while
    /// every other document input keeps the frozen 13/20.8 defaults.
    pub fn set_document_typography(&mut self, font_size: Pixels, line_height: Pixels) {
        if let Some(document) = &mut self.document {
            document.font_size = font_size;
            document.line_height = line_height;
        }
    }

    pub fn set_document_read_only(&mut self, read_only: bool, cx: &mut Context<Self>) {
        if let Some(document) = &mut self.document {
            document.read_only = read_only;
            cx.notify();
        }
    }

    fn document_read_only(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(|document| document.read_only)
    }

    fn follow_document_cursor(&mut self) {
        if let Some(document) = &mut self.document {
            document.follow_cursor = true;
        }
    }

    pub fn session_loader_search(placeholder: &str, cx: &mut Context<Self>) -> Self {
        let mut input = Self::new(String::new(), cx);
        input.placeholder = placeholder.into();
        input.search_style = true;
        input.session_loader_search_style = true;
        input
    }
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.replace(0..self.text.len(), "", false, cx);
    }

    pub fn clear_sensitive(&mut self, cx: &mut Context<Self>) {
        self.clear(cx);
        self.before_composition = None;
        self.undo.clear();
        self.redo.clear();
    }

    pub fn composing(&self) -> bool {
        self.marked.is_some()
    }
    fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }
    fn to_byte(text: &str, utf16: usize) -> usize {
        let mut units = 0;
        for (offset, ch) in text.char_indices() {
            if units >= utf16 {
                return offset;
            }
            units += ch.len_utf16();
        }
        text.len()
    }
    fn to_utf16(&self, offset: usize) -> usize {
        self.text[..self.text.floor_char_boundary(offset)]
            .encode_utf16()
            .count()
    }
    fn bytes(&self, r: Range<usize>) -> Range<usize> {
        Self::to_byte(&self.text, r.start)..Self::to_byte(&self.text, r.end)
    }

    fn edit_state(&self) -> EditState {
        EditState {
            text: self.text.clone(),
            selection: self.selection.clone(),
            reversed: self.reversed,
        }
    }

    fn restore_edit_state(&mut self, state: EditState, cx: &mut Context<Self>) {
        self.text = state.text;
        self.selection = state.selection;
        self.reversed = state.reversed;
        self.marked = None;
        self.follow_document_cursor();
        cx.emit(RenameInputEvent::Changed);
        cx.notify();
    }

    fn restore_history(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.document_read_only() {
            return;
        }
        self.typing = false;
        let state = if redo {
            self.redo.pop()
        } else {
            self.undo.pop()
        };
        if let Some(state) = state {
            let current = self.edit_state();
            if redo {
                self.undo.push(current);
            } else {
                self.redo.push(current);
            }
            self.restore_edit_state(state, cx);
        }
    }

    fn replace(&mut self, range: Range<usize>, text: &str, typing: bool, cx: &mut Context<Self>) {
        if self.document_read_only() {
            return;
        }
        let insert: String = if self.document.is_some() {
            let available = INSTRUCTIONS_MAX_BYTES.saturating_sub(self.text.len() - range.len());
            let mut end = text.len().min(available);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text[..end].to_owned()
        } else {
            let remaining = (if self.search_style {
                usize::MAX
            } else {
                20usize
            })
            .saturating_sub(
                self.text[..range.start].encode_utf16().count()
                    + self.text[range.end..].encode_utf16().count(),
            );
            let mut units = 0;
            text.chars()
                .filter(|c| *c != '\n' && *c != '\r')
                .take_while(|c| {
                    units += c.len_utf16();
                    units <= remaining
                })
                .collect()
        };
        let composition = self.before_composition.take();
        let typing = typing
            && composition.is_none()
            && !text.is_empty()
            && text.graphemes(true).nth(1).is_none();
        let previous = composition.unwrap_or_else(|| self.edit_state());
        self.text.replace_range(range.clone(), &insert);
        let end = range.start + insert.len();
        self.selection = end..end;
        self.reversed = false;
        self.marked = None;
        if self.text != previous.text {
            if !(typing && self.typing) {
                self.undo.push(previous);
            }
            self.redo.clear();
            self.typing = typing;
        } else if !typing {
            self.typing = false;
        }
        self.follow_document_cursor();
        cx.emit(RenameInputEvent::Changed);
        cx.notify();
    }

    fn move_to(&mut self, offset: usize, extend: bool, cx: &mut Context<Self>) {
        self.typing = false;
        let anchor = if self.reversed {
            self.selection.end
        } else {
            self.selection.start
        };
        if extend {
            self.reversed = offset < anchor;
            self.selection = offset.min(anchor)..offset.max(anchor);
        } else {
            self.reversed = false;
            self.selection = offset..offset;
        }
        self.follow_document_cursor();
        cx.notify();
    }
    fn previous(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .rev()
            .find_map(|(i, _)| (i < offset).then_some(i))
            .unwrap_or(0)
    }
    fn next(&self, offset: usize) -> usize {
        self.text
            .grapheme_indices(true)
            .find_map(|(i, _)| (i > offset).then_some(i))
            .unwrap_or(self.text.len())
    }

    fn previous_word(&self, offset: usize) -> usize {
        self.text
            .unicode_word_indices()
            .take_while(|(i, _)| *i < offset)
            .last()
            .map_or(0, |(i, _)| i)
    }

    fn next_word(&self, offset: usize, from_start: bool) -> usize {
        self.text
            .unicode_word_indices()
            .map(|(i, word)| if from_start { i } else { i + word.len() })
            .find(|i| *i > offset)
            .unwrap_or(self.text.len())
    }
    fn hit(&self, position: Point<Pixels>) -> usize {
        let index = if let Some(document) = &self.document {
            self.bounds
                .zip(document.layout.as_ref())
                .map_or(0, |(bounds, layout)| {
                    layout.index(
                        position - bounds.origin + point(px(0.), document.scroll),
                        self.text.len(),
                    )
                })
        } else {
            self.bounds
                .zip(self.layout.as_ref())
                .map_or(0, |(bounds, layout)| {
                    layout.closest_index_for_x(position.x - bounds.left() + self.scroll)
                })
        };
        self.text.floor_char_boundary(index)
    }
    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let key = &e.keystroke.key;
        let m = &e.keystroke.modifiers;
        let shortcut = if cfg!(target_os = "macos") {
            m.platform
        } else {
            m.control
        };
        let word = if cfg!(target_os = "macos") {
            m.alt
        } else {
            m.control
        };
        let line = cfg!(target_os = "macos") && m.platform;
        if self.marked.is_some() && !matches!(key.as_str(), "escape") {
            return;
        }
        match key.as_str() {
            "escape" => cx.emit(RenameInputEvent::Cancel),
            "enter" if self.document.is_some() && !shortcut => {
                let newline = if self.text.contains("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                };
                self.replace(self.selection.clone(), newline, false, cx);
            }
            "enter" => cx.emit(RenameInputEvent::Confirm),
            "up" | "down" | "pageup" | "pagedown" if self.document.is_some() => {
                let line_height = self
                    .document
                    .as_ref()
                    .map_or(EDITOR_LINE_HEIGHT, |document| document.line_height);
                if let Some(layout) = self
                    .document
                    .as_ref()
                    .and_then(|document| document.layout.as_ref())
                {
                    let page = self.bounds.map_or(line_height, |bounds| {
                        bounds.size.height - line_height
                    });
                    let delta = match key.as_str() {
                        "up" => -line_height,
                        "down" => line_height,
                        "pageup" => -page,
                        _ => page,
                    };
                    let position = layout.position(self.cursor())
                        + point(px(0.), delta + line_height / 2.);
                    let offset = if shortcut && key == "up" {
                        0
                    } else if shortcut && key == "down" {
                        self.text.len()
                    } else {
                        layout.index(position, self.text.len())
                    };
                    self.move_to(offset, m.shift, cx);
                }
            }
            "z" if shortcut => self.restore_history(m.shift, cx),
            "y" if !cfg!(target_os = "macos") && shortcut => self.restore_history(true, cx),
            "a" if shortcut => {
                self.typing = false;
                self.selection = 0..self.text.len();
                self.reversed = false;
            }
            "c" | "x" if shortcut => {
                if !self.selection.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(
                        self.text[self.selection.clone()].to_owned(),
                    ));
                }
                if key == "x" {
                    self.replace(self.selection.clone(), "", false, cx);
                }
            }
            "v" if shortcut => {
                self.typing = false;
                if let Some(text) = read_clipboard_text(cx) {
                    self.replace(self.selection.clone(), &text, false, cx);
                }
            }
            "left" | "right" | "home" | "end" => {
                let end = key == "right" || key == "end";
                let cursor = self.cursor();
                let offset = if key == "home" || key == "end" || line {
                    if self.document.is_some()
                        && !m.control
                        && !(m.platform && matches!(key.as_str(), "home" | "end"))
                    {
                        if end {
                            self.line_end(cursor)
                        } else {
                            self.line_start(cursor)
                        }
                    } else if end {
                        self.text.len()
                    } else {
                        0
                    }
                } else if !m.shift && !self.selection.is_empty() {
                    if end {
                        self.selection.end
                    } else {
                        self.selection.start
                    }
                } else if word && end {
                    self.next_word(cursor, cfg!(target_os = "windows"))
                } else if word {
                    self.previous_word(cursor)
                } else if end {
                    self.next(cursor)
                } else {
                    self.previous(cursor)
                };
                self.move_to(offset, m.shift, cx);
            }
            "backspace" | "delete" => {
                let mut range = self.selection.clone();
                if range.is_empty() {
                    let cursor = self.cursor();
                    if key == "backspace" {
                        range.start = if line {
                            if self.document.is_some() {
                                self.line_start(cursor)
                            } else {
                                0
                            }
                        } else if word {
                            self.previous_word(cursor)
                        } else {
                            self.previous(cursor)
                        };
                    } else {
                        range.end = if line {
                            if self.document.is_some() {
                                self.line_end(cursor)
                            } else {
                                self.text.len()
                            }
                        } else if word {
                            self.next_word(cursor, false)
                        } else {
                            self.next(cursor)
                        };
                    }
                    self.selection = range.clone();
                }
                self.replace(range, "", false, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }
    fn line_start(&self, index: usize) -> usize {
        self.text[..index]
            .rfind('\n')
            .map_or(0, |position| position + 1)
    }

    fn line_end(&self, index: usize) -> usize {
        self.text[index..]
            .find('\n')
            .map_or(self.text.len(), |position| {
                let end = index + position;
                if end > index && self.text.as_bytes()[end - 1] == b'\r' {
                    end - 1
                } else {
                    end
                }
            })
    }

    fn paint_document(
        &mut self,
        entity: Entity<Self>,
        bounds: Bounds<Pixels>,
        color: Rgba,
        runs: &[TextRun],
        window: &mut Window,
        cx: &mut App,
    ) {
        let cursor = self.cursor();
        let text = SharedString::from(self.text.clone());
        let (font_size, line_height) = self
            .document
            .as_ref()
            .map_or((px(13.), EDITOR_LINE_HEIGHT), |document| {
                (document.font_size, document.line_height)
            });
        let Ok(lines) = window.text_system().shape_text(
            text,
            font_size,
            runs,
            Some(bounds.size.width.max(px(1.))),
            None,
        ) else {
            return;
        };
        let height = lines.iter().fold(px(0.), |height, line| {
            height + line.size(line_height).height
        });
        let layout = DocumentLayout {
            lines: lines.into_vec(),
            height,
            line_height,
        };
        let cursor = layout.position(cursor);
        let document = self.document.as_mut().unwrap();
        if document.follow_cursor
            || (document.composer_cursor.is_some()
                && self
                    .bounds
                    .is_none_or(|previous| previous.size != bounds.size))
        {
            if cursor.y < document.scroll {
                document.scroll = cursor.y;
            } else if cursor.y + line_height > document.scroll + bounds.size.height {
                document.scroll = cursor.y + line_height - bounds.size.height;
            }
            document.follow_cursor = false;
        }
        document.scroll = document
            .scroll
            .clamp(px(0.), (height - bounds.size.height).max(px(0.)));
        let origin = bounds.origin - point(px(0.), document.scroll);
        let start = layout.position(self.selection.start);
        let end = layout.position(self.selection.end);
        window.handle_input(&self.focus, ElementInputHandler::new(bounds, entity), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if !self.selection.is_empty() {
                let mut y = start.y.max(document.scroll - line_height);
                y = (y / line_height).floor() * line_height;
                while y <= end.y && origin.y + y < bounds.bottom() {
                    let x = if y == start.y { start.x } else { px(0.) };
                    let right = if y == end.y { end.x } else { bounds.size.width };
                    window.paint_quad(fill(
                        Bounds::new(
                            origin + point(x, y),
                            size((right - x).max(px(0.)), line_height),
                        ),
                        rgba(
                            self.popover_skin
                                .map_or(0x347fd64d, |colors| colors.selection),
                        ),
                    ));
                    y += line_height;
                }
            }
            let mut y = origin.y;
            for line in &layout.lines {
                let height = line.size(line_height).height;
                if y >= bounds.bottom() {
                    break;
                }
                if y + height > bounds.top() {
                    let _ = line.paint(
                        point(origin.x, y),
                        line_height,
                        TextAlign::Left,
                        None,
                        window,
                        cx,
                    );
                }
                y += height;
            }
            if self.selection.is_empty() && self.focus.is_focused(window) {
                window.paint_quad(fill(
                    Bounds::new(
                        origin + cursor + point(px(0.), px(2.)),
                        size(px(1.), line_height - px(4.)),
                    ),
                    document.composer_cursor.unwrap_or_else(|| {
                        self.popover_skin
                            .map_or(color, |colors| rgba(colors.cursor))
                    }),
                ));
            }
        });
        document.layout = Some(layout);
        self.bounds = Some(bounds);
    }

    fn paint(
        &mut self,
        entity: Entity<Self>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let display: SharedString = if self.text.is_empty() {
            self.placeholder.clone().into()
        } else {
            self.text.clone().into()
        };
        let default_color = rgba(if self.session_loader_search_style {
            if self.text.is_empty() {
                0x858e9bff
            } else {
                0xe7eaf0ff
            }
        } else if self.text.is_empty() {
            if self.search_style {
                0x747474ff
            } else {
                0x00000066
            }
        } else if self.search_style {
            0x2f3547ff
        } else {
            0x000000d9
        });
        let color = if self.document.is_some() {
            window.text_style().color.into()
        } else if self.text.is_empty() {
            self.placeholder_color.unwrap_or(default_color)
        } else {
            self.text_color.unwrap_or(default_color)
        };
        let mut run = TextRun {
            len: display.len(),
            font: window.text_style().font(),
            color: color.into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked) = &self.marked {
            let before = TextRun {
                len: marked.start,
                ..run.clone()
            };
            let after = TextRun {
                len: display.len() - marked.end,
                ..run.clone()
            };
            run.len = marked.len();
            run.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            });
            vec![before, run, after]
                .into_iter()
                .filter(|r| r.len > 0)
                .collect::<Vec<_>>()
        } else {
            vec![run]
        };
        if self.document.is_some() {
            self.paint_document(entity, bounds, color, &runs, window, cx);
            return;
        }
        let line = window.text_system().shape_line(
            display,
            px(if self.session_loader_search_style {
                11.
            } else if self.search_style {
                12.
            } else {
                14.
            }),
            &runs,
            None,
        );
        let cursor = line.x_for_index(self.cursor());
        self.scroll = self
            .scroll
            .min((line.x_for_index(self.text.len()) - bounds.size.width + px(1.)).max(px(0.)));
        if cursor - self.scroll > bounds.size.width - px(1.) {
            self.scroll = (cursor - bounds.size.width + px(1.)).max(px(0.));
        }
        if cursor < self.scroll {
            self.scroll = cursor;
        }
        if self.text.is_empty() {
            self.scroll = px(0.);
        }
        let origin = point(bounds.left() - self.scroll, bounds.top());
        window.handle_input(&self.focus, ElementInputHandler::new(bounds, entity), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if !self.selection.is_empty() {
                window.paint_quad(fill(
                    Bounds::from_corners(
                        point(
                            origin.x + line.x_for_index(self.selection.start),
                            bounds.top(),
                        ),
                        point(
                            origin.x + line.x_for_index(self.selection.end),
                            bounds.bottom(),
                        ),
                    ),
                    rgba(
                        self.popover_skin
                            .map_or(0x347fd64d, |colors| colors.selection),
                    ),
                ));
            }
            let _ = line.paint(origin, bounds.size.height, window, cx);
            if self.selection.is_empty() && self.focus.is_focused(window) {
                window.paint_quad(fill(
                    Bounds::new(
                        point(origin.x + cursor, bounds.top() + px(2.)),
                        size(px(1.), bounds.size.height - px(4.)),
                    ),
                    self.popover_skin
                        .map(|colors| rgba(colors.cursor))
                        .or(self.text_color)
                        .unwrap_or_else(|| {
                            rgba(if self.session_loader_search_style {
                                0xe7eaf0ff
                            } else {
                                0x000000d9
                            })
                        }),
                ));
            }
        });
        self.bounds = Some(bounds);
        self.layout = Some(line);
    }
}
impl EntityInputHandler for RenameInput {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let mut range = self.bytes(range);
        range.end = range.end.max(range.start);
        *actual = Some(self.to_utf16(range.start)..self.to_utf16(range.end));
        Some(self.text[range].to_owned())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.to_utf16(self.selection.start)..self.to_utf16(self.selection.end),
            reversed: self.reversed,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked
            .as_ref()
            .map(|r| self.to_utf16(r.start)..self.to_utf16(r.end))
    }
    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(range) = self.marked.clone() {
            // Windows sends this when clearing preedit; AppKit can use it to accept preedit.
            if cfg!(target_os = "windows") {
                if let Some(previous) = self.before_composition.take() {
                    self.restore_edit_state(previous, cx);
                }
            } else {
                let text = self.text[range].to_owned();
                self.replace_text_in_range(None, &text, window, cx);
            }
        }
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let typing = range.is_none();
        let range = range
            .map(|r| self.bytes(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        self.replace(range, text, typing, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.document_read_only() {
            return;
        }
        if text.is_empty() {
            if let Some(previous) = self.before_composition.take() {
                self.restore_edit_state(previous, cx);
            }
            return;
        }
        if self.before_composition.is_none() {
            self.before_composition = Some(self.edit_state());
            self.typing = false;
        }
        let range = range
            .map(|r| self.bytes(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        if self.document.is_some()
            && self.text.len() - range.len() + text.len() > INSTRUCTIONS_MAX_BYTES
        {
            return;
        }
        self.text.replace_range(range.clone(), text);
        self.follow_document_cursor();
        self.marked = Some(range.start..range.start + text.len());
        self.selection = selected
            .map(|r| {
                range.start + Self::to_byte(text, r.start)..range.start + Self::to_byte(text, r.end)
            })
            .unwrap_or(range.start + text.len()..range.start + text.len());
        self.reversed = false;
        cx.emit(RenameInputEvent::Changed);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.bytes(range);
        let b = self.bounds?;
        if let Some(document) = &self.document {
            let layout = document.layout.as_ref()?;
            let origin = b.origin - point(px(0.), document.scroll);
            let start = layout.position(range.start);
            let end = layout.position(range.end);
            return Some(Bounds::new(
                origin + start,
                size(
                    if end.y == start.y {
                        (end.x - start.x).max(px(1.))
                    } else {
                        px(1.)
                    },
                    document.line_height,
                ),
            ));
        }
        let l = self.layout.as_ref()?;
        Some(Bounds::from_corners(
            point(b.left() + l.x_for_index(range.start) - self.scroll, b.top()),
            point(
                b.left() + l.x_for_index(range.end) - self.scroll,
                b.bottom(),
            ),
        ))
    }
    fn character_index_for_point(
        &mut self,
        p: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.to_utf16(self.hit(p)))
    }
}
impl RenameInput {
    fn input_frame(&self, focused: bool, document: bool) -> Div {
        let mut frame = match (self.dialog_dark, self.popover_skin) {
            (Some(dark), None) => crate::tab_dialog_style::rename_input_wrap(focused, dark),
            _ => div(),
        };
        if !document && !self.search_style && self.dialog_dark.is_none() {
            frame = frame.pl(px(14.)).pr(px(50.));
            if let Some(colors) = self.popover_skin {
                frame = frame
                    .border_1()
                    .border_color(rgba(if focused {
                        colors.cursor
                    } else {
                        colors.border
                    }))
                    .bg(rgba(colors.background));
            } else {
                frame = frame.bg(rgba(0x0000000a));
            }
        }
        frame.when(
            document
                && focused
                && self.popover_skin.is_none()
                && self
                    .document
                    .as_ref()
                    .is_some_and(|editor| editor.composer_cursor.is_none()),
            |el| el.border_1().border_color(rgba(0x58a6ff6b)),
        )
    }
}

/// Measure with GPUI's wrapped text layout and paint with the native editor,
/// so the composer takes its intrinsic height before the first frame is drawn.
struct ComposerDocument(Entity<RenameInput>);

impl IntoElement for ComposerDocument {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for ComposerDocument {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let editor = self.0.read(cx);
        let document = editor.document.as_ref().unwrap();
        let (font_size, line_height) = (document.font_size, document.line_height);
        let max_height = px(crate::conversation_style::COMPOSER_TEXT_MAX_HEIGHT)
            - document.padding
            - COMPOSER_BOTTOM_PADDING;
        let text = SharedString::from(editor.text.clone());
        let run = window.text_style().to_run(text.len());
        let mut style = Style::default();
        style.min_size.height = px(0.).into();
        let id = window.request_measured_layout(style, move |known, available, window, _| {
            let width = known.width.or(match available.width {
                AvailableSpace::Definite(width) => Some(width.max(px(1.))),
                _ => None,
            });
            // Only one line is required when the composer shares a short
            // window with a pending request. Keep the button and hint rows intrinsic.
            if matches!(available.height, AvailableSpace::MinContent) {
                return size(width.unwrap_or_default(), line_height);
            }
            let lines = window.text_system().shape_text(
                text.clone(),
                font_size,
                std::slice::from_ref(&run),
                width,
                None,
            );
            let mut measured = size(px(0.), px(0.));
            if let Ok(lines) = lines {
                for line in lines {
                    let size = line.size(line_height);
                    measured.width = measured.width.max(size.width);
                    measured.height += size.height;
                }
            }
            measured.height = measured.height.clamp(line_height, max_height);
            measured
        });
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.update(cx, |editor, cx| {
            editor.paint(self.0.clone(), bounds, window, cx)
        });
    }
}

impl Render for RenameInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let document_padding = self.document.as_ref().map(|document| document.padding);
        let document = document_padding.is_some();
        let composer = self
            .document
            .as_ref()
            .is_some_and(|doc| doc.composer_cursor.is_some());
        let focused = self.focus.is_focused(window);
        self.input_frame(focused, document)
            .id(if document {
                "instructions-native-input"
            } else {
                "rename-native-input"
            })
            .track_focus(&self.focus)
            .when(!document, |el| {
                el.h(px(if self.search_style { 28. } else { 32. }))
            })
            .when_some(document_padding, |el, padding| {
                el.min_h_0()
                    .p(padding)
                    .overflow_hidden()
                    .when(!composer, |frame| frame.flex_1())
                    .when(composer, |frame| {
                        frame.flex().flex_col().pb(COMPOSER_BOTTOM_PADDING)
                    })
            })
            .w_full()
            .relative()
            .rounded(px(8.))
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key))
            .when(document, |el| {
                el.on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                    if let Some(document) = &mut this.document {
                        let delta = event.delta.pixel_delta(document.line_height);
                        let height = document
                            .layout
                            .as_ref()
                            .map_or(px(0.), |layout| layout.height);
                        let viewport = this.bounds.map_or(px(0.), |bounds| bounds.size.height);
                        let scroll = (document.scroll - delta.y)
                            .clamp(px(0.), (height - viewport).max(px(0.)));
                        if document.scroll_parent_at_edge && document.scroll == scroll {
                            return;
                        }
                        document.scroll = scroll;
                        document.follow_cursor = false;
                        cx.stop_propagation();
                        cx.notify();
                    }
                }))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus);
                    this.selecting = true;
                    this.typing = false;
                    let offset = this.hit(e.position);
                    if e.click_count >= 3 {
                        this.selection = 0..this.text.len();
                        this.reversed = false;
                    } else if e.click_count == 2 {
                        let word = this
                            .text
                            .unicode_word_indices()
                            .find(|(i, w)| *i <= offset && offset <= *i + w.len())
                            .map(|(i, w)| i..i + w.len());
                        this.selection = word.unwrap_or(offset..offset);
                        this.reversed = false;
                    } else {
                        this.move_to(offset, e.modifiers.shift, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                if this.selecting {
                    this.move_to(this.hit(e.position), true, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .when(composer, |frame| {
                frame.child(ComposerDocument(entity.clone()))
            })
            .when(!composer, |frame| {
                frame.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, cx| {
                            entity.update(cx, |this, cx| {
                                this.paint(entity.clone(), bounds, window, cx)
                            });
                        },
                    )
                    .w_full()
                    .when(document, |el| el.size_full())
                    .when(!document, |el| {
                        el.h(px(20.))
                            .mt(px(if self.search_style { 4. } else { 6. }))
                    }),
                )
            })
            .when(
                !document
                    && !self.search_style
                    && (self.dialog_dark.is_none() || self.popover_skin.is_none()),
                |el| {
                    el.child(
                        crate::tab_dialog_style::rename_counter(
                            self.text.encode_utf16().count(),
                            self.dialog_dark.unwrap_or(true),
                        )
                        .when_some(self.popover_skin, |counter, colors| {
                            counter.text_color(rgba(colors.placeholder))
                        }),
                    )
                },
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skin_engine::test_warm_popover_skin;
    use matou_native_core::skin_pack::contrast_ratio;

    #[::core::prelude::v1::test]
    fn ime_unmark_restores_windows_selection_and_accepts_appkit_preedit() {
        let mut app = TestAppContext::single();
        let handle = app.add_window(|_, cx| RenameInput::new("a中Z".into(), cx));
        handle
            .update(&mut app, |input, window, cx| {
                input.move_to(4, false, cx);
                input.move_to(1, true, cx);
                input.replace_and_mark_text_in_range(None, "🙂", Some(2..2), window, cx);
                input.unmark_text(window, cx);

                let selection = input.selected_text_range(false, window, cx).unwrap();
                if cfg!(target_os = "windows") {
                    assert_eq!(input.text, "a中Z");
                    assert_eq!(selection.range, 1..2);
                    assert!(selection.reversed);
                    assert_eq!(input.cursor(), 1);
                } else {
                    assert_eq!(input.text, "a🙂Z");
                    assert_eq!(selection.range, 3..3);
                    assert!(!selection.reversed);
                }
                assert_eq!(input.marked, None);
                assert!(input.before_composition.is_none());

                input.replace_text_in_range(Some(0..1), "b", window, cx);
                let text_before = input.text.clone();
                input.replace_and_mark_text_in_range(None, "s", Some(1..1), window, cx);
                if cfg!(target_os = "windows") {
                    input.unmark_text(window, cx);
                } else {
                    input.replace_and_mark_text_in_range(None, "", None, window, cx);
                }
                assert_eq!(input.text, text_before);
                assert_eq!(
                    input.selected_text_range(false, window, cx).unwrap().range,
                    1..1
                );
                assert_eq!(input.marked, None);
                assert!(input.before_composition.is_none());
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn focused_composer_uses_only_the_caret_to_show_focus() {
        let mut cx = TestAppContext::single();
        let editor = cx.new(|cx| RenameInput::instructions(String::new(), cx.focus_handle(), cx));
        editor.update(&mut cx, |editor, _| {
            assert!(
                editor
                    .input_frame(true, true)
                    .style()
                    .border_color
                    .is_some()
            );
            let skin =
                crate::skin_engine::resolve_builtin_skin(crate::theme_tokens::AppTheme::Light, 0);
            editor.set_composer_skin(&skin);
            assert_eq!(editor.input_frame(true, true).style().border_color, None);
            assert_eq!(
                editor.document.as_ref().unwrap().composer_cursor,
                Some(rgb(0x4176e6))
            );
        });
    }

    #[::core::prelude::v1::test]
    fn ime_unmark_after_commit_preserves_committed_text_and_caret() {
        let mut app = TestAppContext::single();
        let handle = app.add_window(|_, cx| RenameInput::new("ab".into(), cx));
        handle
            .update(&mut app, |input, window, cx| {
                input.replace_and_mark_text_in_range(None, "n", Some(1..1), window, cx);
                input.replace_text_in_range(None, "你", window, cx);
                input.unmark_text(window, cx);
                assert_eq!(input.text, "ab你");
                assert_eq!(input.marked, None);
                assert!(input.before_composition.is_none());
                assert_eq!(
                    input.selected_text_range(false, window, cx).unwrap().range,
                    3..3
                );

                if cfg!(target_os = "windows") {
                    input.marked = Some(0..1);
                    input.unmark_text(window, cx);
                    assert_eq!(input.text, "ab你");
                    assert_eq!(input.marked, Some(0..1));
                    assert_eq!(
                        input.selected_text_range(false, window, cx).unwrap().range,
                        3..3
                    );
                }
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn hit_uses_current_character_boundaries_with_stale_layouts() {
        let mut app = TestAppContext::single();
        for multiline in [false, true] {
            let handle = app.add_window(|_, cx| {
                if multiline {
                    RenameInput::instructions("abcd".into(), cx.focus_handle(), cx)
                } else {
                    RenameInput::new("abcd".into(), cx)
                }
            });
            handle
                .update(&mut app, |input, window, cx| {
                    let run = TextRun {
                        len: input.text.len(),
                        font: window.text_style().font(),
                        color: rgb(0).into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    };
                    let bounds = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(30.)));
                    input.bounds = Some(bounds);
                    let x = if let Some(document) = &mut input.document {
                        let lines = window
                            .text_system()
                            .shape_text(input.text.clone().into(), px(13.), &[run], None, None)
                            .unwrap()
                            .into_vec();
                        let layout = DocumentLayout {
                            lines,
                            height: EDITOR_LINE_HEIGHT,
                            line_height: EDITOR_LINE_HEIGHT,
                        };
                        let x = layout.position(3).x;
                        document.layout = Some(layout);
                        document.scroll = px(0.);
                        x
                    } else {
                        let layout = window.text_system().shape_line(
                            input.text.clone().into(),
                            px(13.),
                            &[run],
                            None,
                        );
                        let x = layout.x_for_index(3);
                        input.layout = Some(layout);
                        input.scroll = px(0.);
                        x
                    };

                    let position = bounds.origin + point(x, px(0.));
                    assert_eq!(input.hit(position), 3, "multiline={multiline}");
                    input.replace_text_in_range(Some(0..4), "a🙂c", window, cx);
                    let index = input.hit(position);
                    assert_eq!(index, 1, "multiline={multiline}");
                    input.move_to(index, false, cx);
                    input.replace_text_in_range(None, "x", window, cx);
                    assert_eq!(input.text, "ax🙂c");

                    input.replace_text_in_range(Some(0..usize::MAX), "é", window, cx);
                    assert_eq!(input.hit(position), "é".len(), "multiline={multiline}");
                })
                .unwrap();
        }
    }

    #[::core::prelude::v1::test]
    fn text_queries_handle_invalid_offsets_and_preserve_valid_ranges() {
        let mut app = TestAppContext::single();
        let handle = app.add_window(|_, cx| RenameInput::new("a中🙂".into(), cx));
        handle
            .update(&mut app, |input, window, cx| {
                assert_eq!(input.to_utf16(usize::MAX), 4);
                assert_eq!(input.to_utf16(2), 1);

                let mut actual = None;
                assert_eq!(
                    input
                        .text_for_range(1..4, &mut actual, window, cx)
                        .as_deref(),
                    Some("中🙂")
                );
                assert_eq!(actual, Some(1..4));
                assert_eq!(
                    input
                        .text_for_range(4..1, &mut actual, window, cx)
                        .as_deref(),
                    Some("")
                );
                assert_eq!(actual, Some(4..4));
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn custom_input_draws_chrome_only_when_it_is_standalone() {
        let skin = test_warm_popover_skin();
        let colors = skin.popover_input();
        let cx = TestAppContext::single();
        cx.update(|app| {
            let input = app.new(|cx| RenameInput::new("A branch".into(), cx));
            input.update(app, |input, _| {
                input.set_popover_skin(&skin);
                let mut frame = input.input_frame(false, false);
                assert_eq!(
                    frame.style().background,
                    Some(rgba(colors.background).into())
                );
                assert_eq!(frame.style().border_color, Some(rgba(colors.border).into()));
                assert_eq!(
                    input.input_frame(true, false).style().border_color,
                    Some(rgba(colors.cursor).into())
                );

                input.search_style = true;
                let mut frame = input.input_frame(true, false);
                assert_eq!(frame.style().background, None);
                assert_eq!(frame.style().border_color, None);

                input.search_style = false;
                input.set_dialog_skin(&skin);
                let mut frame = input.input_frame(true, false);
                assert_eq!(frame.style().background, None);
                assert_eq!(frame.style().border_color, None);
                for foreground in [input.text_color, input.placeholder_color] {
                    assert!(contrast_ratio(foreground.unwrap().into(), colors.background) >= 4.5);
                }
            });
        });
    }
}
