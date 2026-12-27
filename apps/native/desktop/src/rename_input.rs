//! Native text editing shared by the single-line inputs and instruction files.
//! GPUI's EntityInputHandler supplies platform text composition and selection.
use gpui::{prelude::*, *};
use std::ops::Range;
use matou_native_runtime::protocol::DraftEdit;

pub(crate) mod composer_vim;

#[derive(Default)]
pub(super) struct DraftJournal {
    pub pending: std::collections::VecDeque<(DraftEdit, String)>,
    pub overflow: bool,
    pub voice: Option<crate::conversation_input::VoicePreview>,
    // Local editor marker only. Never serialized or replayed as a draft operation.
    token: Option<ComposerToken>,
    group: u64,
    restore_through: u64,
    // Only an Undo queued on this base gives the owner a matching Redo.
    redo_depth: usize,
    bytes: usize,
    composition: Option<Range<usize>>,
}

struct ComposerToken {
    range: Range<usize>,
    spelling: String,
    intact: bool,
    skill: bool,
    inserted_space: bool,
}

impl DraftJournal {
    // Follow committed replacements, even when the journal later coalesces
    // them. An edit through the token permanently revokes deletion by identity.
    fn track_token(&mut self, edit: Range<usize>, inserted: usize) {
        if self.voice.as_mut().is_some_and(|span| !span.rebase(edit.clone(), inserted)) {
            self.voice = None;
        }
        let Some(token) = &mut self.token else { return };
        let r = &mut token.range;
        if edit.start <= r.end && edit.end >= r.end { token.inserted_space = false; }
        if edit.end <= r.start {
            *r = r.start - edit.len() + inserted..r.end - edit.len() + inserted;
        } else if edit.start < r.end {
            token.intact = false;
            *r = r.start.min(edit.start)..r.end.max(edit.end) - edit.len() + inserted;
            if r.start == r.end { self.token = None; }
        }
    }

    pub fn take(&mut self, count: usize) -> Vec<(DraftEdit, String)> {
        let batch: Vec<_> = self.pending.drain(..count).collect();
        self.bytes -= batch.iter().map(|(_, text)| text.len()).sum::<usize>();
        batch
    }

    pub fn retry(&mut self, batch: Vec<(DraftEdit, String)>) {
        self.bytes += batch.iter().map(|(_, text)| text.len()).sum::<usize>();
        if self.bytes > 256 * 1024 || self.pending.len() + batch.len() > DraftEdit::LIMIT * 2 {
            self.overflow = true;
            return;
        }
        for entry in batch.into_iter().rev() {
            self.pending.push_front(entry);
        }
    }

    fn cancel_insertion(&mut self, group: u64, range: Range<usize>, source: &str) -> bool {
        let Some((DraftEdit::Replace { start, end, insert, group: queued, .. }, body)) =
            self.pending.back() else { return false };
        if *queued != group || start != end || *insert == 0 || *start != range.start
            || *insert != range.len() || source.get(range) != Some(body.as_str())
        {
            return false;
        }
        self.bytes -= body.len();
        self.pending.pop_back();
        true
    }

    fn restore(&mut self, text: &str) {
        self.restore_through = self.group;
        self.record(DraftEdit::Restore, text);
    }

    // Both a fresh deletion and a replayed deletion may undo the exact
    // unsent tail. Only that deletion needs to remember how to put it back.
    fn replace(&mut self, group: u64, range: Range<usize>, body: &str, before: &str,
        prior: Option<u64>, grouped: bool) -> Option<u64> {
        if body.is_empty() && let Some(added) = prior
            && self.cancel_insertion(added, range.clone(), before)
        {
            return Some(added);
        }
        if !range.is_empty() || !body.is_empty() {
            self.record(DraftEdit::Replace {
                start: range.start, end: range.end, insert: body.len(), group, grouped,
            }, body);
        }
        None
    }

    fn replay(&mut self, group: u64, edit: HistoryRange, before: &str, after: &str,
        prior: Option<u64>) -> Option<u64> {
        if let Some(body) = edit.replacement(before, after) {
            self.replace(group, edit.start..edit.old_end, body, before, prior, before == after)
        } else {
            self.restore(after);
            None
        }
    }

    fn record(&mut self, op: DraftEdit, value: &str) {
        if self.overflow { return; }
        if self.bytes + value.len() > 256 * 1024 || self.pending.len() >= DraftEdit::LIMIT * 2 {
            self.overflow = true;
            return;
        }
        self.redo_depth = match op {
            DraftEdit::Undo { .. } => self.redo_depth + 1,
            DraftEdit::Redo { .. } => self.redo_depth - 1,
            _ => 0,
        };
        self.bytes += value.len();
        if let DraftEdit::Replace { start, end, group, .. } = &op
            && start == end
            && let Some((DraftEdit::Replace { start: prev, end: old_end, insert, group: last, grouped }, body)) = self.pending.back_mut()
            && last == group && *prev + *insert == *start
        {
            *grouped |= *prev != *old_end;
            body.push_str(value);
            *insert += value.len();
            return;
        }
        self.pending.push_back((op, value.into()));
    }
}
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

#[derive(Clone, Copy)]
struct HistoryRange {
    start: usize,
    old_end: usize,
    new_end: usize,
}

impl HistoryRange {
    // Verify the recorded operation against both native states. Never infer
    // an interval from the text or a length difference.
    fn replacement<'a>(self, before: &str, after: &'a str) -> Option<&'a str> {
        let Self { start, old_end, new_end } = self;
        before.get(start..old_end)?;
        let body = after.get(start..new_end)?;
        (before[..start] == after[..start] && before[old_end..] == after[new_end..])
            .then_some(body)
    }
}

struct EditState {
    group: u64,
    // Original byte interval and the end of its replacement, independent
    // of how many outbound batches shared this typing group.
    edit: Option<HistoryRange>,
    // Only the deletion that cancelled a queued insertion carries this.
    resume_group: Option<u64>,
    text: String,
    selection: Range<usize>,
    reversed: bool,
}

const EDITOR_LINE_HEIGHT: Pixels = px(20.8);
const COMPOSER_BOTTOM_PADDING: Pixels = px(8.);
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
    font_size: Pixels,
    line_height: Pixels,
    scroll_parent_at_edge: bool,
    composer_cursor: Option<Rgba>,
}

pub struct RenameInput {
    /// Valid only while the owner is acknowledging this exact draft.
    pub(super) submitted: Option<std::rc::Weak<str>>,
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
    pub centered_search: bool,
    memory_field: Option<MemoryField>,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    before_composition: Option<EditState>,
    undo: Vec<EditState>,
    redo: Vec<EditState>,
    typing: bool,
    pub(super) journal: Option<DraftJournal>,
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
            submitted: None,
            selection: end..end,
            reversed: false,
            marked: None,
            before_composition: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing: false,
            journal: None,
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
            font_size: px(13.),
            line_height: EDITOR_LINE_HEIGHT,
            scroll_parent_at_edge: false,
            composer_cursor: None,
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

    pub fn set_composer_skin(&mut self, skin: &crate::skin_engine::ResolvedSkin) {
        if self.session_loader_search_style {
            // Composer searches sit on the conversation surface. The standalone
            // session picker uses a dark search field even in the light theme.
            let style = crate::conversation_style::ConversationStyle::resolve(skin);
            self.text_color = Some(rgba(style.text));
            self.placeholder_color = Some(rgba(style.secondary));
            return;
        }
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

    pub fn contains_position(&self, position: Point<Pixels>) -> bool {
        self.bounds.is_some_and(|bounds| bounds.contains(&position))
    }

    #[cfg(test)]
    pub(crate) fn bounds_for_test(&self) -> Option<Bounds<Pixels>> {
        self.bounds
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
    pub(super) fn mark_composer_token(&mut self, range: Range<usize>, skill: bool) {
        if let Some(j) = &mut self.journal {
            j.token = self.text.get(range.clone()).map(|s| ComposerToken {
                range, spelling: s.into(), intact: true, skill, inserted_space: false,
            });
        }
    }

    // None means deleted or replaced with prose. Err means changed: never remove by
    // coordinates alone, even if another token now has the same spelling.
    pub(super) fn composer_token(&self) -> Option<Result<Range<usize>, ()>> {
        let t = self.journal.as_ref()?.token.as_ref()?;
        let r = t.range.clone();
        let current = self.text.get(r.clone());
        if !t.intact && current.is_some_and(|s| !s.contains(['/', '$'])) {
            return None;
        }
        let exact = t.intact && current == Some(t.spelling.as_str())
            && self.text[..r.start].chars().next_back().is_none_or(char::is_whitespace)
            && self.text[r.end..].chars().next().is_none_or(char::is_whitespace);
        Some(if exact { Ok(r) } else { Err(()) })
    }

    pub(super) fn remove_composer_token(&mut self, cx: &mut Context<Self>) -> bool {
        if self.composing() || self.document_read_only() { return false; }
        let Some(Ok(mut range)) = self.composer_token() else { return false };
        if self.journal.as_ref().and_then(|j| j.token.as_ref()).is_some_and(|t| t.inserted_space)
            && self.text.as_bytes().get(range.end) == Some(&b' ')
        {
            range.end += 1;
        }
        self.replace(range, "", false, cx);
        true
    }

    /// Rebase local unacknowledged typing (including active IME preedit) across
    /// a server-side token deletion (e.g. `@file` stripped on confirm) without
    /// dropping user keystrokes or interrupting composition.
    pub(super) fn rebase_server_deletion(
        &mut self,
        base_before: &str,
        base_after: &str,
        in_flight: &[(DraftEdit, String)],
        cx: &mut Context<Self>,
    ) -> bool {
        if base_after.len() >= base_before.len() {
            return false;
        }
        let Some(journal) = &self.journal else {
            return false;
        };
        if journal.overflow {
            return false;
        }
        let del_len = base_before.len() - base_after.len();
        let mut del_start = 0;
        for ((idx, a), (_, b)) in base_before.char_indices().zip(base_after.char_indices()) {
            if a != b {
                del_start = idx;
                break;
            }
            del_start = idx + a.len_utf8();
        }
        let del_end = del_start + del_len;
        if !base_before.is_char_boundary(del_start)
            || !base_before.is_char_boundary(del_end)
            || base_before.get(del_end..) != base_after.get(del_start..)
        {
            return false;
        }
        let mut cur_del = del_start..del_end;
        let mut rebased = Vec::with_capacity(in_flight.len() + journal.pending.len());
        let mut bytes = 0usize;
        for (op, body) in in_flight.iter().chain(journal.pending.iter()) {
            let DraftEdit::Replace {
                start,
                end,
                insert,
                group,
                grouped,
            } = *op
            else {
                return false;
            };
            if insert != body.len() {
                return false;
            }
            if end <= cur_del.start {
                let removed = end - start;
                cur_del.start = cur_del.start - removed + insert;
                cur_del.end = cur_del.end - removed + insert;
                rebased.push((
                    DraftEdit::Replace {
                        start,
                        end,
                        insert,
                        group,
                        grouped,
                    },
                    body.clone(),
                ));
            } else if start >= cur_del.end {
                let shift = cur_del.len();
                rebased.push((
                    DraftEdit::Replace {
                        start: start - shift,
                        end: end - shift,
                        insert,
                        group,
                        grouped,
                    },
                    body.clone(),
                ));
            } else {
                return false;
            }
            bytes += body.len();
        }
        if bytes > 256 * 1024 || rebased.len() > DraftEdit::LIMIT * 2 {
            return false;
        }
        let shift_range = |pos: usize, del: &Range<usize>| {
            if pos >= del.end {
                pos - del.len()
            } else if pos > del.start {
                del.start
            } else {
                pos
            }
        };
        if self.composing() {
            let (Some(marked), Some(before), Some(comp)) = (
                self.marked.clone(),
                self.before_composition.as_ref(),
                journal.composition.clone(),
            ) else {
                return false;
            };
            if before.text.get(cur_del.clone()) != base_before.get(del_start..del_end)
                || self.text.get(..marked.start) != before.text.get(..comp.start)
                || self.text.get(marked.end..) != before.text.get(comp.end..)
                || !(cur_del.end <= comp.start || cur_del.start >= comp.end)
            {
                return false;
            }
            let text_del = if cur_del.end <= comp.start {
                cur_del.clone()
            } else {
                let delta_before = cur_del.start - comp.end;
                let start = marked.end + delta_before;
                start..start + cur_del.len()
            };
            if self.text.get(text_del.clone()) != base_before.get(del_start..del_end) {
                return false;
            }
            self.text.replace_range(text_del.clone(), "");
            self.selection = shift_range(self.selection.start, &text_del)
                ..shift_range(self.selection.end, &text_del);
            if cur_del.end <= comp.start {
                self.marked = Some(marked.start - cur_del.len()..marked.end - cur_del.len());
            }
            if let Some(before) = self.before_composition.as_mut() {
                before.text.replace_range(cur_del.clone(), "");
                before.selection = shift_range(before.selection.start, &cur_del)
                    ..shift_range(before.selection.end, &cur_del);
            }
            let journal = self.journal.as_mut().unwrap();
            if cur_del.end <= comp.start {
                journal.composition = Some(comp.start - cur_del.len()..comp.end - cur_del.len());
            }
            journal.track_token(cur_del, 0);
            journal.pending = rebased.into();
            journal.bytes = bytes;
            journal.redo_depth = 0;
            self.typing = false;
            self.undo.clear();
            self.redo.clear();
            cx.notify();
            return true;
        }
        if self.text.get(cur_del.clone()) != base_before.get(del_start..del_end) {
            return false;
        }
        self.text.replace_range(cur_del.clone(), "");
        self.selection =
            shift_range(self.selection.start, &cur_del)..shift_range(self.selection.end, &cur_del);
        self.typing = false;
        self.undo.clear();
        self.redo.clear();
        let journal = self.journal.as_mut().unwrap();
        journal.track_token(cur_del, 0);
        journal.pending = rebased.into();
        journal.bytes = bytes;
        journal.redo_depth = 0;
        cx.notify();
        true
    }

    pub(super) fn composer_typing(&self) -> bool {
        self.typing
    }

    pub(super) fn composer_cursor(&self) -> Option<usize> {
        (self.selection.is_empty() && self.marked.is_none()).then(|| self.cursor())
    }

    pub(super) fn restore_composer_caret(&mut self, at: usize) {
        if self.marked.is_none() && self.text.is_char_boundary(at) {
            self.selection = at..at;
            self.reversed = false;
            self.follow_document_cursor();
        }
    }

    /// A tray edit rotates the undo journal, but the text may be identical
    /// or only lose an @query. Never carry a selection across unrelated text.
    pub(super) fn position_composer(&mut self, previous: Option<&Self>) {
        let end = self.text.len();
        self.selection = end..end;
        let Some(old) = previous.filter(|e| !e.composing()) else { return };
        if self.text == old.text {
            self.selection = old.selection.clone();
            self.reversed = old.reversed;
        } else if let Some(cursor) = old.composer_cursor()
            && let Some(removed) = old.text.len().checked_sub(end)
            && let Some(start) = cursor.checked_sub(removed)
            && old.text.get(start..cursor).is_some_and(|word| word.starts_with('@'))
            && self.text.get(..start) == old.text.get(..start)
            && self.text.get(start..) == old.text.get(cursor..)
        {
            self.selection = start..start;
        }
    }

    pub(crate) fn append_conversation_text(&mut self, text: &str, cx: &mut Context<Self>) {
        let at = self.text.len();
        let separator = if at == 0 || self.text.ends_with('\n') { "" } else { "\n" };
        self.replace(at..at, &format!("{separator}{text}"), false, cx);
    }

    pub(super) fn complete_word(&mut self, range: Range<usize>, word: &str, cx: &mut Context<Self>) {
        if self.composer_cursor() == Some(range.end) && self.text.get(range.clone()).is_some() {
            self.replace(range, word, false, cx);
        }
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
            group: 0,
            edit: None,
            resume_group: None,
            text: self.text.clone(),
            selection: self.selection.clone(),
            reversed: self.reversed,
        }
    }

    fn restore_edit_state(&mut self, state: EditState, cx: &mut Context<Self>) {
        if let Some(j) = &mut self.journal {
            j.composition = None;
        }
        self.text = state.text;
        self.selection = state.selection;
        self.reversed = state.reversed;
        self.marked = None;
        self.follow_document_cursor();
        cx.emit(RenameInputEvent::Changed);
        cx.notify();
    }

    pub(super) fn keep_local_draft(&mut self) {
        let j = self.journal.as_mut().unwrap();
        j.pending.clear();
        j.bytes = 0;
        j.overflow = false;
        self.typing = false;
        // Keep the marked span and original selection intact. Only committed
        // text belongs to the recovery frame.
        let committed = self.before_composition.as_ref().map_or(&self.text, |s| &s.text);
        j.restore(committed);
    }

    pub(super) fn restore_history(&mut self, redo: bool, cx: &mut Context<Self>) {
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
            let mut current = self.edit_state();
            current.group = state.group;
            if let Some(j) = &mut self.journal {
                if j.token.is_some() || j.voice.is_some() {
                    let edit = state.edit.map(|e| if redo { e } else {
                        HistoryRange { start: e.start, old_end: e.new_end, new_end: e.old_end }
                    });
                    if let Some(e) = edit.filter(|e| e.replacement(&self.text, &state.text).is_some()) {
                        j.track_token(e.start..e.old_end, e.new_end - e.start);
                    } else {
                        j.voice = None;
                        if let Some(t) = &mut j.token {
                            t.intact = false;
                            t.range = 0..state.text.len();
                        }
                    }
                }
                let group = state.group;
                current.edit = state.edit;
                if group <= j.restore_through {
                    j.record(DraftEdit::Restore, &state.text);
                } else if let (Some(resume), Some(edit)) = (state.resume_group, state.edit) {
                    // Undo the deletion by completing the original insertion
                    // group, including any prefix already sent to the owner.
                    let inverse = HistoryRange {
                        start: edit.start, old_end: edit.new_end, new_end: edit.old_end,
                    };
                    j.replay(resume, inverse, &self.text, &state.text, None);
                } else if redo {
                    if j.redo_depth > 0 {
                        j.record(DraftEdit::Redo { group }, &state.text);
                    } else if let Some(edit) = state.edit {
                        current.resume_group = j.replay(group, edit, &self.text, &state.text,
                            self.undo.last().map(|head| head.group));
                    } else {
                        j.restore(&state.text);
                    }
                } else {
                    // A pending tail can be shorter than this undo group.
                    // Suppress only that insertion. Undo the already-sent
                    // prefix separately and replay the full operation on redo.
                    let cancelled = state.edit.and_then(|edit| {
                        let (DraftEdit::Replace { start, .. }, _) = j.pending.back()? else { return None };
                        let start = *start;
                        if start < edit.start || start >= edit.new_end { return None; }
                        edit.replacement(&state.text, &self.text)?;
                        j.cancel_insertion(group, start..edit.new_end, &self.text)
                            .then_some(start == edit.start && edit.old_end == edit.start)
                    });
                    if cancelled != Some(true) {
                        j.record(DraftEdit::Undo { group }, &state.text);
                        if cancelled.is_some() { j.redo_depth = 0; }
                    }
                }
            }
            if redo {
                self.undo.push(current);
            } else {
                self.redo.push(current);
            }
            self.restore_edit_state(state, cx);
        }
    }

    // The accepted draft may still be painted during a provider round trip.
    // An immediate append begins the next message. Explicit range edits,
    // stale receipts, and failed sends retain ordinary editor semantics.
    fn next_input_range(&mut self, range: Range<usize>, text:&str)->Range<usize> {
        if let Some(submitted) = self.submitted.take().and_then(|s|s.upgrade())
            && !text.is_empty() && range.is_empty() && range.end==self.text.len()
            && self.text==submitted.as_ref() {
            0..range.end
        } else {range}
    }

    fn replace(&mut self, range: Range<usize>, text: &str, typing: bool, cx: &mut Context<Self>) {
        if self.document_read_only() {
            return;
        }
        let range=self.next_input_range(range,text);
        let mut insert: String = if let Some(MemoryField { limit, .. }) = self.memory_field {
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
        // Separate a selected skill from its first committed argument. Never
        // edit on selection, during IME preedit or when replacing the name.
        let separate = range.end == self.text.len()
            && insert.chars().next().is_some_and(|ch| !ch.is_whitespace())
            && self.journal.as_ref().is_some_and(|j| {
                let original = j.composition.as_ref().unwrap_or(&range);
                original.is_empty() && j.token.as_ref().is_some_and(|token| {
                    token.skill && token.intact && token.range.end == original.start
                })
            });
        if separate { insert.insert(0, ' '); }
        let composition = self.before_composition.take();
        let typing = typing
            && composition.is_none()
            && !text.is_empty()
            && text.graphemes(true).nth(1).is_none();
        // A continuous typing group already owns its undo snapshot.
        let continuing = typing && self.typing;
        let changed = self.text[range.clone()] != insert;
        let mut previous = composition.or_else(|| (!continuing).then(|| self.edit_state()));
        if let Some(j) = &mut self.journal {
            let original = j.composition.take().unwrap_or_else(|| range.clone());
            j.track_token(original.clone(), insert.len());
            if separate && let Some(token) = &mut j.token { token.inserted_space = true; }
            if let Some(state) = &mut previous {
                j.group += 1;
                state.group = j.group;
                state.edit = Some(HistoryRange {
                    start: original.start, old_end: original.end, new_end: original.start + insert.len(),
                });
            } else if let Some(head) = self.undo.last_mut() {
                head.edit = head.edit.filter(|edit| original.is_empty() && edit.new_end == original.start)
                    .map(|edit| HistoryRange { new_end: edit.new_end + insert.len(), ..edit });
            }
            let before = previous.as_ref().map_or(&self.text, |state| &state.text);
            let resume = j.replace(j.group, original, &insert, before,
                self.undo.last().map(|head| head.group), false);
            if let Some(state) = &mut previous {
                state.resume_group = resume;
            }
        }
        self.text.replace_range(range.clone(), &insert);
        let end = range.start + insert.len();
        self.selection = end..end;
        self.reversed = false;
        self.marked = None;
        if previous.as_ref().map_or(changed, |state| self.text != state.text) {
            if let Some(previous) = previous {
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
    pub(crate) fn voice_span(&self) -> Option<&crate::conversation_input::VoicePreview> {
        let j = self.journal.as_ref()?;
        j.voice.as_ref().filter(|s| {
            !j.overflow
                && s.owner.strong_count() > 0
                && self.marked.is_none()
                && self.text.is_char_boundary(s.offset)
        })
    }

    fn display_document(&self) -> String {
        let mut text = self.text.clone();
        if let Some(span) = self.voice_span() {
            text.insert_str(span.offset, &span.text);
        }
        text
    }

    fn display_offset(&self, at: usize) -> usize {
        self.voice_span()
            .map_or(at, |s| if at > s.offset { at + s.text.len() } else { at })
    }

    fn voice_selection(&self) -> Range<usize> {
        self.voice_span()
            .and_then(|s| s.selection.clone())
            .unwrap_or_else(|| {
                self.display_offset(self.selection.start)..self.display_offset(self.selection.end)
            })
    }

    fn document_offset(&self, index: usize) -> usize {
        let index = self.voice_span().map_or(index, |span| {
            index - index.saturating_sub(span.offset).min(span.text.len())
        });
        self.text.floor_char_boundary(index)
    }

    // Keep hit testing, keyboard navigation and paint in displayed byte
    // coordinates. The persisted caret always refers to committed text.
    fn select_display_range(&mut self, range: Range<usize>) {
        self.selection = self.document_offset(range.start)..self.document_offset(range.end);
        if let Some(span) = self.journal.as_mut().and_then(|j| j.voice.as_mut()) {
            span.selection =
                (range.end > span.offset && range.start <= span.offset + span.text.len()).then_some(range);
        }
    }

    pub(crate) fn place_voice_caret(&mut self, index: usize) {
        self.select_display_range(index..index);
    }

    fn edit_voice_span(&mut self, cx: &mut Context<Self>) {
        let Some(span) = self.voice_span() else { return };
        let Some(selection) = span.selection.clone() else {
            return;
        };
        let at = span.offset;
        let text = self.journal.as_mut().unwrap().voice.take().unwrap().text;
        if selection.start <= at && selection.end >= at + text.len() {
            return;
        }
        self.replace(at..at, &text, false, cx);
        self.selection =
            self.text.floor_char_boundary(selection.start)..self.text.floor_char_boundary(selection.end);
    }

    fn hit(&self, position: Point<Pixels>) -> usize {
        self.document_offset(self.display_hit(position))
    }

    fn display_hit(&self, position: Point<Pixels>) -> usize {
        let index = if let Some(document) = &self.document {
            self.bounds
                .zip(document.layout.as_ref())
                .map_or(0, |(bounds, layout)| {
                    layout.index(
                        position - bounds.origin + point(px(0.), document.scroll),
                        self.text.len() + self.voice_span().map_or(0, |s| s.text.len()),
                    )
                })
        } else {
            self.bounds
                .zip(self.layout.as_ref())
                .map_or(0, |(bounds, layout)| {
                    layout.closest_index_for_x(position.x - bounds.left() + self.scroll)
                })
        };
        index
    }

    pub(super) fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.edit_voice_span(cx);
        self.replace(self.selection.clone(), text, false, cx);
    }

    pub(super) fn key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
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
        if self.voice_span().is_some() {
            // Reuse the real editor's movement rules (graphemes, words,
            // wrapped lines). No text-changing key enters this branch.
            if matches!(key.as_str(),"left"|"right"|"home"|"end"|"up"|"down"|"pageup"|"pagedown")
                || shortcut && matches!(key.as_str(),"a"|"c") {
                let selection = self.voice_selection();
                let displayed = self.display_document();
                let span = self.journal.as_mut().unwrap().voice.take();
                let original = std::mem::replace(&mut self.text, displayed);
                self.selection = selection;
                self.key(e, window, cx);
                self.text = original;
                self.journal.as_mut().unwrap().voice = span;
                self.select_display_range(self.selection.clone());
                return;
            }
            if key=="enter" || shortcut && key=="x" { self.edit_voice_span(cx); }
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
                let text = if self.handoff.is_some() || self.memory_field.is_some() {
                    cx.read_from_clipboard().and_then(|item| item.text())
                } else {
                    read_clipboard_text(cx)
                };
                if let Some(text) = text {
                    self.paste_text(&text, cx);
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
                self.edit_voice_span(cx);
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
        let selection = self.voice_selection();
        let cursor = if self.reversed {selection.start} else {selection.end};
        let show_placeholder = (self.handoff.is_some() || self.memory_field.is_some()) && self.text.is_empty();
        let text = SharedString::from(if show_placeholder {
            self.placeholder.clone()
        } else {
            self.display_document()
        });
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
            line_height,
        };
        let cursor = layout.position(cursor);
        let start = layout.position(selection.start);
        let end = layout.position(selection.end);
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
        window.handle_input(&self.focus, ElementInputHandler::new(bounds, entity), cx);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if !selection.is_empty() {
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
            if selection.is_empty() && self.focus.is_focused(window) {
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
        let runs = if let Some(span) = self.voice_span().filter(|s| !s.text.is_empty()) {
            [TextRun { len: span.offset, ..run.clone() },
             TextRun { len: span.text.len(), color: rgba(span.color).into(), ..run.clone() },
             TextRun { len: self.text.len()-span.offset, ..run }]
                .into_iter().filter(|r|r.len>0).collect::<Vec<_>>()
        } else if let Some(marked) = &self.marked {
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
        self.edit_voice_span(cx);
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
        self.edit_voice_span(cx);
        if self.before_composition.is_none() {
            self.before_composition = Some(self.edit_state());
            self.typing = false;
        }
        let range = range
            .map(|r| self.bytes(r))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone());
        let range=self.next_input_range(range,text);
        if self.document.is_some()
            && self.text.len() - range.len() + text.len() > INSTRUCTIONS_MAX_BYTES
        {
            return;
        }
        if let Some(j) = &mut self.journal {
            j.composition.get_or_insert_with(|| range.clone());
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
        let text = SharedString::from(editor.display_document());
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
                    .when(composer, |frame| {
                        frame.flex().flex_col().pb(COMPOSER_BOTTOM_PADDING)
                    })
                    .when_some(handoff_rows, |el, rows| {
                        el.flex_none()
                            .h(EDITOR_LINE_HEIGHT * rows as f32 + padding * 2. + px(2.))
                    })
                    .when(handoff_rows.is_none() && !composer, |el| el.flex_1())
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
                !composer && document && self.memory_field.is_none() && focused && self.popover_skin.is_none() && self.handoff.is_none(),
                |el| el.border_1().border_color(rgba(0x58a6ff6b)),
            )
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
                    if this.voice_span().is_some() {
                        let displayed = this.display_document();
                        let pos = displayed.floor_char_boundary(this.display_hit(e.position));
                        if e.click_count>=3 {
                            this.select_display_range(0..displayed.len());
                        } else if e.click_count==2 {
                            let word=displayed.unicode_word_indices().find(|(i,w)| *i<=pos && pos<=*i+w.len());
                            this.select_display_range(word.map_or(pos..pos,|(i,w)|i..i+w.len()));
                        } else {
                            this.place_voice_caret(pos);
                        }
                        this.reversed=false;
                    } else if e.click_count >= 3 {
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
                    if this.voice_span().is_some() {
                        let selection=this.voice_selection();
                        let anchor=if this.reversed {selection.end} else {selection.start};
                        let pos=this.display_document().floor_char_boundary(this.display_hit(e.position));
                        this.select_display_range(anchor.min(pos)..anchor.max(pos));
                        this.reversed=pos<anchor;
                        cx.notify();
                    } else { this.move_to(this.hit(e.position), true, cx); }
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
                        el.h(px(20.)).when(!self.centered_search && self.memory_field.is_none(), |el| {
                            el.mt(px(if self.search_style { 4. } else { 6. }))
                        })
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

    #[::core::prelude::v1::test]
    fn rebase_server_deletion_preserves_concurrent_prefix_and_suffix_typing() {
        let mut app = TestAppContext::single();
        let handle = app.add_window(|_, cx| {
            let mut editor = RenameInput::instructions("帮我看看 @main".into(), cx.focus_handle(), cx);
            editor.journal = Some(Default::default());
            editor
        });
        handle
            .update(&mut app, |input, window, cx| {
                // User types suffix after @main (simulating in-flight batch)
                let end = input.text.len();
                input.move_to(end, false, cx);
                input.replace_text_in_range(None, " 这里报错", window, cx);
                let in_flight = input.journal.as_mut().unwrap().take(1);
                assert_eq!(in_flight.len(), 1);

                // User also inserts prefix at start (still in journal.pending)
                input.move_to(0, false, cx);
                input.replace_text_in_range(None, "先", window, cx);
                let tail_pos = input.text.len();
                input.move_to(tail_pos, false, cx);

                // Server confirms @main removal: "帮我看看 @main" -> "帮我看看 "
                let ok = input.rebase_server_deletion(
                    "帮我看看 @main",
                    "帮我看看 ",
                    &in_flight,
                    cx,
                );
                assert!(ok);
                assert_eq!(input.text, "先帮我看看  这里报错");
                assert_eq!(input.selection, input.text.len()..input.text.len());

                // Replay the rebased journal onto "帮我看看 " and confirm exact convergence!
                let mut server_body = "帮我看看 ".to_owned();
                for (op, body) in &input.journal.as_ref().unwrap().pending {
                    let DraftEdit::Replace { start, end, insert, .. } = *op else {
                        panic!("expected Replace op");
                    };
                    assert_eq!(insert, body.len());
                    server_body.replace_range(start..end, body);
                }
                assert_eq!(server_body, "先帮我看看  这里报错");
            })
            .unwrap();
    }

    #[::core::prelude::v1::test]
    fn rebase_server_deletion_preserves_active_chinese_ime_composition_before_and_after_token() {
        let mut app = TestAppContext::single();
        // Case A: Active Chinese IME preedit AFTER @main
        let after_handle = app.add_window(|_, cx| {
            let mut editor =
                RenameInput::instructions("帮我看看 @main".into(), cx.focus_handle(), cx);
            editor.journal = Some(Default::default());
            editor
        });
        after_handle
            .update(&mut app, |input, window, cx| {
                let end = input.text.len();
                input.move_to(end, false, cx);
                input.replace_and_mark_text_in_range(None, "zhege", None, window, cx);
                assert!(input.composing());
                let ok = input.rebase_server_deletion("帮我看看 @main", "帮我看看 ", &[], cx);
                assert!(ok, "active IME preedit after @token must rebase without conflict");
                assert!(input.composing());
                assert_eq!(input.text, "帮我看看 zhege");
                // Commit the Chinese preedit and verify rebased DraftEdit converges on server text.
                input.replace_text_in_range(None, "这个文件", window, cx);
                assert!(!input.composing());
                assert_eq!(input.text, "帮我看看 这个文件");
                let mut server_body = "帮我看看 ".to_owned();
                for (op, body) in &input.journal.as_ref().unwrap().pending {
                    let DraftEdit::Replace { start, end, insert, .. } = *op else {
                        panic!("expected Replace op");
                    };
                    assert_eq!(insert, body.len());
                    server_body.replace_range(start..end, body);
                }
                assert_eq!(server_body, "帮我看看 这个文件");
            })
            .unwrap();

        // Case B: Active Chinese IME preedit BEFORE @main
        let before_handle = app.add_window(|_, cx| {
            let mut editor =
                RenameInput::instructions("帮我看看 @main".into(), cx.focus_handle(), cx);
            editor.journal = Some(Default::default());
            editor
        });
        before_handle
            .update(&mut app, |input, window, cx| {
                input.move_to(0, false, cx);
                input.replace_and_mark_text_in_range(None, "qing", None, window, cx);
                assert!(input.composing());
                let ok = input.rebase_server_deletion("帮我看看 @main", "帮我看看 ", &[], cx);
                assert!(ok, "active IME preedit before @token must rebase without conflict");
                assert!(input.composing());
                assert_eq!(input.text, "qing帮我看看 ");
                input.replace_text_in_range(None, "请", window, cx);
                assert_eq!(input.text, "请帮我看看 ");
                let mut server_body = "帮我看看 ".to_owned();
                for (op, body) in &input.journal.as_ref().unwrap().pending {
                    let DraftEdit::Replace { start, end, insert, .. } = *op else {
                        panic!("expected Replace op");
                    };
                    assert_eq!(insert, body.len());
                    server_body.replace_range(start..end, body);
                }
                assert_eq!(server_body, "请帮我看看 ");
            })
            .unwrap();
    }
}
