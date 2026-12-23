// SPDX-License-Identifier: AGPL-3.0-only
//! desktop-paint cell rows as the protocol carries them: protocol rows
//! (graphics by their text substitutes) and the detail a `RICH_SCENE`
//! client paints from (keycaps and the segment arrow as shapes, cell
//! backgrounds as fills, the selection), ported from the guest's
//! `ui/client.rs` `row` and `ui/client/rich.rs` `detail`. The local
//! desktop sends its panels so; the renderer draws the empty workspace's
//! hint from them.

use zydra_desktop_paint::cells::{Cell, CellRow, Graphic as CellGraphic};
use zydra_proto::scene::{Decoration, Graphic, PanelDetail, PanelGraphic, TargetRole, Tone};
use zydra_proto::{Color, Rect, Row, Run, Style, attrs};

/// A row of panel cells as style runs; graphics show as their text
/// substitutes, which are exactly as wide (the guest's `row`).
pub fn row(cells: &CellRow) -> Row {
    let mut row = Row::default();
    for cell in cells.cells() {
        let (text, columns, style) = match cell {
            Cell::Text { grapheme, columns, style } => (&**grapheme, *columns, *style),
            Cell::Graphic(graphic) => (&*graphic.substitute, graphic.columns, graphic.style),
        };
        let style = Style {
            fg: Color::Rgb(style.fg),
            bg: Color::Rgb(style.bg),
            attrs: if style.bold { attrs::BOLD } else { 0 } | if style.underline { attrs::UNDERLINE } else { 0 },
        };
        match row.runs.last_mut() {
            Some(run) if run.style == style => {
                run.text.push_str(text);
                run.cols = run.cols.saturating_add(columns);
            }
            _ => row.runs.push(Run { style, text: text.to_owned(), cols: columns, link: 0 }),
        }
    }
    zydra_proto::mirror::normalize_row(&mut row);
    row
}

/// What a rich client paints for panel `panel` besides its rows: its
/// keycaps and arrows as shapes, `selection` (a row) as the selection, and
/// every cell background other than `base` as a fill, as the guest's
/// `detail` sends them. `roles` names what each target is.
pub fn detail(panel: u32, rows: &[CellRow], tint: [u8; 4], base: [u8; 3], selection: Option<Rect>, roles: Vec<TargetRole>) -> PanelDetail {
    let mut graphics = Vec::new();
    let mut decorations = Vec::new();
    if let Some(rect) = selection {
        decorations.push(Decoration::Selection { rect, tone: Tone::ACCENT, pressed: false });
    }
    for (index, cells) in rows.iter().enumerate() {
        let row = u16::try_from(index).unwrap_or(u16::MAX);
        let selected = selection.is_some_and(|rect| i32::from(row) >= rect.top && i32::from(row) < rect.top + i32::from(rect.height));
        let mut run: Option<(u16, u16, [u8; 4])> = None;
        let close = |run: Option<(u16, u16, [u8; 4])>, decorations: &mut Vec<Decoration>| {
            if let Some((left, right, color)) = run {
                decorations.push(Decoration::Fill { rect: Rect { left: i32::from(left), top: i32::from(row), width: right - left, height: 1 }, color, radius: 0 });
            }
        };
        for (col, cell) in cells.positioned() {
            if let Cell::Graphic(graphic) = cell {
                let shape = match &graphic.graphic {
                    CellGraphic::Keycap { label, .. } => Some(Graphic::Keycap { legend: label.to_string() }),
                    CellGraphic::Arrow { fill } => Some(Graphic::Arrow { fill: *fill }),
                    _ => None,
                };
                if let Some(graphic_shape) = shape {
                    graphics.push(PanelGraphic { row, col, cols: graphic.columns, rows: 1, graphic: graphic_shape });
                }
            }
            let style = cell.style();
            // The selection explains its row's backgrounds.
            let wanted = (!selected && style.bg != base).then(|| style.fill.unwrap_or([style.bg[0], style.bg[1], style.bg[2], u8::MAX]));
            for col in col..col.saturating_add(cell.columns()) {
                match (&mut run, wanted) {
                    (Some((_, right, color)), Some(fill)) if *color == fill && *right == col => *right += 1,
                    _ => {
                        close(run.take(), &mut decorations);
                        run = wanted.map(|fill| (col, col + 1, fill));
                    }
                }
            }
        }
        close(run.take(), &mut decorations);
    }
    PanelDetail { panel, graphics, decorations, roles, base: tint }
}
