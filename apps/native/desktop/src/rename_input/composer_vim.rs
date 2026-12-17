//! Optional modal editing for the chat draft. The normal editor still
//! owns grapheme boundaries, composition, scrolling and the undo journal.
//! Never change native key maps, global preferences or other text fields.
use super::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    Off,
    Insert,
    Normal,
    Delete,
    Change,
}

impl Mode {
    pub(crate) fn toggle(&mut self) {
        *self = if *self == Self::Off {
            Self::Insert
        } else {
            Self::Off
        };
    }

    pub(crate) fn handle(
        &mut self,
        edit: &mut RenameInput,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<RenameInput>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if *self == Self::Off || edit.document_read_only() || edit.composing() {
            return false;
        }
        if mods.platform || mods.alt || mods.function {
            return false;
        }
        if mods.control {
            if *self == Self::Normal && key == "r" {
                edit.restore_history(true, cx);
                return true;
            }
            return false;
        }
        let at = edit.cursor();
        let start = edit.line_start(at);
        let end = edit.line_end(at);
        if key == "escape" {
            if *self == Self::Insert && at > start {
                edit.move_to(edit.previous(at), false, cx);
            } else {
                edit.move_to(at, false, cx);
            }
            *self = Self::Normal;
            return true;
        }
        if *self == Self::Insert {
            return false;
        }
        let shifted = mods.shift;
        let pending = std::mem::replace(self, Self::Normal);
        if !edit.selection.is_empty() {
            if matches!(key, "x" | "d" | "c" | "s") {
                edit.replace(edit.selection.clone(), "", false, cx);
                if matches!(key, "c" | "s") {
                    *self = Self::Insert;
                }
                return true;
            }
            edit.move_to(at, false, cx);
        }
        let last = if end > start {
            edit.previous(end)
        } else {
            start
        };
        let to = match key {
            "h" | "left" | "backspace" => edit.previous(at).max(start),
            "l" | "right" | "space" => edit.next(at).min(end),
            "0" | "home" => start,
            "$" | "end" => end,
            "4" if shifted => end,
            "w" => edit.next_word(at, true),
            "b" => edit.previous_word(at),
            "e" => edit.next_word(at, false),
            "j" | "k" | "up" | "down" => {
                let mut movement = event.clone();
                movement.keystroke.key = if matches!(key, "j" | "down") {
                    "down"
                } else {
                    "up"
                }
                .into();
                edit.key(&movement, window, cx);
                return true;
            }
            "d" | "c" if shifted => {
                if at < end {
                    edit.replace(at..end, "", false, cx);
                }
                if key == "c" {
                    *self = Self::Insert;
                }
                return true;
            }
            "d" | "c" => {
                let op = if key == "d" {
                    Self::Delete
                } else {
                    Self::Change
                };
                if pending != op {
                    *self = op;
                } else if op == Self::Change {
                    edit.replace(start..end, "", false, cx);
                    *self = Self::Insert;
                } else {
                    let line = if end < edit.text.len() {
                        start..edit.next(end)
                    } else {
                        edit.previous(start)..end
                    };
                    if !line.is_empty() {
                        edit.replace(line, "", false, cx);
                    }
                }
                return true;
            }
            "i" | "a" => {
                let pos = match (key, shifted) {
                    ("a", true) => end,
                    ("a", false) => edit.next(at).min(end),
                    (_, true) => start,
                    _ => at,
                };
                edit.move_to(pos, false, cx);
                *self = Self::Insert;
                return true;
            }
            "o" => {
                let line = if shifted { start } else { end };
                let newline = if edit.text.contains("\r\n") {
                    "\r\n"
                } else {
                    "\n"
                };
                edit.replace(line..line, newline, false, cx);
                if shifted {
                    edit.move_to(line, false, cx);
                }
                *self = Self::Insert;
                return true;
            }
            "x" | "delete" | "s" => {
                let range = if shifted {
                    edit.previous(at).max(start)..at
                } else {
                    at..edit.next(at).min(end)
                };
                if !range.is_empty() {
                    edit.replace(range, "", false, cx);
                }
                if key == "s" {
                    *self = Self::Insert;
                }
                return true;
            }
            "u" => {
                edit.restore_history(false, cx);
                return true;
            }
            "/" if edit.text.is_empty() => {
                *self = Self::Insert;
                return false;
            }
            _ => return true,
        };
        if matches!(pending, Self::Change | Self::Delete) {
            if at != to {
                edit.replace(at.min(to)..at.max(to), "", false, cx);
            }
            if pending == Self::Change {
                *self = Self::Insert;
            }
        } else {
            let pos = if key == "e" && to > 0 {
                edit.previous(to)
            } else if to == end {
                last
            } else {
                to
            };
            edit.move_to(pos, false, cx);
        }
        true
    }
}
