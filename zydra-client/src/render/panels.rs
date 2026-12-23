// SPDX-License-Identifier: AGPL-3.0-only
//! Panels over the desktop (menus, the launcher, dialogs, the status bar,
//! toasts, sheets): their rows, and with a rich scene their detail as
//! cells (the base colour, fills and the keyboard's selection as cell
//! backgrounds, rules, dividers and outlines as box-drawing lines, key
//! chips raised, the phone's code as half blocks), their hit targets and
//! their caret (`frontend/src/app/render/panels.ts`). The rows hold a text
//! substitute under every graphic, so the text tier loses no words, as
//! `ssh zydra.sh` writes them in a text terminal. Icons, key chips,
//! avatars and the code are also the frame's [`Mark`]s, which the Kitty
//! tier draws as the guest's pictures. Under Cosmoja the Zydra menu and
//! its Settings pages drop down from the top bar instead
//! ([`super::dropdown`]).

use std::sync::Arc;

use zydra_proto::Rect;
use zydra_proto::scene::{Decoration, Graphic, Panel, PanelDetail, PanelKind, Tone};

use super::theme::{mix, over};
use super::{Colors, View, draw_row, dropdown, place_cursor};
use crate::frame::{Cell, CellText, Frame, Hit, Mark, Rgb, Shape};
use crate::qr::Code;

/// The guest's selection tints (`ui/panel.rs` `SELECT_ALPHA`, `PRESSED_ALPHA`).
const SELECT_ALPHA: u8 = 64;
const PRESSED_ALPHA: u8 = 110;

pub fn draw(frame: &mut Frame, view: &View, colors: &Colors) {
    let Some(scene) = view.mirror.scene() else { return };
    let rich = view.mirror.rich();
    for panel in &scene.panels {
        let detail = rich.and_then(|rich| rich.details.iter().find(|detail| detail.panel == panel.id));
        if let Some(model) = dropdown::model(view, panel)
            && dropdown::draw(frame, view, colors, panel, model, detail, None)
        {
            continue;
        }
        draw_panel(frame, colors, panel, detail, view.phone, view.painted);
    }
}

/// A panel's cells, hits, marks and caret; `phone` is the code of the
/// client's own address, for a `Decoration::Qr` without modules. When
/// `painted`, the Kitty tier's painter draws the marks: a key chip's cells
/// keep the row's ground for its picture.
///
/// The overview's panel covers the desktop but only holds the key hint
/// below the grid: its other rows show the cards under it and take no
/// clicks, as on the web (`.panel.kind-overview`).
pub fn draw_panel(frame: &mut Frame, colors: &Colors, panel: &Panel, detail: Option<&PanelDetail>, phone: Option<&Arc<Code>>, painted: bool) {
    let rect = panel.rect;
    // With a detail, the ground the desktop gives its cells: the tint over
    // the canvas (the guest's `panel_base`), as SSH draws the status bar.
    let base = match detail {
        Some(detail) => over(detail.base, colors.background),
        None if panel.glass => colors.surface(),
        None => colors.background,
    };
    // The panel's rows with something on them; a panel's every row but
    // the overview's.
    let body: Vec<Rect> = match panel.kind {
        PanelKind::OVERVIEW => {
            let rows = panel.rows.iter().enumerate().take(usize::from(rect.height)).filter(|(_, row)| !row.runs.is_empty());
            rows.map(|(index, _)| Rect { top: rect.top + index as i32, height: 1, ..rect }).collect()
        }
        _ => vec![rect],
    };
    for area in &body {
        frame.fill(*area, &Cell::blank(colors.foreground, base));
        frame.panels.push((panel.id, *area));
    }
    for (index, row) in panel.rows.iter().enumerate().take(usize::from(rect.height)) {
        draw_row(frame, row, colors, &mut Default::default(), rect.left, rect.top + index as i32, rect.width, base);
    }
    if let Some(detail) = detail {
        // With a detail the rows paint no backgrounds: its fills are them
        // (the rows' own backgrounds have the fills composed in already, so
        // a fill over them doubled the workspace segment's tint, which then
        // differed from its arrow's), as the web app's `styleRun` does.
        for area in &body {
            each(frame, rect, Rect { left: area.left - rect.left, top: area.top - rect.top, ..*area }, |cell| cell.bg = base);
        }
        decorate(frame, colors, panel, detail, phone, painted, base);
    }
    for area in body {
        frame.hits.push(area, Hit::Panel { panel: panel.id, action: None });
    }
    for target in &panel.targets {
        let area = Rect { left: rect.left + target.rect.left, top: rect.top + target.rect.top, ..target.rect };
        frame.hits.push(clip(area, rect), Hit::Panel { panel: panel.id, action: Some(target.action) });
    }
    if let Some(caret) = panel.caret {
        frame.cursor = place_cursor(frame, rect.left + i32::from(caret.col), rect.top + i32::from(caret.row));
    }
}

/// A symbol's two columns of text, as the guest writes them under its icon
/// (`ui/panel.rs` `Symbol::substitute`); a symbol this client does not know
/// is a blank pair.
pub fn symbol_text(number: u16) -> &'static str {
    match number {
        1 => "\u{25A6} ",
        2 => "@ ",
        3 => "\u{2193} ",
        4 => "\u{2261} ",
        5 => "\u{21BB} ",
        6 => "\u{21E5} ",
        7 => "/ ",
        8 => "\u{25AF} ",
        9 => "# ",
        10 => "\u{25B8} ",
        11 => "\u{25AB} ",
        12 => "\u{2295} ",
        13 => "\u{25B6} ",
        14 => "\u{2016} ",
        15 => "\u{2039} ",
        16 => "\u{203A} ",
        17 => "\u{2442} ",
        18 => "\u{21A9} ",
        19 => "\u{25F7} ",
        20 => "\u{2709} ",
        _ => "  ",
    }
}

/// `rect` cut to `within`.
fn clip(rect: Rect, within: Rect) -> Rect {
    let left = rect.left.max(within.left);
    let top = rect.top.max(within.top);
    let right = (rect.left + i32::from(rect.width)).min(within.left + i32::from(within.width));
    let bottom = (rect.top + i32::from(rect.height)).min(within.top + i32::from(within.height));
    Rect { left, top, width: (right - left).max(0) as u16, height: (bottom - top).max(0) as u16 }
}

/// Every cell of `area` (in panel cells, cut to the panel) changed by
/// `change`.
fn each(frame: &mut Frame, panel: Rect, area: Rect, mut change: impl FnMut(&mut Cell)) {
    let area = clip(Rect { left: panel.left + area.left, top: panel.top + area.top, ..area }, panel);
    for row in area.top..area.top + i32::from(area.height) {
        for col in area.left..area.left + i32::from(area.width) {
            if let Some(cell) = frame.cell_mut(col, row) {
                change(cell);
            }
        }
    }
}

/// A line glyph in a cell that holds no text.
fn line(cell: &mut Cell, glyph: &str, color: Rgb) {
    if cell.text.is_empty() {
        cell.text = CellText::new(glyph);
        cell.fg = color;
    }
}

/// `base` is the panel's ground.
fn decorate(frame: &mut Frame, colors: &Colors, panel: &Panel, detail: &PanelDetail, phone: Option<&Arc<Code>>, painted: bool, base: Rgb) {
    let (id, panel) = (panel.id, panel.rect);
    for decoration in &detail.decorations {
        match decoration {
            Decoration::Fill { rect, color, .. } => each(frame, panel, *rect, |cell| cell.bg = over(*color, cell.bg)),
            // The accent's selection is the guest's (`PanelColors::select`):
            // the theme's selection colour, the interface accent, tinting
            // the panel's ground (the rows may hold it already); its text
            // keeps its colours.
            Decoration::Selection { rect, tone: Tone::ACCENT, pressed } => {
                let Rgb { r, g, b } = colors.selection;
                let bg = over([r, g, b, if *pressed { PRESSED_ALPHA } else { SELECT_ALPHA }], base);
                each(frame, panel, *rect, |cell| cell.bg = bg);
            }
            Decoration::Selection { rect, tone, pressed } => {
                let mut bg = colors.tone(*tone);
                if *pressed {
                    bg = mix(bg, colors.background, 3, 4);
                }
                let fg = colors.on(bg);
                each(frame, panel, *rect, |cell| {
                    cell.bg = bg;
                    cell.fg = fg;
                });
            }
            Decoration::Outline { rect, color, .. } => {
                let color = over(*color, colors.background);
                let (right, bottom) = (rect.left + i32::from(rect.width) - 1, rect.top + i32::from(rect.height) - 1);
                let mut at = |col: i32, row: i32, glyph: &str| each(frame, panel, Rect { left: col, top: row, width: 1, height: 1 }, |cell| line(cell, glyph, color));
                for col in rect.left + 1..right {
                    at(col, rect.top, "─");
                    at(col, bottom, "─");
                }
                for row in rect.top + 1..bottom {
                    at(rect.left, row, "│");
                    at(right, row, "│");
                }
                for (col, row, glyph) in [(rect.left, rect.top, "╭"), (right, rect.top, "╮"), (right, bottom, "╯"), (rect.left, bottom, "╰")] {
                    at(col, row, glyph);
                }
            }
            Decoration::Rule { row, left, right, color } => {
                let color = over(*color, colors.background);
                let area = Rect { left: i32::from(*left), top: i32::from(*row), width: right.saturating_sub(*left), height: 1 };
                each(frame, panel, area, |cell| line(cell, "─", color));
            }
            Decoration::Divider { col, top, bottom, color } => {
                let color = over(*color, colors.background);
                let area = Rect { left: i32::from(*col), top: i32::from(*top), width: 1, height: bottom.saturating_sub(*top) };
                each(frame, panel, area, |cell| line(cell, "│", color));
            }
            Decoration::Dots { row, right, colors: dots, .. } => {
                for (index, dot) in dots.iter().rev().enumerate() {
                    let col = i32::from(*right) - 1 - index as i32;
                    each(frame, panel, Rect { left: col, top: i32::from(*row), width: 1, height: 1 }, |cell| {
                        cell.text = CellText::new("●");
                        cell.fg = super::theme::rgb(*dot);
                    });
                }
            }
            Decoration::Caret { row, col, .. } => {
                frame.cursor = place_cursor(frame, panel.left + i32::from(*col), panel.top + i32::from(*row));
            }
            Decoration::Qr { rect, span, modules } => {
                if let Some(code) = Code::from_wire(*span, modules).map(Arc::new).or_else(|| phone.cloned()) {
                    qr(frame, panel, id, *rect, &code);
                }
            }
            Decoration::Edge { .. } | Decoration::Seam { .. } => {}
        }
    }
    for graphic in &detail.graphics {
        let area = Rect { left: i32::from(graphic.col), top: i32::from(graphic.row), width: graphic.cols, height: graphic.rows };
        let shape = match &graphic.graphic {
            Graphic::Keycap { legend } if painted => Shape::Keycap(legend.clone()),
            Graphic::Keycap { legend } => {
                // The chip: its substitute on raised cells.
                let bg = colors.raised();
                let fg = colors.on(bg);
                each(frame, panel, area, |cell| {
                    cell.bg = bg;
                    cell.fg = fg;
                });
                Shape::Keycap(legend.clone())
            }
            Graphic::Icon { symbol } => Shape::Symbol(symbol.0),
            Graphic::Image { image, round } => Shape::Image { image: *image, round: *round },
            // The text tiers keep the substitute, a half block in the fill.
            Graphic::Arrow { fill } if painted => Shape::Arrow(*fill),
            _ => continue,
        };
        let cells = clip(Rect { left: panel.left + area.left, top: panel.top + area.top, ..area }, panel);
        frame.marks.push(Mark { cells, panel: id, shape });
    }
}

/// `code` centred in `rect` (panel cells) as half blocks when it fits, and
/// as a mark over them (over the whole rect when the blocks do not fit:
/// only the Kitty tier shows it then).
fn qr(frame: &mut Frame, panel: Rect, id: u32, rect: Rect, code: &Arc<Code>) {
    let area = clip(Rect { left: panel.left + rect.left, top: panel.top + rect.top, ..rect }, panel);
    let (cols, rows) = code.text_size();
    if cols > area.width || rows > area.height {
        frame.marks.push(Mark { cells: area, panel: id, shape: Shape::Qr(code.clone()) });
        return;
    }
    let left = area.left + i32::from((area.width - cols) / 2);
    let top = area.top + i32::from((area.height - rows) / 2);
    let (dark, light) = (Rgb { r: 0, g: 0, b: 0 }, Rgb { r: 255, g: 255, b: 255 });
    for line in 0..rows {
        for (offset, glyph) in code.text_row(line).enumerate() {
            if let Some(cell) = frame.cell_mut(left + offset as i32, top + i32::from(line)) {
                *cell = Cell { text: CellText::new(glyph), fg: dark, bg: light, attrs: 0, link: None };
            }
        }
    }
    frame.marks.push(Mark { cells: Rect { left, top, width: cols, height: rows }, panel: id, shape: Shape::Qr(code.clone()) });
}
