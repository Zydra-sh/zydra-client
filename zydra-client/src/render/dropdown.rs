// SPDX-License-Identifier: AGPL-3.0-only
//! Under Cosmoja the Zydra menu and its Settings pages hang under the top
//! bar's Zydra item as a drop-down, drawn from the panel's model
//! (`PANEL_MODEL`), as `ssh zydra.sh` draws them on the owner's terminal
//! (the guest's `ui/menu/dropdown.rs`) and the web app on its page
//! (`frontend/src/app/cosmoja/menus.ts`): one column of single-spaced rows,
//! each an icon, the label and its muted note, a value, a switch or a check
//! mark, the shortcut's chips right-aligned and a chevron on a row that
//! opens a page; hairlines between groups, a sub-page's title first, and on
//! the Zydra menu "Continue on your phone", whose code shows beside the
//! menu while the pointer is on the row or the code.
//!
//! The guest drops down only for the owner's own terminal
//! (`Ribbon::cosmoja_cards`); a viewer that draws the desktop itself gets
//! the classic panel with its model and draws the menu from the model, as
//! the web app does. The classic panel's rows and targets are then not
//! drawn: a click on a row sends the panel's action for it, keys go to the
//! guest, and the highlight follows `Panel::selected`. The Zydra menu on
//! its GitHub page stays the classic panel: its model has the items only,
//! not the flow's words left of them.

use std::sync::Arc;

use unicode_width::UnicodeWidthStr;
use zydra_proto::cosmoja::LayoutMode;
use zydra_proto::scene::{Check, Decoration, EntryKind, ModelEntry, ModelKind, Panel, PanelDetail, PanelKind, PanelModel, Tone};
use zydra_proto::{Rect, Row};

use super::panels::symbol_text;
use super::theme::{mix, over};
use super::{Colors, View, place_cursor, text};
use crate::frame::{Cell, CellText, Frame, Hit, Mark, Rgb, Shape};
use crate::qr::Code;

/// Columns the drop-down takes, as the guest's: room for the longest row
/// of any page.
const WIDTH: u16 = 46;
/// The chevron on a row that opens a page.
const CHEVRON: &str = "\u{203A}";
/// The keyboard's highlight: the accent at the guest's `SELECT_ALPHA`
/// over the menu's ground.
const SELECT_ALPHA: u8 = 64;
/// The phone row's label, as the guest's drop-down writes it.
const PHONE: &str = "Continue on your phone";
/// `zydra_proto::scene::Symbol::PHONE`.
const PHONE_SYMBOL: u16 = 8;

/// One row of the drop-down.
enum Line<'a> {
    Title(&'a str),
    /// The typed filter of a menu the client runs, `/` first.
    Filter(&'a str),
    Rule,
    Heading(&'a ModelEntry),
    Item(&'a ModelEntry),
    Phone,
}

/// `panel`'s model when it shows as the drop-down ([`drops`]).
pub fn model<'a>(view: &'a View, panel: &Panel) -> Option<&'a PanelModel> {
    view.mirror.model(panel.id).filter(|model| drops(view, panel, model))
}

/// Whether `panel` with `model` shows as the drop-down: under Cosmoja, the
/// Zydra menu or a Settings page with a menu's model, not on GitHub's page.
pub fn drops(view: &View, panel: &Panel, model: &PanelModel) -> bool {
    view.mirror.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA)
        && (panel.kind == PanelKind::MENU || panel.kind == PanelKind::SETTINGS)
        && model.kind == ModelKind::MENU
        && !links_github(panel, model)
}

/// Draws `panel` as the drop-down from `model`; false when the screen has
/// no room for it (the classic panel shows then). `filter`, the typed
/// filter of a menu the client runs, takes the title's row (the first row
/// when the page has no title) with the caret after it.
pub fn draw(frame: &mut Frame, view: &View, colors: &Colors, panel: &Panel, model: &PanelModel, detail: Option<&PanelDetail>, filter: Option<&str>) -> bool {
    let qr = detail.and_then(|detail| {
        detail.decorations.iter().find_map(|decoration| match decoration {
            Decoration::Qr { rect, span, modules } => Some((*rect, *span, modules.as_slice())),
            _ => None,
        })
    });
    let mut lines = Vec::new();
    if let Some(filter) = filter {
        lines.push(Line::Filter(filter));
    } else if qr.is_none() && !model.title.is_empty() {
        lines.push(Line::Title(&model.title));
    }
    for entry in &model.entries {
        lines.push(match entry.kind {
            EntryKind::SEPARATOR => Line::Rule,
            EntryKind::HEADING => Line::Heading(entry),
            EntryKind::ITEM => Line::Item(entry),
            _ => continue,
        });
    }
    if qr.is_some() {
        // Before the hairline that leads to Restart, as the guest's.
        let at = lines.iter().position(|line| matches!(line, Line::Rule)).unwrap_or(lines.len());
        lines.insert(at, Line::Phone);
    }
    let screen = frame.screen;
    let width = WIDTH.min(screen.cols.saturating_sub(2));
    let height = (lines.len() as u16 + 2).min(screen.rows.saturating_sub(2));
    if width < 24 || height < 4 {
        return false;
    }
    let rect = Rect { left: 0, top: 1, width, height };
    let base = detail.map_or(colors.surface(), |detail| over(detail.base, colors.surface()));
    frame.fill(rect, &Cell::blank(colors.foreground, base));
    frame.panels.push((panel.id, rect));
    frame.hits.push(rect, Hit::Panel { panel: panel.id, action: None });
    let accent = colors.tone(Tone::ACCENT);
    let select = over([accent.r, accent.g, accent.b, SELECT_ALPHA], base);
    let pointer = view.ui.pointer().map(|(col, row)| (i32::from(col), i32::from(row)));
    let left = rect.left + 2;
    let mut phone_row = None;
    for (index, line) in lines.iter().enumerate().take(usize::from(height - 2)) {
        let row = rect.top + 1 + index as i32;
        let target = Rect { left: rect.left + 1, top: row, width: width - 2, height: 1 };
        let room = width.saturating_sub(4);
        match line {
            Line::Title(title) => {
                text(frame, title, left, row, room, colors.muted(), base, zydra_proto::attrs::BOLD);
            }
            Line::Filter(filter) => {
                let used = text(frame, filter, left, row, room, colors.foreground, base, 0);
                frame.cursor = place_cursor(frame, left + i32::from(used), row);
            }
            Line::Heading(entry) => {
                text(frame, &entry.label, left, row, room, colors.muted(), base, zydra_proto::attrs::BOLD);
            }
            Line::Rule => {
                let hairline = mix(colors.foreground, base, 1, 5);
                for col in rect.left + 1..rect.left + i32::from(width) - 1 {
                    text(frame, "\u{2500}", col, row, 1, hairline, base, 0);
                }
            }
            Line::Item(entry) => {
                let bg = if panel.selected == Some(entry.action) { select } else { base };
                frame.fill(target, &Cell::blank(colors.foreground, bg));
                if entry.enabled {
                    frame.hits.push(target, Hit::Panel { panel: panel.id, action: Some(entry.action) });
                }
                item(frame, colors, panel.id, entry, target, bg, view.painted);
            }
            Line::Phone => {
                phone_row = Some(row);
                let entry = ModelEntry { kind: EntryKind::ITEM, label: PHONE.into(), icon: zydra_proto::scene::Symbol(PHONE_SYMBOL), enabled: true, submenu: true, ..ModelEntry::default() };
                let lit = pointer.is_some_and(|(col, at)| at == row && (target.left..target.left + i32::from(target.width)).contains(&col));
                let bg = if lit { colors.raised() } else { base };
                frame.fill(target, &Cell::blank(colors.foreground, bg));
                item(frame, colors, panel.id, &entry, target, bg, view.painted);
            }
        }
    }
    if let (Some(row), Some((decoration, span, modules))) = (phone_row, qr) {
        let code = Code::from_wire(span, modules).map(Arc::new).or_else(|| view.phone.cloned());
        if let Some(code) = code {
            let words = phone_words(panel, decoration);
            flyout(frame, colors, panel.id, rect, row, &code, &words, base, pointer);
        }
    }
    true
}

/// One item row in `target`, on `bg`: from the right edge in, the chevron,
/// the chips, a check, a switch or a value; from the left the icon, the
/// label and its note. When `painted`, the chips' cells keep the row's
/// ground for the painter's pictures.
fn item(frame: &mut Frame, colors: &Colors, panel: u32, entry: &ModelEntry, target: Rect, bg: Rgb, painted: bool) {
    let row = target.top;
    let fg = match (entry.enabled, entry.tone) {
        (false, _) => colors.muted(),
        (true, Tone::DANGER) => colors.tone(Tone::DANGER),
        _ => colors.foreground,
    };
    let muted = mix(fg, bg, 3, 5);
    let mut right = target.left + i32::from(target.width) - 1;
    if entry.submenu {
        right -= 1;
        text(frame, CHEVRON, right, row, 1, muted, bg, 0);
        right -= 1;
    }
    let chips: i32 = entry.shortcut.iter().map(|key| key.width() as i32 + 2).sum();
    if chips != 0 {
        right -= chips;
        let chip = if painted { bg } else { mix(colors.foreground, bg, 1, 6) };
        let mut col = right;
        for key in &entry.shortcut {
            let cells = key.width() as u16 + 2;
            text(frame, &format!(" {key} "), col, row, cells, colors.foreground, chip, 0);
            frame.marks.push(Mark { cells: Rect { left: col, top: row, width: cells, height: 1 }, panel, shape: Shape::Keycap(key.clone()) });
            col += i32::from(cells);
        }
        right -= 1;
    }
    if entry.check == Check::CHOSEN {
        right -= 1;
        text(frame, "\u{2713}", right, row, 1, colors.tone(Tone::ACCENT), bg, 0);
        right -= 1;
    } else if entry.check == Check::ON || entry.check == Check::OFF {
        // A switch: the knob at the end it is set to.
        right -= 2;
        let (glyphs, ink) = if entry.check == Check::ON { ("\u{2501}\u{25CF}", colors.tone(Tone::ACCENT)) } else { ("\u{25CF}\u{2501}", muted) };
        text(frame, glyphs, right, row, 2, ink, bg, 0);
        right -= 1;
    } else if !entry.value.is_empty() {
        let width = (entry.value.width() as i32).min(right - (target.left + 14)).max(0);
        right -= width;
        text(frame, &entry.value, right, row, width as u16, muted, bg, 0);
        right -= 1;
    }
    let mut col = target.left + 1;
    let icon = match (entry.icon.0, entry.image) {
        (0, 0) => None,
        (0, image) => Some(("@ ", Shape::Image { image, round: true })),
        (symbol, _) => Some((symbol_text(symbol), Shape::Symbol(symbol))),
    };
    if let Some((substitute, shape)) = icon {
        text(frame, substitute, col, row, 2, fg, bg, 0);
        frame.marks.push(Mark { cells: Rect { left: col, top: row, width: 2, height: 1 }, panel, shape });
        col += 3;
    }
    let room = (right - col).max(0) as u16;
    let used = text(frame, &entry.label, col, row, room, fg, bg, 0);
    if !entry.note.is_empty() && used + 4 < room {
        text(frame, &entry.note, col + i32::from(used) + 1, row, room - used - 1, muted, bg, 0);
    }
}

/// The phone's code beside the drop-down, with the guest's words under
/// it, while the pointer is on the phone row (`row`) or on the code.
#[allow(clippy::too_many_arguments)]
fn flyout(frame: &mut Frame, colors: &Colors, panel: u32, menu: Rect, row: i32, code: &Arc<Code>, words: &[String], base: Rgb, pointer: Option<(i32, i32)>) {
    let screen = frame.screen;
    let (code_cols, code_rows) = code.text_size();
    let words_width = words.iter().map(|line| line.width() as u16).max().unwrap_or(0);
    let width = code_cols.max(words_width) + 4;
    let height = code_rows + words.len() as u16 + 3;
    let left = (menu.left + i32::from(menu.width) + 1).min(i32::from(screen.cols) - i32::from(width)).max(0);
    let top = (row - i32::from(code_rows) / 2).min(i32::from(screen.rows) - i32::from(height)).max(1);
    let rect = Rect { left, top, width, height };
    let inside = |rect: Rect, (col, at): (i32, i32)| (rect.left..rect.left + i32::from(rect.width)).contains(&col) && (rect.top..rect.top + i32::from(rect.height)).contains(&at);
    let on_row = |(col, at): (i32, i32)| at == row && (menu.left..menu.left + i32::from(menu.width)).contains(&col);
    if !pointer.is_some_and(|pointer| on_row(pointer) || inside(rect, pointer)) {
        return;
    }
    frame.fill(rect, &Cell::blank(colors.foreground, base));
    frame.panels.push((panel, rect));
    frame.hits.push(rect, Hit::Panel { panel, action: None });
    let code_left = left + i32::from((width - code_cols) / 2);
    let (dark, light) = (Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 255, g: 255, b: 255 });
    for line in 0..code_rows {
        for (offset, glyph) in code.text_row(line).enumerate() {
            if let Some(cell) = frame.cell_mut(code_left + offset as i32, top + 1 + i32::from(line)) {
                *cell = Cell { text: CellText::new(glyph), fg: dark, bg: light, attrs: 0, link: None };
            }
        }
    }
    frame.marks.push(Mark { cells: Rect { left: code_left, top: top + 1, width: code_cols, height: code_rows }, panel, shape: Shape::Qr(code.clone()) });
    for (index, line) in words.iter().enumerate() {
        let (fg, attrs) = if index == 0 { (colors.foreground, zydra_proto::attrs::BOLD) } else { (colors.muted(), 0) };
        let cells = line.width() as u16;
        text(frame, line, left + i32::from((width - cells) / 2), top + 2 + i32::from(code_rows) + index as i32, cells, fg, base, attrs);
    }
}

/// A row's text, a column per character.
fn row_text(row: &Row) -> Vec<char> {
    row.runs.iter().flat_map(|run| run.text.chars()).collect()
}

/// The words the guest writes under its code in the classic panel: the
/// rows below the code, left of the items, less the key hints' last row.
fn phone_words(panel: &Panel, code: Rect) -> Vec<String> {
    let column = panel.targets.iter().map(|target| target.rect.left).min().unwrap_or(i32::from(panel.rect.width)).max(0) as usize;
    let from = usize::try_from(code.top + i32::from(code.height)).unwrap_or(0);
    let to = panel.rows.len().saturating_sub(1);
    panel
        .rows
        .get(from..to.max(from))
        .unwrap_or_default()
        .iter()
        .map(|row| row_text(row).into_iter().take(column).collect::<String>().trim().to_owned())
        .filter(|line| !line.is_empty())
        .take(3)
        .collect()
}

/// The Zydra menu on its GitHub page (the guest's `draw_github`): left of
/// its items the guest writes the flow's words, which the model lacks.
fn links_github(panel: &Panel, model: &PanelModel) -> bool {
    let items: Vec<u32> = model.entries.iter().filter(|entry| entry.kind == EntryKind::ITEM).map(|entry| entry.action).collect();
    let Some(column) = panel.targets.iter().filter(|target| items.contains(&target.action)).map(|target| target.rect.left).min() else {
        return false;
    };
    let column = column.max(0) as usize;
    panel.rows.iter().any(|row| row_text(row).into_iter().take(column).collect::<String>().to_lowercase().contains("github"))
}
