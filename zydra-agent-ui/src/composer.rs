// SPDX-License-Identifier: AGPL-3.0-only
//! The message you're writing, in the prompt box and the side chat: one
//! line that grows to six as it wraps. Enter sends; Shift+Enter (with the
//! Kitty keyboard protocol) and Ctrl+J add a line; the arrows, Home and End
//! move by grapheme; Backspace, Delete, Ctrl+W (a word) and Ctrl+U (all)
//! delete. Pasted text keeps its newlines.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use zydra_proto::input::{Key, KeyAction, mods};

/// The longest message, in bytes.
const MAX_BYTES: usize = 64 * 1024;
/// Lines shown at most; the rest scrolls with the cursor.
pub const MAX_LINES: usize = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Changed,
    /// Enter on a message that isn't blank.
    Send(String),
    Unchanged,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Composer {
    text: String,
    /// A byte offset on a grapheme boundary.
    cursor: usize,
}

impl Composer {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret: a byte offset into [`Self::text`], on a grapheme's edge.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor].grapheme_indices(true).next_back().map_or(0, |(at, _)| at)
    }

    fn next(&self) -> usize {
        self.text[self.cursor..].graphemes(true).next().map_or(self.cursor, |grapheme| self.cursor + grapheme.len())
    }

    /// Typed or pasted text at the cursor. Controls but newline and tab
    /// are dropped; a tab becomes spaces.
    pub fn insert(&mut self, text: &str) -> Edit {
        let clean: String = text.replace("\r\n", "\n").replace('\r', "\n").replace('\t', "    ").chars().filter(|char| *char == '\n' || !char.is_control()).collect();
        if clean.is_empty() || self.text.len() + clean.len() > MAX_BYTES {
            return Edit::Unchanged;
        }
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
        Edit::Changed
    }

    pub fn key(&mut self, key: &Key) -> Edit {
        if key.action == KeyAction::Release {
            return Edit::Unchanged;
        }
        let ctrl = key.mods & mods::CTRL != 0;
        let alt = key.mods & mods::ALT != 0;
        match key.key.as_str() {
            "Enter" if key.mods & (mods::SHIFT | mods::CTRL | mods::ALT) != 0 => self.insert("\n"),
            "Enter" => {
                if self.is_empty() {
                    return Edit::Unchanged;
                }
                self.cursor = 0;
                Edit::Send(std::mem::take(&mut self.text).trim().to_owned())
            }
            "j" | "J" if ctrl && !alt => self.insert("\n"),
            "Backspace" if self.cursor > 0 => {
                let at = if ctrl || alt { self.word_start() } else { self.previous() };
                self.text.replace_range(at..self.cursor, "");
                self.cursor = at;
                Edit::Changed
            }
            "w" | "W" if ctrl && !alt && self.cursor > 0 => {
                let at = self.word_start();
                self.text.replace_range(at..self.cursor, "");
                self.cursor = at;
                Edit::Changed
            }
            "u" | "U" if ctrl && !alt => {
                self.text.clear();
                self.cursor = 0;
                Edit::Changed
            }
            "Delete" if self.cursor < self.text.len() => {
                let end = self.next();
                self.text.replace_range(self.cursor..end, "");
                Edit::Changed
            }
            "ArrowLeft" if !alt => self.go(self.previous()),
            "ArrowRight" if !alt => self.go(self.next()),
            "Home" => self.go(self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1)),
            "End" => self.go(self.text[self.cursor..].find('\n').map_or(self.text.len(), |at| self.cursor + at)),
            "a" | "A" if ctrl && !alt => self.go(self.text[..self.cursor].rfind('\n').map_or(0, |at| at + 1)),
            "e" | "E" if ctrl && !alt => self.go(self.text[self.cursor..].find('\n').map_or(self.text.len(), |at| self.cursor + at)),
            _ if !ctrl && !alt && !key.text.is_empty() => self.insert(&key.text),
            _ => Edit::Unchanged,
        }
    }

    fn go(&mut self, at: usize) -> Edit {
        if at == self.cursor {
            return Edit::Unchanged;
        }
        self.cursor = at;
        Edit::Changed
    }

    fn word_start(&self) -> usize {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end();
        trimmed.rfind(char::is_whitespace).map_or(0, |at| at + 1)
    }

    /// The text wrapped to `width` columns, and the cursor's (column, line)
    /// in it.
    pub fn layout(&self, width: u16) -> (Vec<String>, (u16, usize)) {
        let width = usize::from(width.max(2));
        let mut lines = vec![String::new()];
        let mut used = 0;
        let mut cursor = (0, 0);
        let mut at = 0;
        for grapheme in self.text.graphemes(true) {
            if at == self.cursor {
                cursor = (used as u16, lines.len() - 1);
            }
            at += grapheme.len();
            if grapheme == "\n" {
                lines.push(String::new());
                used = 0;
                continue;
            }
            let columns = grapheme.width();
            if used + columns > width {
                lines.push(String::new());
                used = 0;
            }
            lines.last_mut().expect("a line").push_str(grapheme);
            used += columns;
        }
        if at == self.cursor {
            if used >= width {
                lines.push(String::new());
                used = 0;
            }
            cursor = (used as u16, lines.len() - 1);
        }
        (lines, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, mods: u8) -> Key {
        let text = if name.chars().count() == 1 && mods & (mods::CTRL | mods::ALT) == 0 { name.to_owned() } else { String::new() };
        Key { key: name.into(), code: String::new(), mods, text, action: KeyAction::Press }
    }

    #[test]
    fn enter_sends_and_shift_enter_and_ctrl_j_add_lines() {
        let mut composer = Composer::default();
        assert_eq!(composer.key(&key("Enter", 0)), Edit::Unchanged, "nothing to send");
        for char in "why".chars() {
            composer.key(&key(&char.to_string(), 0));
        }
        composer.key(&key("Enter", mods::SHIFT));
        composer.insert("does it\tfail");
        composer.key(&key("j", mods::CTRL));
        composer.key(&key("Backspace", 0));
        assert_eq!(composer.text(), "why\ndoes it    fail");
        assert_eq!(composer.key(&key("Enter", 0)), Edit::Send("why\ndoes it    fail".into()));
        assert!(composer.text().is_empty());
    }

    #[test]
    fn controls_never_reach_the_message_and_the_layout_wraps_at_the_width() {
        let mut composer = Composer::default();
        composer.insert("ab\u{1B}[2Jcd\u{7}ef");
        assert_eq!(composer.text(), "ab[2Jcdef");
        composer.key(&key("u", mods::CTRL));
        composer.insert("0123456789");
        let (lines, cursor) = composer.layout(4);
        assert_eq!(lines, ["0123", "4567", "89"]);
        assert_eq!(cursor, (2, 2));
        composer.key(&key("Home", 0));
        assert_eq!(composer.layout(4).1, (0, 0));
        composer.key(&key("ArrowRight", 0));
        composer.key(&key("w", mods::CTRL));
        assert_eq!(composer.text(), "123456789");
    }
}
