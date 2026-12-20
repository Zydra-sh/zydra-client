// SPDX-License-Identifier: AGPL-3.0-only
//! A menu page or the launcher as a panel, from its items: the rows of the
//! guest's menu column (icon, label, muted note, value, switch, key chips
//! on the right, the selection's tint), the key hints at the foot, centred
//! over the desktop; the launcher at the right edge as the guest's side
//! launcher. The same items go out as the panel's model.

use unicode_width::UnicodeWidthStr;
use zydra_desktop_paint::cells::{CellRow, CellStyle, GraphicCell, over};
use zydra_proto::scene::{Check, Decoration, EntryKind, Graphic, HitTarget, ModelEntry, ModelKind, Panel, PanelGraphic, PanelKind, PanelModel, Role, Symbol, TargetRole, Tone};
use zydra_proto::{CellPoint, Rect, Screen};

use super::Surface;
use zydra_desktop_paint::palette::Colors;

use super::paint::PanelColors;
use crate::render::cell_rows;

/// The panel's widths, as the guest's menu column takes them.
const MIN_WIDTH: u16 = 30;
const MAX_WIDTH: u16 = 64;
/// The side launcher's narrowest width and its empty field's hint (the
/// guest's `PICKER_MIN_WIDTH` and `EMPTY_HINT`).
const SIDE_MIN_WIDTH: u16 = 24;
const EMPTY_HINT: &str = "Type an app or a URL";

/// One page of items.
pub struct ListPage<'a> {
    pub id: u32,
    pub kind: PanelKind,
    /// Shown bold and muted on the first row; empty for none.
    pub title: &'a str,
    /// The launcher's search field, on the row after the title.
    pub query: Option<&'a str>,
    pub entries: &'a [ModelEntry],
    /// The selected item's action.
    pub selected: Option<u32>,
    /// The foot's key hints.
    pub hints: &'a [Hint<'a>],
    /// One line above the hints (the Keys page's "Press the new key ..."),
    /// in its tone; muted for `PLAIN`.
    pub message: Option<(&'a str, Tone)>,
    /// Muted text before the query in the field (`https://` under the
    /// launcher's browser tag).
    pub prefix: Option<&'a str>,
    /// The side launcher's filter chips on the rule under its field, as
    /// the guest's: an active one as a keycap, the others muted.
    pub chips: &'a [(&'a str, bool)],
    /// Paragraphs under the title (a card's words), wrapped to the panel;
    /// `\n` starts a new one.
    pub body: Option<&'a str>,
    /// A centred page's width when it wants more than the menu column's
    /// (a card with commands in it).
    pub width: Option<u16>,
}

impl<'a> ListPage<'a> {
    /// A page with no field, chips, body or width of its own.
    pub fn new(id: u32, kind: PanelKind, title: &'a str, entries: &'a [ModelEntry], selected: Option<u32>, hints: &'a [Hint<'a>]) -> Self {
        Self { id, kind, title, query: None, entries, selected, hints, message: None, prefix: None, chips: &[], body: None, width: None }
    }
}

/// One key hint at the foot: its keycaps and what it does.
pub type Hint<'a> = (&'a [&'a str], &'a str);

/// The hints of a list you move through: Enter opens, the arrows move,
/// Esc goes `back` ("back" or "close").
pub fn nav_hints(back: &str) -> [Hint<'_>; 3] {
    [(&["\u{21B5}"], "open"), (&["\u{2191}", "\u{2193}"], "move"), (&["esc"], back)]
}

/// The guest's two-column text for a symbol (`ui/panel.rs`).
pub fn substitute(symbol: Symbol) -> &'static str {
    match symbol {
        Symbol::APPS => "\u{25A6} ",
        Symbol::ACCOUNT => "@ ",
        Symbol::DOWNLOAD => "\u{2193} ",
        Symbol::GEAR => "\u{2261} ",
        Symbol::POWER => "\u{21BB} ",
        Symbol::EXIT => "\u{21E5} ",
        Symbol::SEARCH => "/ ",
        Symbol::FOLDER => "\u{25B8} ",
        Symbol::GLOBE => "\u{2295} ",
        Symbol::PLAY => "\u{25B6} ",
        _ => "  ",
    }
}

/// With `boxy` (Boxy tiles, owner 2026-12-20: "like legos") the page is a
/// square column flush with the screen's right edge, from the top row
/// down to the status bar, which it never covers.
pub fn surface(page: &ListPage<'_>, screen: Screen, theme: &Colors, boxy: bool) -> Surface {
    let colors = PanelColors::new(theme);
    // The launcher is the guest's side launcher (`picker_rect`): at the
    // screen's right edge, a third of it wide, as tall as the screen less a
    // margin, its query on the top row over a rule.
    let side = page.kind == PanelKind::LAUNCHER;
    let width = if side {
        let available = screen.cols.saturating_sub(2);
        (screen.cols / 3).max(SIDE_MIN_WIDTH.min(available)).min(available)
    } else {
        let widest = page.width.unwrap_or(MAX_WIDTH).max(MAX_WIDTH);
        screen.cols.saturating_sub(4).clamp(MIN_WIDTH, widest).min(screen.cols)
    };
    // A card's words: a blank row, then each paragraph wrapped, a blank
    // row between paragraphs.
    let body: Vec<String> = page.body.map(|body| wrap(body, width.saturating_sub(4))).unwrap_or_default();
    // Room above the status bar.
    let room = usize::from(screen.rows.saturating_sub(if boxy { 1 } else { 2 })).max(1);
    let head = usize::from(!page.title.is_empty()) + usize::from(page.query.is_some()) + usize::from(side) + body.len() + usize::from(!body.is_empty());
    let foot = 2;
    let fits = room.saturating_sub(head + foot).max(1);
    // The guest's menus give every item a blank row after it on a screen
    // with room for all of them so (its `pitch` of 2), and a blank top row;
    // a rule takes the blank row it stands in.
    let roomy = !side && room >= head + foot + 1 + 2 * page.entries.len();
    let selected_index = page.entries.iter().position(|entry| page.selected.is_some_and(|action| entry.action == action && entry.kind == EntryKind::ITEM));
    // The items shown: a window around the selection when they do not fit.
    let first = selected_index.map_or(0, |index| (index + 1).saturating_sub(fits));
    let shown = &page.entries[first.min(page.entries.len())..page.entries.len().min(first + fits)];

    let mut rows: Vec<CellRow> = Vec::new();
    let mut targets = Vec::new();
    let mut roles = Vec::new();
    let mut icons = Vec::new();
    let mut selection = None;
    let mut caret = None;
    // Rows holding a hairline rule: row, left, right.
    let mut rules: Vec<(u16, u16, u16)> = Vec::new();
    let plain = colors.plain(colors.text);
    if !page.title.is_empty() {
        let mut row = CellRow::default();
        row.spaces(1, plain);
        row.text_elided(page.title, CellStyle { bold: true, ..colors.plain(colors.muted) }, width - 2);
        row.spaces(width.saturating_sub(row.width()), plain);
        rows.push(row);
    }
    if let Some(query) = page.query {
        let mut row = CellRow::default();
        if side {
            // The guest's field: the search symbol, the query from column
            // 4, the muted hint while it is empty.
            row.spaces(1, plain);
            icons.push(PanelGraphic { row: rows.len() as u16, col: 1, cols: 2, rows: 1, graphic: Graphic::Icon { symbol: Symbol::SEARCH } });
            row.text(substitute(Symbol::SEARCH), colors.plain(colors.muted), 2);
            row.spaces(1, plain);
            let mut used = 0;
            if let Some(prefix) = page.prefix {
                used += row.text(prefix, colors.plain(colors.muted), width.saturating_sub(5));
            }
            used += row.text(query, plain, width.saturating_sub(5 + used));
            caret = Some(CellPoint { row: rows.len() as u16, col: 4 + used });
            if query.is_empty() && page.chips.is_empty() {
                row.spaces(1, plain);
                row.text_elided(EMPTY_HINT, colors.plain(colors.muted), width.saturating_sub(6));
            }
        } else {
            row.spaces(1, plain);
            row.text("/ ", colors.plain(colors.muted), 2);
            let used = row.text(query, plain, width.saturating_sub(4));
            caret = Some(CellPoint { row: rows.len() as u16, col: 3 + used });
        }
        row.spaces(width.saturating_sub(row.width()), plain);
        rows.push(row);
    }
    if !body.is_empty() {
        for line in std::iter::once("").chain(body.iter().map(String::as_str)) {
            let mut row = CellRow::default();
            row.spaces(2, plain);
            row.text(line, plain, width.saturating_sub(4));
            row.spaces(width.saturating_sub(row.width()), plain);
            rows.push(row);
        }
    }
    if side {
        // The rule under the field, broken by its chips (the guest's
        // `chips` on the rule).
        let mut row = CellRow::default();
        let index = rows.len() as u16;
        if page.chips.is_empty() {
            rules.push((index, 0, width));
        } else {
            row.spaces(2, plain);
            for (at, &(chip, active)) in page.chips.iter().enumerate() {
                if at > 0 {
                    row.spaces(1, plain);
                }
                let needed = chip.width() as u16 + if active { 2 } else { 0 };
                if row.width() + needed + 2 > width {
                    break;
                }
                if active {
                    row.graphic(GraphicCell::keycap(chip, colors.keycap, colors.plain(colors.muted)));
                } else {
                    row.text(chip, colors.plain(colors.muted), needed);
                }
            }
            rules.push((index, 0, 1));
            rules.push((index, (row.width() + 1).min(width), width));
        }
        row.spaces(width.saturating_sub(row.width()), plain);
        rows.push(row);
    }
    if roomy {
        let mut row = CellRow::default();
        row.spaces(width, plain);
        rows.push(row);
    }
    let mut after_item = false;
    for entry in shown {
        if roomy && after_item && entry.kind != EntryKind::SEPARATOR {
            let mut row = CellRow::default();
            row.spaces(width, plain);
            rows.push(row);
        }
        after_item = entry.kind == EntryKind::ITEM;
        let index = rows.len() as u16;
        let selected = selected_index.is_some() && page.selected == Some(entry.action) && entry.kind == EntryKind::ITEM;
        let bg = if selected { over(colors.select, colors.base) } else { colors.base };
        let style = |fg: [u8; 3]| CellStyle::plain(fg, bg);
        let mut row = CellRow::default();
        match entry.kind {
            // A hairline through a blank row, as the guest's `rule`; a
            // client draws it as a line of glyphs where it draws no glass.
            EntryKind::SEPARATOR => rules.push((index, 1, width.saturating_sub(1))),
            EntryKind::HEADING => {
                row.spaces(1, plain);
                row.text_elided(&entry.label, CellStyle { bold: true, ..colors.plain(colors.muted) }, width - 2);
            }
            _ => {
                let fg = if entry.enabled { colors.tone(entry.tone) } else { colors.muted };
                // The right end: value, switch or choice, chevron, key chips.
                let mut right = CellRow::default();
                if !entry.value.is_empty() {
                    right.text(&entry.value, style(colors.muted), entry.value.width() as u16);
                    right.spaces(1, style(colors.text));
                }
                match entry.check {
                    // A switch shows "on" or "off", as the guest's Look page.
                    Check::ON => right.text("on ", style(colors.text), 3),
                    Check::OFF => right.text("off ", style(colors.muted), 4),
                    Check::CHOSEN => right.text("\u{2713} ", style(colors.accent), 2),
                    _ => 0,
                };
                if entry.submenu {
                    right.text("\u{203A} ", style(colors.muted), 2);
                }
                for key in &entry.shortcut {
                    right.graphic(GraphicCell::keycap(key, colors.keycap, style(colors.muted)));
                }
                // One column of the panel's ground each side of the row,
                // the selection inside it, as the guest's `row_rect`.
                row.spaces(1, plain);
                row.spaces(1, style(colors.text));
                if entry.icon != Symbol(0) {
                    icons.push(PanelGraphic { row: index, col: 2, cols: 2, rows: 1, graphic: Graphic::Icon { symbol: entry.icon } });
                    row.text(substitute(entry.icon), style(fg), 2);
                    row.spaces(1, style(fg));
                } else if entry.image != 0 {
                    // An app's own icon (the scene's image), square in
                    // the two columns a symbol takes.
                    icons.push(PanelGraphic { row: index, col: 2, cols: 2, rows: 1, graphic: Graphic::Image { image: entry.image, round: false } });
                    row.spaces(3, style(fg));
                }
                let room = width.saturating_sub(row.width() + right.width() + 3);
                let used = row.text_elided(&entry.label, style(fg), room);
                if !entry.note.is_empty() && used + 4 < room {
                    row.text_elided(&format!(" \u{00B7} {}", entry.note), style(colors.muted), room - used);
                }
                row.spaces(width.saturating_sub(row.width() + right.width() + 1), style(colors.text));
                row.append(right);
                row.spaces(1, plain);
                let rect = Rect { left: 1, top: i32::from(index), width: width.saturating_sub(2), height: 1 };
                if selected {
                    selection = Some(rect);
                }
                // A greyed item (Frosted on solid glass) takes no click.
                if entry.enabled {
                    targets.push(HitTarget { rect, action: entry.action });
                }
                let role = if matches!(entry.check, Check::ON | Check::OFF) { Role::TOGGLE } else { Role::ROW };
                roles.push(TargetRole { action: entry.action, role });
            }
        }
        row.spaces(width.saturating_sub(row.width()), style(colors.text));
        rows.push(row);
    }
    // The side launcher keeps its footer at the bottom of its full height.
    let side_height = screen.rows.saturating_sub(if boxy { 1 } else { 2 });
    while (side || boxy) && rows.len() + 2 < usize::from(side_height) {
        let mut row = CellRow::default();
        row.spaces(width, plain);
        rows.push(row);
    }
    rows.push({
        let mut row = CellRow::default();
        row.spaces(1, plain);
        if let Some((message, tone)) = page.message.filter(|(message, _)| !message.is_empty()) {
            let fg = if tone == Tone::PLAIN { colors.muted } else { colors.tone(tone) };
            row.text_elided(message, colors.plain(fg), width - 2);
        }
        row.spaces(width.saturating_sub(row.width()), plain);
        row
    });
    // The footer's hairline along its top, as the guest's `edge`.
    let footer = rows.len() as u16;
    rows.push(hints(&colors, width, page.hints));

    let height = rows.len() as u16;
    let rect = if boxy {
        Rect { left: i32::from(screen.cols.saturating_sub(width)), top: 0, width, height }
    } else if side {
        Rect { left: i32::from(screen.cols.saturating_sub(1 + width)), top: 1, width, height }
    } else {
        Rect {
            left: i32::from(screen.cols.saturating_sub(width) / 2),
            top: i32::from(screen.rows.saturating_sub(1).saturating_sub(height) / 2),
            width,
            height,
        }
    };
    let mut detail = cell_rows::detail(page.id, &rows, colors.tint, colors.base, selection, roles);
    detail.decorations.extend(rules.into_iter().map(|(row, left, right)| Decoration::Rule { row, left, right, color: colors.hairline }));
    detail.decorations.push(Decoration::Edge { row: footer, left: 0, right: width, color: colors.hairline });
    detail.graphics.extend(icons);
    detail.graphics.sort_by_key(|graphic| (graphic.row, graphic.col));
    let panel = Panel {
        id: page.id,
        kind: page.kind,
        rect,
        rows: rows.iter().map(cell_rows::row).collect(),
        targets,
        selected: page.selected.filter(|_| selection.is_some()),
        caret,
        glass: true,
    };
    let model = PanelModel {
        panel: page.id,
        kind: ModelKind::MENU,
        title: page.title.to_owned(),
        body: match (page.query, page.body) {
            (Some(query), _) => vec![query.to_owned()],
            (None, Some(body)) => body.split('\n').map(str::to_owned).collect(),
            (None, None) => Vec::new(),
        },
        entries: page.entries.to_vec(),
        buttons: Vec::new(),
    };
    Surface { panel, detail, model: Some(model) }
}

/// `text`'s paragraphs (split at `\n`) wrapped at word breaks to `limit`
/// columns, a blank line between paragraphs; a word longer than a line is
/// cut.
fn wrap(text: &str, limit: u16) -> Vec<String> {
    let limit = usize::from(limit.max(1));
    let mut lines = Vec::new();
    for (index, paragraph) in text.split('\n').enumerate() {
        if index > 0 {
            lines.push(String::new());
        }
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let needed = if line.is_empty() { word.width() } else { line.width() + 1 + word.width() };
            if needed > limit && !line.is_empty() {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines
}

/// The foot's key hints, centred, as many as fit.
fn hints(colors: &PanelColors, width: u16, shown: &[Hint<'_>]) -> CellRow {
    let plain = colors.plain(colors.text);
    let mut hints = CellRow::default();
    for (index, &(keys, label)) in shown.iter().enumerate() {
        let mut hint = CellRow::default();
        if index > 0 {
            hint.spaces(3, plain);
        }
        for key in keys {
            hint.graphic(GraphicCell::keycap(key, colors.keycap, colors.plain(colors.muted)));
        }
        hint.spaces(1, plain);
        hint.text(label, colors.plain(colors.muted), label.width() as u16);
        if hints.width() + hint.width() + 2 > width {
            break;
        }
        hints.append(hint);
    }
    let mut row = CellRow::default();
    row.spaces((width - hints.width()) / 2, plain);
    row.append(hints);
    row.spaces(width.saturating_sub(row.width()), plain);
    row
}

/// An item row of a model.
pub fn item(action: u32, label: &str, note: &str, icon: Symbol, keys: &[&str]) -> ModelEntry {
    ModelEntry {
        kind: EntryKind::ITEM,
        action,
        label: label.to_owned(),
        note: note.to_owned(),
        shortcut: keys.iter().map(|key| (*key).to_owned()).collect(),
        icon,
        enabled: true,
        ..ModelEntry::default()
    }
}

pub fn separator() -> ModelEntry {
    ModelEntry { kind: EntryKind::SEPARATOR, ..ModelEntry::default() }
}

pub fn heading(label: &str) -> ModelEntry {
    ModelEntry { kind: EntryKind::HEADING, label: label.to_owned(), ..ModelEntry::default() }
}

/// The selectable items' actions, top to bottom.
pub fn actions(entries: &[ModelEntry]) -> Vec<u32> {
    entries.iter().filter(|entry| entry.kind == EntryKind::ITEM && entry.enabled).map(|entry| entry.action).collect()
}

/// The text of a panel's rows, for tests.
#[cfg(test)]
pub fn text(panel: &Panel) -> Vec<String> {
    panel.rows.iter().map(|row| row.runs.iter().map(|run| run.text.as_str()).collect()).collect()
}
