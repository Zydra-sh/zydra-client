// SPDX-License-Identifier: AGPL-3.0-only
//! The workspace name editor in the status bar's segment (Alt+E or a click
//! on the workspace's name), as the guest's `ui/workspace_editor.rs`: it
//! opens with the whole name selected, so typing replaces it; the arrows,
//! Home and End move the cursor by grapheme; Enter keeps a name that is not
//! blank, Escape keeps the old one.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use zydra_desktop_paint::status::{EditorView, FooterEditor};
use zydra_proto::input::{Key, KeyAction, mods};

/// The longest name, in bytes (the guest's).
const MAX_NAME_BYTES: usize = 256;

/// What a key or text did to the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Changed,
    /// Enter on a name that is not blank: keep [`WorkspaceEditor::name`].
    Commit,
    Cancel,
    Unchanged,
}

/// Byte positions always fall on extended grapheme boundaries. `row` is the
/// workspace row it renames: a move to another row ends it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceEditor {
    pub row: usize,
    text: String,
    cursor: usize,
    selected: bool,
}

impl WorkspaceEditor {
    pub fn new(row: usize, name: &str) -> Self {
        let mut text = String::new();
        for grapheme in name.graphemes(true) {
            if text.len() + grapheme.len() > MAX_NAME_BYTES {
                break;
            }
            if !grapheme.chars().any(char::is_control) {
                text.push_str(grapheme);
            }
        }
        Self { row, cursor: text.len(), text, selected: true }
    }

    pub fn name(&self) -> &str {
        self.text.trim()
    }

    fn previous(&self) -> usize {
        self.text[..self.cursor].grapheme_indices(true).next_back().map_or(0, |(at, _)| at)
    }

    fn next(&self) -> usize {
        self.text[self.cursor..].graphemes(true).next().map_or(self.cursor, |grapheme| self.cursor + grapheme.len())
    }

    fn replace_selection(&mut self) {
        if self.selected {
            self.text.clear();
            self.cursor = 0;
            self.selected = false;
        }
    }

    /// Typed or pasted text at the cursor, over the selection.
    pub fn text(&mut self, text: &str) -> Edit {
        if text.is_empty() || text.chars().any(char::is_control) {
            return Edit::Unchanged;
        }
        let base = if self.selected { 0 } else { self.text.len() };
        if base + text.len() > MAX_NAME_BYTES {
            return Edit::Unchanged;
        }
        self.replace_selection();
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
        // A combining character can join the following grapheme.
        self.cursor = self.text.grapheme_indices(true).map(|(at, _)| at).find(|at| *at >= self.cursor).unwrap_or(self.text.len());
        Edit::Changed
    }

    pub fn key(&mut self, key: &Key) -> Edit {
        if key.action == KeyAction::Release {
            return Edit::Unchanged;
        }
        let ctrl = key.mods & mods::CTRL != 0;
        match key.key.as_str() {
            "ArrowLeft" | "ArrowRight" | "Home" | "End" => {
                let home = key.key == "Home";
                let end = key.key == "End";
                let left = key.key == "ArrowLeft";
                self.cursor = if home || (left && self.selected) {
                    0
                } else if end || (!left && self.selected) {
                    self.text.len()
                } else if left {
                    self.previous()
                } else {
                    self.next()
                };
                self.selected = false;
                Edit::Changed
            }
            "a" if ctrl => self.key(&Key { key: "Home".into(), mods: 0, ..key.clone() }),
            "e" if ctrl => self.key(&Key { key: "End".into(), mods: 0, ..key.clone() }),
            "Delete" => {
                if self.selected {
                    self.replace_selection();
                } else {
                    let next = self.next();
                    self.text.replace_range(self.cursor..next, "");
                }
                Edit::Changed
            }
            "Backspace" => {
                if self.selected {
                    self.replace_selection();
                } else {
                    let start = self.previous();
                    self.text.replace_range(start..self.cursor, "");
                    self.cursor = start;
                }
                Edit::Changed
            }
            "Enter" if self.name().is_empty() => Edit::Unchanged,
            "Enter" => Edit::Commit,
            "Escape" => Edit::Cancel,
            _ if key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0 && !key.text.is_empty() => self.text(&key.text),
            _ => Edit::Unchanged,
        }
    }
}

impl FooterEditor for WorkspaceEditor {
    fn view(&self, cells: u16) -> EditorView<'_> {
        let budget = usize::from(cells.saturating_sub(1));
        let mut start = 0;
        while self.text[start..self.cursor].width() > budget {
            let Some(grapheme) = self.text[start..].graphemes(true).next() else { break };
            start += grapheme.len();
        }
        let mut end = start;
        let mut width = 0;
        for grapheme in self.text[start..].graphemes(true) {
            let next = grapheme.width();
            if width + next > budget {
                break;
            }
            width += next;
            end += grapheme.len();
        }
        EditorView { text: &self.text[start..end], selection: self.selected.then_some(0..width as u16), cursor: self.text[start..self.cursor].width().min(budget) as u16 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str) -> Key {
        let text = if name.chars().count() == 1 { name.to_owned() } else { String::new() };
        Key { key: name.into(), code: String::new(), mods: 0, text, action: KeyAction::Press }
    }

    #[test]
    fn typing_replaces_the_selected_name_and_enter_keeps_it() {
        let mut editor = WorkspaceEditor::new(0, "main");
        assert_eq!(editor.view(20).selection, Some(0..4));
        for letter in ["n", "o", "t", "e", "s"] {
            assert_eq!(editor.key(&key(letter)), Edit::Changed);
        }
        assert_eq!(editor.name(), "notes");
        assert_eq!(editor.view(20).cursor, 5);
        assert_eq!(editor.key(&key("Enter")), Edit::Commit);
        assert_eq!(editor.key(&key("Escape")), Edit::Cancel);
    }

    #[test]
    fn a_blank_name_is_not_kept_and_the_cursor_moves_by_grapheme() {
        let mut editor = WorkspaceEditor::new(0, "a👩‍💻e\u{301}");
        editor.key(&key("End"));
        editor.key(&key("Backspace"));
        assert_eq!(editor.name(), "a👩‍💻");
        editor.key(&key("ArrowLeft"));
        editor.key(&key("Delete"));
        assert_eq!(editor.name(), "a");
        editor.key(&key("Backspace"));
        assert_eq!(editor.name(), "");
        assert_eq!(editor.key(&key("Enter")), Edit::Unchanged, "a blank name stays open");
        assert_eq!(editor.text("\n"), Edit::Unchanged);
        assert_eq!(editor.text(&"x".repeat(257)), Edit::Unchanged);
    }

    #[test]
    fn the_view_keeps_the_cursor_in_its_cells() {
        let mut editor = WorkspaceEditor::new(0, "old");
        editor.text("界界界");
        let view = editor.view(4);
        assert_eq!((view.text, view.cursor), ("界", 2));
    }
}
