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
pub const INSTRUCTIONS_MAX_BYTES: usize = 2 * 1024 * 1024;
const HANDOFF_MAX_CHARS: usize = 1_800;

struct HandoffEditor {
    locale: matou_native_core::sessions::InterfaceLocale,
    expand_focus: FocusHandle,
    expanded: bool,
    rows: usize,
    limited: bool,
}

struct DocumentLayout {
    lines: Vec<WrappedLine>,
    height: Pixels,
}

impl DocumentLayout {
    fn position(&self, index: usize) -> Point<Pixels> {
        let mut offset = 0;
        let mut y = px(0.);
        for line in &self.lines {
            if index <= offset + line.len() {
                return line
                    .position_for_index(index - offset, EDITOR_LINE_HEIGHT)
                    .unwrap_or_default()
                    + point(px(0.), y);
            }
            offset += line.len() + 1;
            y += line.size(EDITOR_LINE_HEIGHT).height;
        }
        point(px(0.), y)
    }

    fn index(&self, position: Point<Pixels>, len: usize) -> usize {
        let mut offset = 0;
        let mut y = px(0.);
        for line in &self.lines {
            let height = line.size(EDITOR_LINE_HEIGHT).height;
            if position.y < y + height {
                let index = line
                    .closest_index_for_position(
                        point(position.x, (position.y - y).max(px(0.))),
                        EDITOR_LINE_HEIGHT,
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

#[derive(Clone, Copy)]
struct MemoryField {
    limit: usize,
    panel: u32,
    muted: u32,
    line: u32,
    accent: u32,
}

struct DocumentEditor {
    layout: Option<DocumentLayout>,
    scroll: Pixels,
    follow_cursor: bool,
    read_only: bool,
    padding: Pixels,
    scroll_parent_at_edge: bool,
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
    max_units: Option<usize>,
    dialog_dark: Option<bool>,
    popover_skin: Option<crate::skin_engine::PopoverInputStyles>,
    session_loader_search_style: bool,
    pub(crate) centered_search: bool,
    memory_field: Option<MemoryField>,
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
    handoff: Option<HandoffEditor>,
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
            max_units: Some(20),
            dialog_dark: None,
            popover_skin: None,
            session_loader_search_style: false,
            centered_search: false,
            memory_field: None,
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
            handoff: None,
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

    pub fn set_max_units(&mut self, max_units: Option<usize>) {
        self.max_units = max_units;
        if self.document.is_none() && !self.search_style {
            let limit = self.max_units.unwrap_or(20);
            let end = Self::to_byte(&self.text, limit);
            if end < self.text.len() {
                self.text.truncate(end);
                self.selection = self.text.len()..self.text.len();
            }
        }
    }

    pub(crate) fn memory_field(&mut self, limit: usize, skin: &crate::skin_engine::ResolvedSkin) {
        let c = skin.palette.workspace;
        self.memory_field = Some(MemoryField {
            limit,
            panel: c.panel,
            muted: c.panel_muted,
            line: c.line,
            accent: c.accent,
        });
        self.text_color = Some(rgba(c.text));
        self.placeholder_color = Some(rgba(c.muted));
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
            scroll_parent_at_edge: false,
        });
        input
    }

    pub fn handoff_supplement(
        locale: matou_native_core::sessions::InterfaceLocale,
        skin: &crate::skin_engine::ResolvedSkin,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let mut input = Self::instructions(String::new(), focus, cx);
        input.set_inline_document_layout(px(9.));
        input.set_dialog_skin(skin);
        input.placeholder = locale
            .text(
                "接下来先做什么？（选填）",
                "What should the next agent do first? (optional)",
            )
            .into();
        input.handoff = Some(HandoffEditor {
            locale,
            expand_focus: cx.focus_handle().tab_stop(true),
            expanded: false,
            rows: 2,
            limited: false,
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

    pub fn set_inline_document_layout(&mut self, padding: Pixels) {
        if let Some(document) = &mut self.document {
            document.padding = padding;
            document.scroll_parent_at_edge = true;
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
    #[cfg(test)]
    pub(crate) fn text_bounds(&self) -> Option<Bounds<Pixels>> {
        self.bounds
    }
    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.selection = 0..self.text.len();
        self.reversed = false;
        cx.notify();
    }

    pub fn set_model_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.text = text;
        self.selection = self.text.len()..self.text.len();
        self.marked = None;
        self.before_composition = None;
        cx.notify();
    }

    pub(crate) fn replace_document(&mut self, text: &str, cx: &mut Context<Self>) {
        self.replace(0..self.text.len(), text, false, cx);
        self.move_to(0, false, cx);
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
        let insert: String = if let Some(MemoryField { limit, .. }) = self.memory_field {
            let mut left = limit.saturating_sub(
                self.text[..range.start].encode_utf16().count()
                    + self.text[range.end..].encode_utf16().count(),
            );
            let text = text.replace("\r\n", "\n").replace('\r', "\n");
            text.graphemes(true)
                .filter(|g| self.document.is_some() || *g != "\n")
                .take_while(|g| {
                    let n = g.encode_utf16().count();
                    if n > left {
                        return false;
                    }
                    left -= n;
                    true
                })
                .collect()
        } else if let Some(handoff) = &mut self.handoff {
            let remaining = HANDOFF_MAX_CHARS.saturating_sub(
                self.text[..range.start].chars().count() + self.text[range.end..].chars().count(),
            );
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            let normalized: String = normalized
                .chars()
                .filter(|ch| !ch.is_control() || *ch == '\n')
                .collect();
            handoff.limited = normalized.chars().count() > remaining;
            normalized.chars().take(remaining).collect()
        } else if self.document.is_some() {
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
                self.max_units.unwrap_or(20)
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
                if let Some(layout) = self
                    .document
                    .as_ref()
                    .and_then(|document| document.layout.as_ref())
                {
                    let page = self.bounds.map_or(EDITOR_LINE_HEIGHT, |bounds| {
                        bounds.size.height - EDITOR_LINE_HEIGHT
                    });
                    let delta = match key.as_str() {
                        "up" => -EDITOR_LINE_HEIGHT,
                        "down" => EDITOR_LINE_HEIGHT,
                        "pageup" => -page,
                        _ => page,
                    };
                    let position = layout.position(self.cursor())
                        + point(px(0.), delta + EDITOR_LINE_HEIGHT / 2.);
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
                let text = if self.handoff.is_some() || self.memory_field.is_some() {
                    cx.read_from_clipboard().and_then(|item| item.text())
                } else {
                    read_clipboard_text(cx)
                };
                if let Some(text) = text {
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
        let show_placeholder = (self.handoff.is_some() || self.memory_field.is_some()) && self.text.is_empty();
        let text = SharedString::from(if show_placeholder {
            self.placeholder.clone()
        } else {
            self.text.clone()
        });
        let Ok(lines) = window.text_system().shape_text(
            text,
            px(13.),
            runs,
            Some(bounds.size.width.max(px(1.))),
            None,
        ) else {
            return;
        };
        let height = lines.iter().fold(px(0.), |height, line| {
            height + line.size(EDITOR_LINE_HEIGHT).height
        });
        if let Some(handoff) = &mut self.handoff {
            let rows = if show_placeholder {
                2
            } else {
                ((height / EDITOR_LINE_HEIGHT).round() as usize).clamp(2, 6)
            };
            if handoff.rows != rows {
                handoff.rows = rows;
                cx.notify(entity.entity_id());
            }
        }
        let layout = DocumentLayout {
            lines: lines.into_vec(),
            height,
        };
        let cursor = layout.position(cursor);
        let document = self.document.as_mut().unwrap();
        if document.follow_cursor {
            if cursor.y < document.scroll {
                document.scroll = cursor.y;
            } else if cursor.y + EDITOR_LINE_HEIGHT > document.scroll + bounds.size.height {
                document.scroll = cursor.y + EDITOR_LINE_HEIGHT - bounds.size.height;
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
                let mut y = start.y.max(document.scroll - EDITOR_LINE_HEIGHT);
                y = (y / EDITOR_LINE_HEIGHT).floor() * EDITOR_LINE_HEIGHT;
                while y <= end.y && origin.y + y < bounds.bottom() {
                    let x = if y == start.y { start.x } else { px(0.) };
                    let right = if y == end.y { end.x } else { bounds.size.width };
                    window.paint_quad(fill(
                        Bounds::new(
                            origin + point(x, y),
                            size((right - x).max(px(0.)), EDITOR_LINE_HEIGHT),
                        ),
                        rgba(
                            self.popover_skin
                                .map_or(0x347fd64d, |colors| colors.selection),
                        ),
                    ));
                    y += EDITOR_LINE_HEIGHT;
                }
            }
            let mut y = origin.y;
            for line in &layout.lines {
                let height = line.size(EDITOR_LINE_HEIGHT).height;
                if y >= bounds.bottom() {
                    break;
                }
                if y + height > bounds.top() {
                    let _ = line.paint(
                        point(origin.x, y),
                        EDITOR_LINE_HEIGHT,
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
                        size(px(1.), EDITOR_LINE_HEIGHT - px(4.)),
                    ),
                    self.popover_skin
                        .map_or(color, |colors| rgba(colors.cursor)),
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
        let color = if self.handoff.is_some() || self.memory_field.is_some() {
            if self.text.is_empty() {
                self.placeholder_color.unwrap_or(default_color)
            } else {
                self.text_color
                    .unwrap_or_else(|| window.text_style().color.into())
            }
        } else if self.document.is_some() {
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
                    EDITOR_LINE_HEIGHT,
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
        if let Some(MemoryField {
            panel,
            muted,
            line,
            accent,
            ..
        }) = self.memory_field
        {
            return div()
                .border_1()
                .border_color(rgba(if focused { accent } else { line }))
                .bg(rgba(if focused { panel } else { muted }));
        }
        // Memory search shares one background and focus ring with the icon.
        if self.centered_search {
            return div();
        }
        let mut frame = match (self.dialog_dark, self.popover_skin, self.handoff.is_some()) {
            (Some(dark), None, false) => crate::tab_dialog_style::rename_input_wrap(focused, dark),
            _ => div(),
        };
        if self.handoff.is_some() {
            return frame
                .border_1()
                .border_color(rgba(self.popover_skin.map_or(
                    if focused { 0x58a6ffbb } else { 0x80808048 },
                    |colors| {
                        if focused {
                            colors.cursor
                        } else {
                            colors.border
                        }
                    },
                )))
                .bg(rgba(
                    self.popover_skin
                        .map_or(0x80808012, |colors| colors.background),
                ));
        }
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
        frame
    }
}

impl Render for RenameInput {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        let document_padding = self.document.as_ref().map(|document| document.padding);
        let document = document_padding.is_some();
        let focused = self.focus.is_focused(window);
        let handoff_rows = self
            .handoff
            .as_ref()
            .map(|handoff| if handoff.expanded { handoff.rows } else { 2 });
        // Handoff wraps both the editable area and the counter in one frame.
        let input = if handoff_rows.is_some() { div() } else { self.input_frame(focused, document) }
            .id(if handoff_rows.is_some() {
                "handoff-supplement"
            } else if document {
                "instructions-native-input"
            } else {
                "rename-native-input"
            })
            .track_focus(&self.focus)
            .when(self.centered_search, |el| {
                el.flex().items_center()
            })
            .when(handoff_rows.is_some(), |el| {
                el.debug_selector(|| "handoff-supplement".into())
            })
            .when(!document, |el| {
                el.h(px(if self.search_style { 28. } else { 32. }))
            })
            .when_some(document_padding, |el, padding| {
                el.min_h_0()
                    .p(padding)
                    .overflow_hidden()
                    .when_some(handoff_rows, |el, rows| {
                        el.flex_none()
                            .h(EDITOR_LINE_HEIGHT * rows as f32 + padding * 2. + px(2.))
                    })
                    .when(handoff_rows.is_none(), |el| el.flex_1())
            })
            .when(self.memory_field.is_some(), |el| {
                if document {
                    el.flex_none().h(px(112.)).debug_selector(|| "body".into())
                } else {
                    el.h(px(40.)).flex().items_center().px(px(11.))
                }
            })
            .w_full()
            .relative()
            .rounded(px(8.))
            .when(
                document && self.memory_field.is_none() && focused && self.popover_skin.is_none() && self.handoff.is_none(),
                |el| el.border_1().border_color(rgba(0x58a6ff6b)),
            )
            .cursor(CursorStyle::IBeam)
            .on_key_down(cx.listener(Self::key))
            .when(document, |el| {
                el.on_scroll_wheel(cx.listener(|this, event: &ScrollWheelEvent, _, cx| {
                    if let Some(document) = &mut this.document {
                        let delta = event.delta.pixel_delta(EDITOR_LINE_HEIGHT);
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
            .child(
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
                    el.h(px(20.)).when(!self.centered_search && self.memory_field.is_none(), |el| {
                        el.mt(px(if self.search_style { 4. } else { 6. }))
                    })
                }),
            )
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
            );
        let Some(handoff) = &self.handoff else {
            return input.into_any_element();
        };
        let count = self
            .before_composition
            .as_ref()
            .map_or(&self.text, |before| &before.text)
            .chars()
            .count();
        let locale = handoff.locale;
        let muted = self.placeholder_color.unwrap_or(rgba(0x888888ff));
        self.input_frame(focused, document)
            .rounded(px(8.))
            .flex()
            .flex_col()
            .child(input)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .px(px(9.))
                    .pb(px(6.))
                    .gap(px(8.))
                    .text_size(px(11.))
                    .text_color(muted)
                    .child(
                        div()
                            .debug_selector(|| "handoff-supplement-count".into())
                            .child(crate::ui_text::ui_text(format!(
                                "{count} / {HANDOFF_MAX_CHARS}"
                            ))),
                    )
                    .children((handoff.rows > 2).then(|| {
                        let label = if handoff.expanded {
                            locale.text("收起", "Collapse")
                        } else {
                            locale.text("展开", "Expand")
                        };
                        div()
                            .id("handoff-supplement-expand")
                            .debug_selector(|| "handoff-supplement-expand".into())
                            .track_focus(&handoff.expand_focus)
                            .capture_any_mouse_down({
                                let editor_focus = self.focus.clone();
                                move |event: &MouseDownEvent, window, _| {
                                    if event.button == MouseButton::Left
                                        && editor_focus.is_focused(window)
                                    {
                                        window.prevent_default();
                                    }
                                }
                            })
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_handoff_rows(cx)))
                            .child(crate::ui_text::ui_text(label))
                    })),
            )
            .children(handoff.limited.then(|| {
                div()
                    .text_size(px(10.))
                    .child(crate::ui_text::ui_text(locale.text(
                        "已达 1,800 字上限，超出的文字未加入。",
                        "1,800-character limit reached. Extra text was left out.",
                    )))
            }))
            .into_any_element()
    }
}

impl RenameInput {
    fn toggle_handoff_rows(&mut self, cx: &mut Context<Self>) {
        if let Some(handoff) = &mut self.handoff {
            handoff.expanded = !handoff.expanded;
            self.follow_document_cursor();
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skin_engine::test_warm_popover_skin;
    use matou_native_core::skin_pack::contrast_ratio;

    #[::core::prelude::v1::test]
    fn max_units_can_expand_handoff_without_changing_default_rename_limit() {
        let mut app = TestAppContext::single();
        let default = app.add_window(|_, cx| RenameInput::new(String::new(), cx));
        default.update(&mut app, |input, window, cx| {
            input.replace_text_in_range(None, &"中".repeat(30), window, cx);
            assert_eq!(input.text.encode_utf16().count(), 20);
        }).unwrap();
        let handoff = app.add_window(|_, cx| {
            let mut input = RenameInput::new(String::new(), cx);
            input.set_max_units(Some(120));
            input
        });
        handoff.update(&mut app, |input, window, cx| {
            input.replace_text_in_range(None, &"中".repeat(130), window, cx);
            assert_eq!(input.text.encode_utf16().count(), 120);
        }).unwrap();
    }

    #[::core::prelude::v1::test]
    fn project_memory_paste_selection_and_composition() {
        for limit in [48, 200] {
            let mut app = TestAppContext::single();
            let (editor, cx) = app.add_window_view(|_, cx| {
                let mut input = if limit == 48 {
                    RenameInput::session_loader_search("", cx)
                } else {
                    RenameInput::instructions(String::new(), cx.focus_handle(), cx)
                };
                input.memory_field(limit, &test_warm_popover_skin());
                input
            });
            cx.update(|window, cx| {
                window.focus(&editor.read(cx).focus);
                cx.write_to_clipboard(ClipboardItem::new_string(format!(
                    "{}😀末",
                    "题".repeat(limit - 1)
                )));
                window.refresh();
            });
            cx.run_until_parked();
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-v"
            } else {
                "ctrl-v"
            });
            cx.update(|w, cx| {
                editor.update(cx, |input, cx| {
                    assert_eq!(input.text, "题".repeat(limit - 1));
                    input.replace_and_mark_text_in_range(Some(0..1), "ni", Some(2..2), w, cx);
                    input.replace_text_in_range(None, "😀末", w, cx);
                    assert_eq!(input.text, format!("😀{}", "题".repeat(limit - 2)));
                    input.replace_text_in_range(Some(0..2), "好", w, cx);
                    assert_eq!(input.text.encode_utf16().count(), limit - 1);
                })
            });
        }
    }

    #[::core::prelude::v1::test]
    fn handoff_real_editor_pastes_crlf_and_counts_unicode_with_six_row_expansion() {
        use matou_native_core::sessions::InterfaceLocale;
        let mut app = TestAppContext::single();
        let (editor, cx) = app.add_window_view(|_, cx| {
            RenameInput::handoff_supplement(InterfaceLocale::Chinese, &test_warm_popover_skin(), cx)
        });
        let raw = format!("  首行\r\n第二行\r\n{}", "😀".repeat(1_800));
        cx.simulate_resize(size(px(310.), px(380.)));
        cx.update(|window, cx| {
            window.focus(&editor.read(cx).focus);
            cx.write_to_clipboard(ClipboardItem::new_string(raw));
            window.refresh();
        });
        cx.run_until_parked();
        let collapsed = cx.debug_bounds("handoff-supplement").unwrap();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.update(|_, cx| {
            let input = editor.read(cx);
            assert!(input.text.starts_with("  首行\n第二行\n"));
            assert_eq!(input.text.chars().count(), 1_800);
            assert!(input.text.encode_utf16().count() > 1_800);
            assert!(input.handoff.as_ref().unwrap().limited);
        });
        let expand = cx.debug_bounds("handoff-supplement-expand").unwrap();
        cx.simulate_click(expand.center(), Modifiers::none());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let expanded = cx.debug_bounds("handoff-supplement").unwrap();
        assert!(
            (expanded.size.height - collapsed.size.height - EDITOR_LINE_HEIGHT * 4.).abs() < px(1.)
        );
        cx.update(|window, cx| assert!(editor.read(cx).focus.is_focused(window)));
        let collapse = cx.debug_bounds("handoff-supplement-expand").unwrap();
        cx.simulate_click(collapse.center(), Modifiers::none());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("handoff-supplement").unwrap().size.height,
            collapsed.size.height
        );
        cx.update(|window, cx| assert!(editor.read(cx).focus.is_focused(window)));
    }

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
