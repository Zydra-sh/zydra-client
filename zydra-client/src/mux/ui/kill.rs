// SPDX-License-Identifier: AGPL-3.0-only
//! Alt+Q's question, as the cloud desktop asks it (the guest's
//! `OverlayState::ConfirmKill`, `widgets::kill_dialog`): "Kill NAME?", "The
//! app closes and its unsaved work is lost.", Cancel and Kill, Kill focused.
//! Left, Right and Tab move the focus; Enter does the focused action (Enter
//! on Cancel cancels); y kills, n and Esc cancel; a click on an action does
//! it. Tiling draws the guest's dialog (the action band split edge to edge,
//! the focused action filled, Enter's keycap on it); Cosmoja its card (the
//! actions as pills at the bottom right).

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;
use zydra_desktop_paint::cells::{CellRow, CellStyle, GraphicCell, over};
use zydra_desktop_paint::palette::text_on;
use zydra_layout::cosmoja::LayoutMode;
use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction};
use zydra_proto::scene::{Decoration, HitTarget, ModelButton, ModelKind, Panel, PanelKind, PanelModel, Role, TargetRole, Tone};
use zydra_proto::Rect;

use super::menu::{Action, Outcome};
use super::paint::PanelColors;
use super::{Surface, View};
use crate::render::cell_rows;

/// The question's panel id.
pub const KILL_PANEL: u32 = 5;

/// The guest's dialog measures (`ui/widgets.rs`).
const BODY: &str = "The app closes and its unsaved work is lost.";
const PADDING: u16 = 4;
const MIN_WIDTH: u16 = 44;
const NAME_COLUMNS: u16 = 32;
const HEIGHT: u16 = 7;
const ACTION_ROWS: u16 = 3;
const CARD_ACTION_ROWS: u16 = 2;
const PILL_PADDING: u16 = 2;
const PILL_GAP: u16 = 1;
/// The guest's `PICKER_MIN_WIDTH` and `MARGIN`.
const NARROWEST: u16 = 24;
const MARGIN: u16 = 1;
/// The guest's focused action fill and pill corner (`FOCUS_ALPHA`,
/// `SELECTION_RADIUS`).
const FOCUS_ALPHA: u8 = 64;
const PILL_RADIUS: u8 = 4;
const CANCEL: usize = 0;
const KILL: usize = 1;

/// The open question about window `handle`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KillDialog {
    pub handle: u32,
    name: String,
    /// The focused action: [`CANCEL`] or [`KILL`].
    focused: usize,
}

/// The short name a dialog calls an app by: its program, else its window
/// title, elided so the title stays one line (`dialog_app_name`).
fn short_name(program: &str, title: &str) -> String {
    let name = [program, title].into_iter().map(str::trim).find(|name| !name.is_empty()).unwrap_or("app");
    if name.width() <= usize::from(NAME_COLUMNS) {
        return name.to_owned();
    }
    let mut short = String::new();
    let mut used = 0;
    for grapheme in name.graphemes(true) {
        used += grapheme.width();
        if used >= usize::from(NAME_COLUMNS) {
            break;
        }
        short.push_str(grapheme);
    }
    short.push('\u{2026}');
    short
}

impl KillDialog {
    /// The question about window `handle`, Kill focused (the Kill key asked).
    pub fn new(handle: u32, program: &str, title: &str) -> Self {
        Self { handle, name: short_name(program, title), focused: KILL }
    }

    fn title(&self) -> String {
        format!("Kill {}?", self.name)
    }

    fn answer(&self, kill: bool) -> Outcome {
        if kill { Outcome::Act(Action::Kill(self.handle)) } else { Outcome::Closed }
    }

    pub fn key(&mut self, key: &Key) -> Outcome {
        if key.action == KeyAction::Release {
            return Outcome::Ignored;
        }
        match key.key.as_str() {
            "Enter" => self.answer(self.focused == KILL),
            "Escape" => Outcome::Closed,
            "ArrowLeft" if key.mods == 0 => self.focus(CANCEL),
            "ArrowRight" if key.mods == 0 => self.focus(KILL),
            "Tab" => self.focus(if self.focused == KILL { CANCEL } else { KILL }),
            "y" | "Y" if key.mods & !zydra_proto::input::mods::SHIFT == 0 => self.answer(true),
            "n" | "N" if key.mods & !zydra_proto::input::mods::SHIFT == 0 => Outcome::Closed,
            _ => Outcome::Ignored,
        }
    }

    fn focus(&mut self, action: usize) -> Outcome {
        if self.focused == action {
            return Outcome::Redraw;
        }
        self.focused = action;
        Outcome::Redraw
    }

    /// A click on action `action` (its index, as the targets name them).
    pub fn action(&mut self, action: u32) -> Outcome {
        match action as usize {
            CANCEL => Outcome::Closed,
            KILL => self.answer(true),
            _ => Outcome::Ignored,
        }
    }

    /// A press outside the question cancels it; nothing reaches the windows.
    pub fn pointer(&mut self, pointer: &Pointer, view: &View) -> Outcome {
        let rect = self.rect(view);
        let (col, row) = (i32::from(pointer.pos.col), i32::from(pointer.pos.row));
        let inside = (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&row);
        match pointer.action {
            PointerAction::Press if !inside && pointer.button != Button::None => Outcome::Closed,
            _ => Outcome::Ignored,
        }
    }

    /// The guest's `kill_rect`: as wide as its text and padding, at least
    /// 44 columns, at most half the screen; 7 rows; centred.
    fn rect(&self, view: &View) -> Rect {
        let screen = view.screen;
        let content = self.title().width().max(BODY.width()).min(usize::from(u16::MAX)) as u16;
        let available = screen.cols.saturating_sub(MARGIN * 2);
        let limit = (screen.cols / 2).max(NARROWEST.min(available)).min(available);
        let width = content.saturating_add(2 * PADDING).max(MIN_WIDTH).min(limit);
        let height = HEIGHT.min(screen.rows.saturating_sub(MARGIN * 2)).max(1);
        Rect { left: i32::from(screen.cols.saturating_sub(width) / 2), top: i32::from(screen.rows.saturating_sub(height) / 2), width, height }
    }

    pub fn surface(&self, view: &View) -> Surface {
        let colors = PanelColors::new(&view.theme);
        let rect = self.rect(view);
        let (width, height) = (rect.width, rect.height);
        let cosmoja = view.layout == LayoutMode::Cosmoja;
        let plain = colors.plain(colors.text);
        let blank = || {
            let mut row = CellRow::default();
            row.spaces(width, plain);
            row
        };
        let mut rows: Vec<CellRow> = (0..height).map(|_| blank()).collect();
        let text_width = width.saturating_sub(2 * PADDING);
        let mut line = |index: u16, text: &str, style: CellStyle| {
            let Some(row) = rows.get_mut(usize::from(index)) else { return };
            let mut cells = CellRow::default();
            cells.spaces(PADDING, plain);
            cells.text_elided(text, style, text_width);
            cells.spaces(width.saturating_sub(cells.width()), plain);
            *row = cells;
        };
        let [r, g, b] = colors.text;
        let body = over([r, g, b, 180], colors.base);
        line(1, &self.title(), CellStyle { bold: true, ..plain });
        line(2, BODY, colors.plain(body));
        let actions: [(&str, &[&str], Tone); 2] = [("Cancel", &["esc"], Tone::PLAIN), ("Kill", &[], Tone::DANGER)];
        let mut targets = Vec::new();
        let mut roles = Vec::new();
        let mut decorations = Vec::new();
        let role = |index: usize, tone: Tone| match tone {
            Tone::DANGER => Role::DANGER,
            _ if index == self.focused => Role::DEFAULT,
            _ => Role::CANCEL,
        };
        if cosmoja {
            // Cosmoja's card: pills one column apart, ending PADDING in
            // from the right, on the card's second-last row.
            let row = height.saturating_sub(CARD_ACTION_ROWS);
            let spans: Vec<u16> = actions.iter().map(|(label, ..)| label.width() as u16 + 2 * PILL_PADDING).collect();
            let mut left = width.saturating_sub(PADDING + spans.iter().sum::<u16>() + PILL_GAP * (spans.len() as u16 - 1));
            let mut cells = CellRow::default();
            cells.spaces(left, plain);
            for (index, ((label, _, tone), span)) in actions.iter().zip(spans).enumerate() {
                let focused = index == self.focused;
                let fill = match (focused, *tone) {
                    (false, _) => colors.keycap.face,
                    (true, Tone::DANGER) => [colors.danger[0], colors.danger[1], colors.danger[2], 255],
                    (true, _) => [colors.accent[0], colors.accent[1], colors.accent[2], 255],
                };
                let ink = match (focused, *tone) {
                    (true, Tone::DANGER) => text_on(colors.danger, colors.base),
                    (true, _) => text_on(colors.accent, colors.base),
                    (false, Tone::DANGER) => colors.danger,
                    (false, _) => colors.text,
                };
                let area = Rect { left: i32::from(left), top: i32::from(row), width: span, height: 1 };
                decorations.push(Decoration::Fill { rect: area, color: fill, radius: PILL_RADIUS });
                let style = CellStyle { bold: focused, fill: Some(fill), ..CellStyle::plain(ink, over(fill, colors.base)) };
                cells.spaces(PILL_PADDING, style);
                cells.text(label, style, span - 2 * PILL_PADDING);
                cells.spaces(PILL_PADDING, style);
                if index + 1 < actions.len() {
                    cells.spaces(PILL_GAP, plain);
                }
                targets.push(HitTarget { rect: area, action: index as u32 });
                roles.push(TargetRole { action: index as u32, role: role(index, *tone) });
                left += span + PILL_GAP;
            }
            cells.spaces(width.saturating_sub(cells.width()), plain);
            rows[usize::from(row)] = cells;
        } else {
            // Tiling: the band along the bottom, the actions in equal
            // spans, a hairline over it and between them.
            let band = height.saturating_sub(ACTION_ROWS);
            decorations.push(Decoration::Edge { row: band, left: 0, right: width, color: colors.hairline });
            let edge = |index: usize| (u32::from(width) * index as u32 / actions.len() as u32) as u16;
            let mut label_row = CellRow::default();
            for (index, (label, keys, tone)) in actions.iter().enumerate() {
                let (left, right) = (edge(index), edge(index + 1));
                let area = Rect { left: i32::from(left), top: i32::from(band), width: right - left, height: ACTION_ROWS };
                let focused = index == self.focused;
                let [r, g, b] = if *tone == Tone::DANGER { colors.danger } else { colors.accent };
                let fill = [r, g, b, FOCUS_ALPHA];
                if focused {
                    decorations.push(Decoration::Selection { rect: area, tone: *tone, pressed: false });
                }
                targets.push(HitTarget { rect: area, action: index as u32 });
                roles.push(TargetRole { action: index as u32, role: role(index, *tone) });
                let bg = if focused { over(fill, colors.base) } else { colors.base };
                let ground = CellStyle { fill: focused.then_some(fill), ..CellStyle::plain(colors.text, bg) };
                let mut keys: Vec<&str> = keys.to_vec();
                if focused {
                    keys.push("\u{21B5}");
                }
                let keys_width: u16 = keys.iter().map(|key| key.width() as u16 + 2).sum();
                let label_width = (label.width() as u16).min((right - left).saturating_sub(keys_width + 3));
                let start = left + (right - left).saturating_sub(label_width + 1 + keys_width) / 2;
                // Red still warns on an unfocused Kill; the accent is the
                // highlight's colour, so a focused Cancel reads in it.
                let fg = match (focused, *tone) {
                    (false, Tone::PLAIN) => colors.text,
                    (_, tone) => colors.tone(tone),
                };
                label_row.spaces(start - label_row.width(), ground);
                label_row.text(label, CellStyle { bold: focused, fg, ..ground }, label_width);
                label_row.spaces(1, ground);
                for key in &keys {
                    label_row.graphic(GraphicCell::keycap(key, colors.keycap, CellStyle { fg: colors.muted, ..ground }));
                }
                label_row.spaces(right.saturating_sub(label_row.width()), ground);
                // The band's other rows take the action's ground too.
                for row in [band, band + 2] {
                    let Some(cells) = rows.get_mut(usize::from(row)) else { continue };
                    if index == 0 {
                        *cells = CellRow::default();
                    }
                    cells.spaces(right - left, ground);
                }
            }
            decorations.push(Decoration::Seam { col: edge(1), top: band, bottom: height, color: colors.hairline });
            if let Some(cells) = rows.get_mut(usize::from(band + ACTION_ROWS / 2)) {
                *cells = label_row;
            }
        }
        let mut detail = cell_rows::detail(KILL_PANEL, &rows, colors.tint, colors.base, None, roles);
        // The focused action's ground is its selection (Tiling) or its pill
        // (Cosmoja), not a fill per cell row.
        detail.decorations.retain(|decoration| !matches!(decoration, Decoration::Fill { radius: 0, .. }));
        detail.decorations.extend(decorations);
        let panel = Panel {
            id: KILL_PANEL,
            kind: PanelKind::DIALOG,
            rect,
            rows: rows.iter().map(cell_rows::row).collect(),
            targets: targets.clone(),
            selected: Some(self.focused as u32),
            caret: None,
            glass: true,
        };
        let model = PanelModel {
            panel: KILL_PANEL,
            kind: ModelKind::DIALOG,
            title: self.title(),
            body: vec![BODY.to_owned()],
            entries: Vec::new(),
            buttons: actions.iter().enumerate().map(|(index, (label, _, tone))| ModelButton { action: index as u32, label: (*label).to_owned(), role: role(index, *tone) }).collect(),
        };
        Surface { panel, detail, model: Some(model) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::input::mods;

    fn key(name: &str) -> Key {
        Key { key: name.into(), code: String::new(), mods: 0, text: String::new(), action: KeyAction::Press }
    }

    fn view(layout: LayoutMode) -> View<'static> {
        View { rows: &[], active_row: 0, layout, screen: zydra_proto::Screen { cols: 147, rows: 37, cell_width: 13, cell_height: 29 }, theme: zydra_desktop_paint::palette::Colors::DEFAULT, now_unix: 0, boxy: false }
    }

    #[test]
    fn alt_q_asks_with_kill_focused_and_the_clouds_keys_answer() {
        let mut dialog = KillDialog::new(7, "emacsclient", "scratch");
        assert_eq!(dialog.title(), "Kill emacsclient?");
        assert_eq!(dialog.key(&key("Enter")), Outcome::Act(Action::Kill(7)));
        assert_eq!(dialog.key(&key("ArrowLeft")), Outcome::Redraw);
        // Enter on Cancel cancels.
        assert_eq!(dialog.key(&key("Enter")), Outcome::Closed);
        assert_eq!(dialog.key(&key("Tab")), Outcome::Redraw);
        assert_eq!(dialog.focused, KILL);
        assert_eq!(dialog.key(&key("Escape")), Outcome::Closed);
        assert_eq!(dialog.key(&key("y")), Outcome::Act(Action::Kill(7)));
        assert_eq!(dialog.key(&key("n")), Outcome::Closed);
        assert_eq!(dialog.key(&Key { mods: mods::ALT, ..key("y") }), Outcome::Ignored, "a chord is the desktop's");
        assert_eq!(dialog.key(&Key { action: KeyAction::Release, ..key("Enter") }), Outcome::Ignored);
        assert_eq!(dialog.action(0), Outcome::Closed);
        assert_eq!(dialog.action(1), Outcome::Act(Action::Kill(7)));
    }

    #[test]
    fn the_dialog_is_the_guests_in_tiling_and_a_card_in_cosmoja() {
        let dialog = KillDialog::new(7, "", "A very long window title that goes on and on and on");
        assert!(dialog.name.ends_with('\u{2026}') && dialog.name.width() <= usize::from(NAME_COLUMNS));
        for layout in [LayoutMode::Tiling, LayoutMode::Cosmoja] {
            let surface = dialog.surface(&view(layout));
            let rect = surface.panel.rect;
            assert_eq!((rect.width, rect.height), (BODY.width() as u16 + 2 * PADDING, HEIGHT), "{layout:?}");
            assert_eq!(rect.left, i32::from((147 - rect.width) / 2));
            assert_eq!(surface.panel.kind, PanelKind::DIALOG);
            assert_eq!(surface.panel.targets.len(), 2);
            let text = crate::mux::ui::list::text(&surface.panel);
            assert!(text[1].trim_start().starts_with("Kill A very long"), "{text:?}");
            assert_eq!(text[2].trim(), BODY);
            let model = surface.model.unwrap();
            assert_eq!(model.kind, ModelKind::DIALOG);
            assert_eq!(model.buttons.iter().map(|button| button.label.as_str()).collect::<Vec<_>>(), ["Cancel", "Kill"]);
            assert_eq!(model.buttons[1].role, Role::DANGER);
            let selection = surface.detail.decorations.iter().any(|decoration| matches!(decoration, Decoration::Selection { tone: Tone::DANGER, .. }));
            assert_eq!(selection, layout == LayoutMode::Tiling, "Tiling marks the focused Kill as its selection");
        }
    }
}
