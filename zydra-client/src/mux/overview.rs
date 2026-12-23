// SPDX-License-Identifier: AGPL-3.0-only
//! Alt+Space's overview on the local desktop, as the guest's
//! `ui/overview.rs` runs it: Alt+Space (or Alt+O) opens it on the focused
//! window; the arrows, h/j/k/l and Alt+H/J/K/L move the selection
//! (sideways within a workspace; up and down within a stacked column first,
//! then to the nearest workspace with windows); Tab goes to the next card;
//! Enter or a click on a card goes to that window and closes it; Escape,
//! Alt+Escape, q and Alt+Space close it. Every other key is the overview's
//! and does nothing; no program sees a key while it is open.
//!
//! The client draws the cards from the scene (`render/overview.rs`), so the
//! selection moves over the cards it draws: [`cards`] is its layout of the
//! same windows on the same screen. The scene carries the selection as
//! `Rich::overview`; the key hint under the grid goes as a one-row panel on
//! the empty rows below the cards (the guest's `client_overview_rows`).

use zydra_desktop_paint::cells::CellRow;
use zydra_desktop_paint::palette::Colors;
use zydra_desktop_paint::status::{FooterColors, overview_hint};
use zydra_proto::input::{Key, KeyAction, mods};
use zydra_proto::scene::{Panel, PanelKind, Window, window_flags};
use zydra_proto::{Rect, Screen};
use zydra_term_input::keymap::Command;

use super::ui::{OVERVIEW_PANEL, Surface};
use crate::render::cell_rows;
use crate::render::overview::layout;

/// The open overview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Overview {
    /// The window the keyboard is on.
    pub selected: u32,
}

/// What a key did to the open overview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The overview took it; nothing changed.
    Captured,
    /// The selection moved.
    Moved,
    /// It closes, the focus where it was.
    Close,
    /// It closes and this window takes the focus.
    Open(u32),
}

/// A card as the client lays it out: its window, workspace row and its
/// title row and card on the screen, before panning (a pan moves every
/// card alike, so it changes no step).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Card {
    handle: u32,
    row: u32,
    rect: Rect,
}

/// The screen area the client lays the cards out in: above the status bar.
fn area(screen: Screen) -> (i32, i32) {
    (i32::from(screen.cols), i32::from(screen.rows.saturating_sub(1)).max(1))
}

/// The cards the client draws for these scene windows, in their order.
fn cards(windows: &[Window], screen: Screen) -> Vec<Card> {
    // A pane's pictures (`OVERLAY`) are part of its card, not cards.
    let base: Vec<(u32, Rect, bool)> = windows
        .iter()
        .filter(|window| window.flags & window_flags::OVERLAY == 0)
        .map(|window| (window.handle, window.place.chrome.map_or(window.place.rect, |chrome| chrome.tile), window.flags & window_flags::TITLE_ONLY != 0))
        .filter(|(_, rect, _)| rect.width > 0 && rect.height > 0)
        .collect();
    layout(&base, area(screen))
        .into_iter()
        .filter_map(|slot| {
            let window = windows.iter().find(|window| window.handle == slot.handle)?;
            Some(Card { handle: slot.handle, row: window.place.workspace, rect: slot.rect })
        })
        .collect()
}

/// Twice a card's centre, so halves stay whole.
fn centre(rect: Rect) -> (i32, i32) {
    (rect.left * 2 + i32::from(rect.width), rect.top * 2 + i32::from(rect.height))
}

fn overlaps(a: Rect, b: Rect) -> bool {
    a.left < b.left + i32::from(b.width) && b.left < a.left + i32::from(a.width)
}

/// The window the selection moves to from `selected` (the guest's `step`):
/// sideways within its workspace; up and down within a stacked column
/// first, then to the nearest workspace that has windows, at the closest
/// column.
fn step(cards: &[Card], selected: u32, dx: i8, dy: i8) -> Option<u32> {
    let current = cards.iter().find(|card| card.handle == selected)?;
    let (x, y) = centre(current.rect);
    if dy == 0 {
        let side = i32::from(dx);
        return cards
            .iter()
            .filter(|card| card.row == current.row && (centre(card.rect).0 - x) * side > 0)
            .min_by_key(|card| ((centre(card.rect).0 - x).abs(), (centre(card.rect).1 - y).abs()))
            .map(|card| card.handle);
    }
    let side = i64::from(dy);
    if let Some(stacked) = cards
        .iter()
        .filter(|card| card.row == current.row && overlaps(card.rect, current.rect) && i64::from(centre(card.rect).1 - y) * side > 0)
        .min_by_key(|card| (centre(card.rect).1 - y).abs())
    {
        return Some(stacked.handle);
    }
    let row = cards
        .iter()
        .map(|card| card.row)
        .filter(|row| (i64::from(*row) - i64::from(current.row)) * side > 0)
        .min_by_key(|row| (i64::from(*row) - i64::from(current.row)).abs())?;
    cards
        .iter()
        .filter(|card| card.row == row)
        .min_by_key(|card| ((centre(card.rect).0 - x).abs(), card.rect.top))
        .map(|card| card.handle)
}

impl Overview {
    /// The overview on `focused`, or the first card; None without windows.
    pub fn open(windows: &[Window], screen: Screen, focused: Option<u32>) -> Option<Self> {
        let cards = cards(windows, screen);
        let selected = focused.filter(|focused| cards.iter().any(|card| card.handle == *focused)).or_else(|| cards.first().map(|card| card.handle))?;
        Some(Self { selected })
    }

    /// Keeps the overview on a window it shows after the windows changed
    /// (the guest's `refit_overview`): a selection whose window is gone
    /// moves to `focused` or the first card. False when none is left: the
    /// overview closes.
    pub fn refit(&mut self, windows: &[Window], screen: Screen, focused: Option<u32>) -> bool {
        let cards = cards(windows, screen);
        if cards.iter().any(|card| card.handle == self.selected) {
            return true;
        }
        match focused.filter(|focused| cards.iter().any(|card| card.handle == *focused)).or_else(|| cards.first().map(|card| card.handle)) {
            Some(selected) => {
                self.selected = selected;
                true
            }
            None => false,
        }
    }

    /// A key while the overview is open; `command` is the desktop command
    /// its chord runs, if any (a press or a repeat).
    pub fn key(&mut self, key: &Key, command: Option<Command>, windows: &[Window], screen: Screen) -> Outcome {
        if key.action == KeyAction::Release {
            return Outcome::Captured;
        }
        let plain = key.mods == 0;
        let direction = match (command, key.key.as_str()) {
            // The overview's own key closes it; its repeats do nothing.
            (Some(Command::Overview), _) if key.action == KeyAction::Press => return Outcome::Close,
            (Some(Command::Overview), _) => return Outcome::Captured,
            (Some(Command::FocusLeft), _) => Some((-1, 0)),
            (Some(Command::FocusRight), _) => Some((1, 0)),
            (Some(Command::WorkspaceUp), _) => Some((0, -1)),
            (Some(Command::WorkspaceDown), _) => Some((0, 1)),
            (_, "ArrowLeft" | "h") if plain => Some((-1, 0)),
            (_, "ArrowRight" | "l") if plain => Some((1, 0)),
            (_, "ArrowUp" | "k") if plain => Some((0, -1)),
            (_, "ArrowDown" | "j") if plain => Some((0, 1)),
            _ => None,
        };
        if let Some((dx, dy)) = direction {
            return match step(&cards(windows, screen), self.selected, dx, dy) {
                Some(next) => {
                    self.selected = next;
                    Outcome::Moved
                }
                None => Outcome::Captured,
            };
        }
        match key.key.as_str() {
            "Escape" if key.mods & !mods::ALT == 0 => Outcome::Close,
            "q" if plain => Outcome::Close,
            "Enter" if plain => Outcome::Open(self.selected),
            "Tab" if plain => {
                let cards = cards(windows, screen);
                let Some(index) = cards.iter().position(|card| card.handle == self.selected) else { return Outcome::Captured };
                let next = cards[(index + 1) % cards.len()].handle;
                if next == self.selected {
                    return Outcome::Captured;
                }
                self.selected = next;
                Outcome::Moved
            }
            _ => Outcome::Captured,
        }
    }
}

/// The key hint under the grid (`overview_hint`), as a panel on the middle
/// of the empty rows below the cards, centred, on the canvas with no glass.
/// None when the cards leave no row free or the screen is too narrow for it.
pub fn hint(windows: &[Window], screen: Screen, theme: &Colors) -> Option<Surface> {
    let (cols, rows) = area(screen);
    let bottom = cards(windows, screen).iter().map(|card| card.rect.top + i32::from(card.rect.height)).max().unwrap_or(0).max(0);
    if bottom >= rows {
        return None;
    }
    let row = bottom + (rows - bottom - 1) / 2;
    let colors = FooterColors::on_canvas(theme);
    let hint = overview_hint(screen.cols, &colors);
    if hint.width() == 0 || i32::from(hint.width()) > cols {
        return None;
    }
    let mut line = CellRow::default();
    line.spaces((screen.cols - hint.width()) / 2, colors.plain(colors.text));
    line.append(hint);
    let [red, green, blue] = theme.canvas;
    let rows = std::slice::from_ref(&line);
    Some(Surface {
        panel: Panel {
            id: OVERVIEW_PANEL,
            kind: PanelKind::OVERVIEW,
            rect: Rect { left: 0, top: row, width: line.width(), height: 1 },
            rows: vec![cell_rows::row(&line)],
            targets: Vec::new(),
            selected: None,
            caret: None,
            glass: false,
        },
        detail: cell_rows::detail(OVERVIEW_PANEL, rows, [red, green, blue, 0], theme.canvas, None, Vec::new()),
        model: None,
    })
}

#[cfg(test)]
mod tests {
    use zydra_proto::scene::{Chrome, Content, Place};

    use super::*;

    const SCREEN: Screen = Screen { cols: 120, rows: 40, cell_width: 10, cell_height: 20 };

    /// A Tiling window with its tile on the screen.
    fn window(handle: u32, workspace: u32, column: u32, tile: Rect) -> Window {
        Window {
            handle,
            id: format!("local-{handle}"),
            app: "terminal".into(),
            title: format!("window {handle}"),
            place: Place { rect: tile, workspace, column, stack: 0, chrome: Some(Chrome { tile, corners: 0, separator: false, accent: 0 }) },
            flags: 0,
            content: Content::Cells { pane: handle },
        }
    }

    fn tile(left: i32, top: i32) -> Rect {
        Rect { left, top, width: 58, height: 38 }
    }

    /// Three windows side by side on the first workspace, one on the second.
    fn windows() -> Vec<Window> {
        vec![window(1, 0, 0, tile(1, 1)), window(2, 0, 1, tile(60, 1)), window(3, 0, 2, tile(119, 1)), window(4, 1, 0, tile(60, 40))]
    }

    fn key(name: &str, mods: u8) -> Key {
        Key { key: name.into(), code: String::new(), mods, text: String::new(), action: KeyAction::Press }
    }

    #[test]
    fn it_opens_on_the_focused_window_else_the_first_and_not_without_windows() {
        assert_eq!(Overview::open(&windows(), SCREEN, Some(2)), Some(Overview { selected: 2 }));
        assert_eq!(Overview::open(&windows(), SCREEN, None), Some(Overview { selected: 1 }));
        assert_eq!(Overview::open(&windows(), SCREEN, Some(9)), Some(Overview { selected: 1 }));
        assert_eq!(Overview::open(&[], SCREEN, None), None);
    }

    #[test]
    fn arrows_hjkl_and_alt_keys_move_the_selection_as_the_guests_step() {
        let windows = windows();
        let mut overview = Overview { selected: 1 };
        assert_eq!(overview.key(&key("ArrowRight", 0), None, &windows, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 2);
        assert_eq!(overview.key(&key("l", 0), None, &windows, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 3);
        // Nothing further right: the selection stays.
        assert_eq!(overview.key(&key("ArrowRight", 0), None, &windows, SCREEN), Outcome::Captured);
        assert_eq!(overview.selected, 3);
        // Down goes to the next workspace's closest window.
        assert_eq!(overview.key(&key("j", 0), None, &windows, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 4);
        assert_eq!(overview.key(&key("ArrowUp", 0), None, &windows, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 2);
        // The desktop's own focus keys move it too.
        assert_eq!(overview.key(&key("h", mods::ALT), Some(Command::FocusLeft), &windows, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 1);
        assert_eq!(overview.key(&key("j", mods::ALT), Some(Command::WorkspaceDown), &windows, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 4);
        // Tab goes round the cards.
        assert_eq!(overview.key(&key("Tab", 0), None, &windows, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 1);
    }

    #[test]
    fn a_stacked_column_moves_up_and_down_before_the_workspaces() {
        let half = |top| Rect { left: 1, top, width: 58, height: 18 };
        let mut stacked = vec![window(1, 0, 0, half(1)), window(2, 0, 0, half(21)), window(3, 1, 0, tile(1, 40))];
        stacked[1].place.stack = 1;
        let mut overview = Overview { selected: 1 };
        assert_eq!(overview.key(&key("ArrowDown", 0), None, &stacked, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 2);
        assert_eq!(overview.key(&key("ArrowDown", 0), None, &stacked, SCREEN), Outcome::Moved);
        assert_eq!(overview.selected, 3);
    }

    #[test]
    fn enter_opens_the_selection_and_escape_q_and_alt_space_close() {
        let windows = windows();
        let mut overview = Overview { selected: 3 };
        assert_eq!(overview.key(&key("Enter", 0), None, &windows, SCREEN), Outcome::Open(3));
        for (name, mods, command) in [("Escape", 0, None), ("Escape", mods::ALT, None), ("q", 0, None), (" ", mods::ALT, Some(Command::Overview))] {
            assert_eq!(overview.key(&key(name, mods), command, &windows, SCREEN), Outcome::Close, "{name} {mods}");
        }
        // Holding Alt+Space does not close and open it over and over.
        let repeat = Key { action: KeyAction::Repeat, ..key(" ", mods::ALT) };
        assert_eq!(overview.key(&repeat, Some(Command::Overview), &windows, SCREEN), Outcome::Captured);
        // Anything else is the overview's and does nothing; releases too.
        for name in ["x", "Backspace", "1"] {
            assert_eq!(overview.key(&key(name, 0), None, &windows, SCREEN), Outcome::Captured, "{name}");
        }
        assert_eq!(overview.key(&key("Enter", mods::CTRL), None, &windows, SCREEN), Outcome::Captured);
        let release = Key { action: KeyAction::Release, ..key("Enter", 0) };
        assert_eq!(overview.key(&release, None, &windows, SCREEN), Outcome::Captured);
        assert_eq!(overview.selected, 3);
    }

    #[test]
    fn a_closed_selection_moves_to_the_focus_and_no_window_closes_it() {
        let mut windows = windows();
        let mut overview = Overview { selected: 3 };
        windows.retain(|window| window.handle != 3);
        assert!(overview.refit(&windows, SCREEN, Some(2)));
        assert_eq!(overview.selected, 2);
        windows.retain(|window| window.handle != 2);
        assert!(overview.refit(&windows, SCREEN, None));
        assert_eq!(overview.selected, 1);
        assert!(!overview.refit(&[], SCREEN, None));
    }

    #[test]
    fn the_hint_sits_centred_on_a_free_row_below_the_cards() {
        let windows = windows();
        let surface = hint(&windows, SCREEN, &Colors::DEFAULT).unwrap();
        let bottom = cards(&windows, SCREEN).iter().map(|card| card.rect.top + i32::from(card.rect.height)).max().unwrap();
        let rect = surface.panel.rect;
        assert!(rect.top >= bottom && rect.top < i32::from(SCREEN.rows - 1), "{rect:?} below {bottom}");
        assert_eq!((surface.panel.kind, rect.height, surface.panel.glass), (PanelKind::OVERVIEW, 1, false));
        let text: String = surface.panel.rows[0].runs.iter().map(|run| run.text.as_str()).collect();
        assert!(text.contains("select") && text.contains("open") && text.contains("close"), "{text:?}");
        let lead = text.chars().take_while(|char| *char == ' ').count();
        let used = text.trim_start().chars().count();
        assert!(lead.abs_diff(usize::from(SCREEN.cols) - lead - used) <= 1, "centred: {text:?}");
        // A screen too narrow for the keys gets none.
        assert!(hint(&windows, Screen { cols: 20, ..SCREEN }, &Colors::DEFAULT).is_none());
    }
}
