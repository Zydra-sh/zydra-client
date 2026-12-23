// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja on a terminal without graphics: the same layout in box
//! characters. A window's title bar is its top row, `╭● ● ● ── title ──╮`
//! on the title colour; the dock is one centred row of names with a `•`
//! after running ones; the snap zone is a box outline in the accent. The
//! top bar is the same row the graphics tier shows.
#[cfg(test)]
use super::BUTTON_COLUMNS;
use super::{Look, TitleButton};
use crate::{
    cells::{CellRow, CellStyle},
    status::panel_base,
};
use std::ops::Range;

/// A window's title row, `width` columns.
pub fn title_row(width: u16, title: &str, focused: bool, hovered: Option<TitleButton>, look: &Look) -> CellRow {
    title_row_with(width, title, focused, hovered, false, look)
}

/// [`title_row`], with the Ask chevron two columns in from the right where
/// `ask` and the row has room for it clear of the buttons:
/// `╭● ● ● ── title ── ❯╮`.
pub fn title_row_with(width: u16, title: &str, focused: bool, hovered: Option<TitleButton>, ask: bool, look: &Look) -> CellRow {
    let bg = if focused { look.title_focused } else { look.title_unfocused };
    let line = if focused { over_rgb(look.border_focused, bg) } else { over_rgb(look.border, bg) };
    let rule = CellStyle::plain(line, bg);
    let mut row = CellRow::default();
    if width < 8 {
        row.spaces(width, rule);
        return row;
    }
    // The buttons on the columns the guest hit-tests: `╭● ● ●`.
    row.text("\u{256D}", rule, 1);
    for (index, button) in TitleButton::ALL.into_iter().enumerate() {
        let color = match (focused || hovered.is_some(), button) {
            (false, _) => look.button_idle,
            (true, TitleButton::Close) => look.close,
            (true, TitleButton::Minimise) => look.minimise,
            (true, TitleButton::Maximise | TitleButton::Ask) => look.maximise,
        };
        let glyph = match (hovered, button) {
            (Some(_), TitleButton::Close) => "\u{2715}",
            (Some(_), TitleButton::Minimise) => "\u{2212}",
            (Some(_), TitleButton::Maximise) => "+",
            (Some(_), TitleButton::Ask) | (None, _) => "\u{25CF}",
        };
        row.text(glyph, CellStyle { bold: hovered == Some(button), ..CellStyle::plain(color, bg) }, 1);
        if index < 2 {
            row.spaces(1, rule);
        }
    }
    row.spaces(1, rule);
    let ask = ask && width > super::BUTTON_COLUMNS[2] as u16 + 1 + super::ASK_FROM_RIGHT as u16;
    let chevron = if ask { super::ASK_FROM_RIGHT as u16 } else { 0 };
    // The title centred on the row, with a space each side, between rules.
    let room = width.saturating_sub(row.width() + 3 + chevron);
    let mut name = CellRow::default();
    let text = CellStyle::plain(if focused { look.text } else { look.muted }, bg);
    if room >= 3 {
        name.spaces(1, text);
        name.text_elided(title, text, room - 2);
        name.spaces(1, text);
    }
    let start = (width.saturating_sub(name.width()) / 2).max(row.width() + 1);
    // Never past the row's end: the chevron and the corner keep their cells
    // (a narrow row was one cell too wide).
    let lead = start.saturating_sub(row.width()).min(width.saturating_sub(row.width() + name.width() + 1 + u16::from(ask)));
    rule_cells(&mut row, lead, rule);
    row.append(name);
    // The chevron (one cell) right before the corner.
    let tail = width.saturating_sub(row.width() + 1 + u16::from(ask));
    rule_cells(&mut row, tail, rule);
    if ask {
        let lit = hovered == Some(TitleButton::Ask);
        let color = if focused || lit { look.text } else { look.muted };
        row.text(crate::status::ASK_MARK, CellStyle { bold: lit, ..CellStyle::plain(color, bg) }, 1);
    }
    row.text("\u{256E}", rule, 1);
    row
}

fn rule_cells(row: &mut CellRow, count: u16, style: CellStyle) {
    for _ in 0..count {
        row.text("\u{2500}", style, 1);
    }
}

fn over_rgb(color: [u8; 4], base: [u8; 3]) -> [u8; 3] {
    crate::cells::over(color, base)
}

/// One item of the dock's text row.
#[derive(Clone, Copy, Debug)]
pub struct TextDockItem<'a> {
    pub label: &'a str,
    pub running: bool,
    pub focused: bool,
    /// Starts a new group: a `│` goes before it.
    pub group_start: bool,
}

/// The longest name the dock row shows before eliding.
const DOCK_NAME_COLUMNS: u16 = 14;

/// The dock as one row of `cols` columns, centred on the panel's colour,
/// and each item's columns. Items that do not fit are left out from the
/// end, the last item (the launcher) kept.
pub fn dock_row(cols: u16, items: &[TextDockItem<'_>], hover: Option<usize>, look: &Look) -> (CellRow, Vec<Option<Range<u16>>>) {
    let base = panel_base(look.canvas);
    let plain = CellStyle::plain(look.text, base);
    let entry = |item: &TextDockItem<'_>, lit: bool| {
        let mut cells = CellRow::default();
        let style = if lit { CellStyle { bold: true, ..CellStyle::plain(look.accent, base) } } else { plain };
        cells.text_elided(item.label, style, DOCK_NAME_COLUMNS);
        if item.running {
            let dot = CellStyle::plain(if item.focused { look.accent } else { look.muted }, base);
            cells.text("\u{2022}", dot, 1);
        }
        cells
    };
    let mut entries: Vec<(usize, CellRow)> = items.iter().enumerate().map(|(index, item)| (index, entry(item, hover == Some(index)))).collect();
    let width = |entries: &[(usize, CellRow)]| -> u16 {
        entries.iter().enumerate().map(|(position, (index, cells))| {
            let separator = if position == 0 { 0 } else if items[*index].group_start { 5 } else { 2 };
            cells.width() + separator
        }).sum::<u16>() + 2
    };
    while entries.len() > 1 && width(&entries) > cols {
        entries.remove(entries.len() - 2);
    }
    let total = width(&entries).min(cols);
    let mut row = CellRow::default();
    let outside = CellStyle::plain(look.text, look.canvas);
    row.spaces(cols.saturating_sub(total) / 2, outside);
    row.spaces(1, plain);
    let mut ranges = vec![None; items.len()];
    for (position, (index, cells)) in entries.into_iter().enumerate() {
        if position != 0 {
            if items[index].group_start {
                row.spaces(2, plain);
                row.text("\u{2502}", CellStyle::plain(look.muted, base), 1);
                row.spaces(2, plain);
            } else {
                row.spaces(2, plain);
            }
        }
        let start = row.width();
        let room = cols.saturating_sub(start + 1);
        if cells.width() > room {
            break;
        }
        row.append(cells);
        ranges[index] = Some(start..row.width());
    }
    if row.width() < cols {
        row.spaces(1, plain);
    }
    row.spaces(cols.saturating_sub(row.width()), outside);
    (row, ranges)
}

/// The snap zone's outline as rows of cells: `(row offset, column offset,
/// cells)` relative to the zone's top-left cell, for a zone `cols` x
/// `rows` cells. Only the edge cells are given; the zone's inside keeps
/// what is there.
pub fn snap_outline(cols: u16, rows: u16, look: &Look) -> Vec<(u16, u16, CellRow)> {
    let style = CellStyle { bold: true, ..CellStyle::plain(look.accent, look.canvas) };
    if cols < 2 || rows < 2 {
        return Vec::new();
    }
    let line = |left: &str, right: &str| {
        let mut row = CellRow::default();
        row.text(left, style, 1);
        rule_cells(&mut row, cols - 2, style);
        row.text(right, style, 1);
        row
    };
    let mut cells = vec![(0, 0, line("\u{256D}", "\u{256E}"))];
    for offset in 1..rows - 1 {
        for column in [0, cols - 1] {
            let mut side = CellRow::default();
            side.text("\u{2502}", style, 1);
            cells.push((offset, column, side));
        }
    }
    cells.push((rows - 1, 0, line("\u{2570}", "\u{256F}")));
    cells
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Colors;

    #[test]
    fn title_row_has_buttons_title_and_rules() {
        let look = Look::new(&Colors::DEFAULT);
        let row = title_row(40, "hermes chat", true, None, &look);
        assert_eq!(row.width(), 40);
        let text = row.substitute_text();
        assert!(text.starts_with("\u{256D}\u{25CF} \u{25CF} \u{25CF} \u{2500}"), "{text:?}");
        assert!(text.ends_with("\u{2500}\u{256E}"), "{text:?}");
        let at = text.chars().position(|c| c == 'h').unwrap();
        assert!((at as i32 + 6 - 20).abs() <= 2, "the title is centred: {text:?}");
        for column in BUTTON_COLUMNS {
            assert_eq!(text.chars().nth(column as usize), Some('\u{25CF}'));
        }
        let colours: Vec<_> = row.positioned().filter(|(column, _)| BUTTON_COLUMNS.contains(&u32::from(*column))).map(|(_, cell)| cell.style().fg).collect();
        assert_eq!(colours, vec![look.close, look.minimise, look.maximise]);
    }

    /// The Ask chevron sits on the column the hit test gives it, two in from
    /// the right, with the title still centred and the row whole; a narrow
    /// row leaves it out.
    #[test]
    fn the_ask_chevron_sits_where_the_hit_test_finds_it() {
        let look = Look::new(&Colors::DEFAULT);
        let row = title_row_with(40, "hermes chat", true, None, true, &look);
        assert_eq!(row.width(), 40);
        let text: Vec<char> = row.substitute_text().chars().collect();
        assert_eq!(text[40 - super::super::ASK_FROM_RIGHT as usize], '\u{276F}', "{text:?}");
        assert_eq!(text[39], '\u{256E}');
        assert!(text.contains(&'h'));
        assert_eq!(title_row_with(8, "t", true, None, true, &look).substitute_text().chars().filter(|c| *c == '\u{276F}').count(), 0);
        assert_eq!(title_row_with(9, "t", true, None, true, &look).width(), 9);
        assert_eq!(title_row_with(8, "t", true, None, true, &look).width(), 8);
    }

    #[test]
    fn hovered_title_row_shows_glyphs_and_narrow_rows_stay_whole() {
        let look = Look::new(&Colors::DEFAULT);
        let row = title_row(30, "x", false, Some(TitleButton::Close), &look);
        assert!(row.substitute_text().contains('\u{2715}'));
        assert_eq!(title_row(12, "a long title here", true, None, &look).width(), 12);
        assert_eq!(title_row(5, "t", true, None, &look).width(), 5);
    }

    #[test]
    fn dock_row_is_centred_and_drops_items_before_the_launcher() {
        let look = Look::new(&Colors::DEFAULT);
        let items = [
            TextDockItem { label: "Terminal", running: true, focused: false, group_start: false },
            TextDockItem { label: "Firefox", running: false, focused: false, group_start: false },
            TextDockItem { label: "Hermes Agent", running: true, focused: true, group_start: true },
            TextDockItem { label: "Apps", running: false, focused: false, group_start: true },
        ];
        let (row, ranges) = dock_row(80, &items, Some(0), &look);
        assert_eq!(row.width(), 80);
        let text = row.substitute_text();
        assert!(text.contains("Terminal\u{2022}  Firefox  \u{2502}  Hermes Agent\u{2022}  \u{2502}  Apps"), "{text:?}");
        assert!(ranges.iter().all(Option::is_some));
        let (narrow, ranges) = dock_row(26, &items, None, &look);
        assert_eq!(narrow.width(), 26);
        assert!(ranges[3].is_some(), "the launcher stays: {:?}", narrow.substitute_text());
        assert!(ranges[2].is_none());
    }

    #[test]
    fn snap_outline_draws_only_the_edges() {
        let look = Look::new(&Colors::DEFAULT);
        let cells = snap_outline(10, 4, &look);
        assert_eq!(cells.first().unwrap().2.substitute_text(), "\u{256D}────────\u{256E}");
        assert_eq!(cells.last().unwrap().2.substitute_text(), "\u{2570}────────\u{256F}");
        assert_eq!(cells.len(), 2 + 2 * 2);
    }
}
