// SPDX-License-Identifier: AGPL-3.0-only
//! The text presenter: cells as text with SGR colours, the changed span of
//! each row rewritten, inside a synchronized update where the terminal has
//! one, and the terminal's cursor left where the frame puts it (so an IME
//! draws its preedit there).
//!
//! The changed span of each row is rewritten, a wide grapheme's two
//! cells together; colours go as 24-bit SGR, or as the nearest of xterm's
//! 16 to 255 without truecolour (never 0 to 15, which the terminal's
//! theme changes); a frame that changed nothing writes nothing. Links go
//! out as OSC 8 through `local::links::LinkPen`, whose targets passed the
//! scheme gate.

use std::io::Write;

use unicode_width::UnicodeWidthStr;
use zydra_proto::Screen;
use zydra_proto::attrs;
use zydra_proto::pane::CursorShape;

use super::Presenter;
use crate::frame::{Cell, CursorPlace, Frame, ImageStore, Rgb};
use crate::local::links::LinkPen;

pub struct TextPresenter {
    truecolor: bool,
    sync: bool,
    /// What the terminal shows, `None` before the first frame and after
    /// `invalidate`.
    shown: Option<(Screen, Vec<Cell>)>,
    /// The cursor the terminal shows; `None` once unknown.
    cursor: Option<Option<CursorPlace>>,
}

/// The pen the terminal draws with after an SGR.
#[derive(Clone, Copy, Eq, PartialEq)]
struct Pen {
    fg: Rgb,
    bg: Rgb,
    attrs: u16,
}

impl TextPresenter {
    pub fn new(truecolor: bool, sync: bool) -> Self {
        Self { truecolor, sync, shown: None, cursor: None }
    }

    fn sgr(&self, pen: Pen, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        for (bit, code) in [(attrs::BOLD, 1), (attrs::DIM, 2), (attrs::ITALIC, 3), (attrs::UNDERLINE, 4), (attrs::STRIKE, 9)] {
            if pen.attrs & bit != 0 {
                let _ = write!(out, ";{code}");
            }
        }
        for (layer, color) in [(38, pen.fg), (48, pen.bg)] {
            let _ = if self.truecolor {
                write!(out, ";{layer};2;{};{};{}", color.r, color.g, color.b)
            } else {
                write!(out, ";{layer};5;{}", nearest_xterm(color))
            };
        }
        out.push(b'm');
    }
}

/// A cell that is the right half of the wide grapheme to its left.
fn right_half(row: &[Cell], col: usize) -> bool {
    col > 0 && row[col].text.is_empty() && UnicodeWidthStr::width(row[col - 1].text.as_str()) == 2
}

impl Presenter for TextPresenter {
    fn present(&mut self, frame: &Frame, _images: &mut ImageStore, out: &mut Vec<u8>) {
        let screen = frame.screen;
        let cols = usize::from(screen.cols);
        let (shown, mut kept) = match self.shown.take() {
            Some((size, cells)) if size == screen => (true, cells),
            Some((_, cells)) => (false, cells),
            None => (false, Vec::new()),
        };
        let start = out.len();
        if self.sync {
            out.extend_from_slice(b"\x1b[?2026h");
        }
        if !shown {
            out.extend_from_slice(b"\x1b[0m\x1b[2J");
        }
        let shown = shown.then_some(&kept);
        let mut pen = None;
        let mut link = LinkPen::default();
        let mut drew = shown.is_none();
        for row in 0..usize::from(screen.rows) {
            let Some(cells) = u16::try_from(row).ok().and_then(|row| frame.row(row)) else { continue };
            let changed = |col: &usize| shown.as_ref().is_none_or(|shown| shown[row * cols + col] != cells[*col]);
            let Some(mut first) = (0..cols).find(changed) else { continue };
            let last = (0..cols).rfind(changed).unwrap_or(first);
            if right_half(cells, first) || shown.as_ref().is_some_and(|shown| right_half(&shown[row * cols..][..cols], first)) {
                first -= 1;
            }
            let _ = write!(out, "\x1b[{};{}H", row + 1, first + 1);
            drew = true;
            for col in first..=last {
                let cell = &cells[col];
                if right_half(cells, col) {
                    continue;
                }
                let next = Pen { fg: cell.fg, bg: cell.bg, attrs: cell.attrs };
                if pen != Some(next) {
                    self.sgr(next, out);
                    pen = Some(next);
                }
                link.set(cell.link.as_ref(), out);
                match cell.text.as_str() {
                    "" => out.push(b' '),
                    text => out.extend_from_slice(text.as_bytes()),
                }
            }
            // A wide grapheme at `last` covered the next cell too.
        }
        link.finish(out);
        let cursor_changed = self.cursor != Some(frame.cursor);
        if drew || cursor_changed {
            match frame.cursor {
                Some(cursor) => {
                    let shape = match (cursor.shape, cursor.blink) {
                        (CursorShape::Default, _) => 0,
                        (CursorShape::Block, true) => 1,
                        (CursorShape::Block, false) => 2,
                        (CursorShape::Underline, true) => 3,
                        (CursorShape::Underline, false) => 4,
                        (CursorShape::Bar, true) => 5,
                        (CursorShape::Bar, false) => 6,
                    };
                    let _ = write!(out, "\x1b[{};{}H\x1b[{shape} q\x1b[?25h", cursor.row + 1, cursor.col + 1);
                }
                None => out.extend_from_slice(b"\x1b[?25l"),
            }
            self.cursor = Some(frame.cursor);
        }
        if pen.is_some() {
            out.extend_from_slice(b"\x1b[0m");
        }
        if self.sync {
            out.extend_from_slice(b"\x1b[?2026l");
        }
        if !drew && !cursor_changed {
            // Nothing changed: not even an empty synchronized update.
            out.truncate(start);
        }
        kept.clone_from(&frame.cells);
        self.shown = Some((screen, kept));
    }

    fn invalidate(&mut self) {
        self.shown = None;
        self.cursor = None;
    }
}

/// The xterm colour from 16 to 255 nearest to `color`: the 6x6x6 cube or
/// the grey ramp.
pub fn nearest_xterm(color: Rgb) -> u8 {
    const LEVELS: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let level = |value: u8| (0..6).min_by_key(|index| (LEVELS[*index] - i32::from(value)).abs()).unwrap_or(0);
    let (r, g, b) = (level(color.r), level(color.g), level(color.b));
    let cube = 16 + 36 * r + 6 * g + b;
    let distance = |(red, green, blue): (i32, i32, i32)| {
        let d = |a: i32, b: u8| (a - i32::from(b)).pow(2);
        d(red, color.r) + d(green, color.g) + d(blue, color.b)
    };
    let cube_distance = distance((LEVELS[r], LEVELS[g], LEVELS[b]));
    let average = (i32::from(color.r) + i32::from(color.g) + i32::from(color.b)) / 3;
    let grey = ((average - 8 + 5) / 10).clamp(0, 23);
    let grey_value = 8 + 10 * grey;
    if distance((grey_value, grey_value, grey_value)) < cube_distance { 232 + grey as u8 } else { cube as u8 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::CellText;

    fn frame(rows: &[&str]) -> Frame {
        let screen = Screen { cols: rows[0].chars().count() as u16, rows: rows.len() as u16, cell_width: 0, cell_height: 0 };
        let mut frame = Frame::new(screen, &Cell::default());
        for (row, text) in rows.iter().enumerate() {
            for (col, char) in text.chars().enumerate() {
                if char != ' ' {
                    frame.cell_mut(col as i32, row as i32).unwrap().text = CellText::new(&char.to_string());
                }
            }
        }
        frame
    }

    fn present(presenter: &mut TextPresenter, frame: &Frame) -> String {
        let mut out = Vec::new();
        presenter.present(frame, &mut ImageStore::default(), &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn draws_everything_then_only_the_changed_span() {
        let mut presenter = TextPresenter::new(true, true);
        let first = present(&mut presenter, &frame(&["ab  ", "    "]));
        assert!(first.starts_with("\x1b[?2026h\x1b[0m\x1b[2J\x1b[1;1H"), "{first:?}");
        assert!(first.ends_with("\x1b[?25l\x1b[0m\x1b[?2026l"), "{first:?}");
        let second = present(&mut presenter, &frame(&["ab  ", " xy "]));
        assert_eq!(second, "\x1b[?2026h\x1b[2;2H\x1b[0;38;2;0;0;0;48;2;0;0;0mxy\x1b[?25l\x1b[0m\x1b[?2026l");
        assert_eq!(present(&mut presenter, &frame(&["ab  ", " xy "])), "", "an unchanged frame writes nothing");
    }

    #[test]
    fn a_change_to_a_wide_graphemes_right_half_redraws_it_whole() {
        let mut presenter = TextPresenter::new(false, false);
        let mut wide = frame(&["a   "]);
        wide.cell_mut(1, 0).unwrap().text = CellText::new("\u{4e2d}");
        present(&mut presenter, &wide);
        let mut narrower = wide.clone();
        narrower.cell_mut(2, 0).unwrap().text = CellText::new("x");
        narrower.cell_mut(1, 0).unwrap().text = CellText::new("y");
        let out = present(&mut presenter, &narrower);
        assert!(out.starts_with("\x1b[1;2H"), "{out:?}");
        assert!(out.contains("yx"), "{out:?}");
    }

    #[test]
    fn the_cursor_goes_where_the_frame_puts_it() {
        let mut presenter = TextPresenter::new(false, false);
        let mut with_cursor = frame(&["$   "]);
        with_cursor.cursor = Some(CursorPlace { col: 2, row: 0, shape: CursorShape::Bar, blink: false });
        let out = present(&mut presenter, &with_cursor);
        assert!(out.ends_with("\x1b[1;3H\x1b[6 q\x1b[?25h\x1b[0m"), "{out:?}");
        assert_eq!(present(&mut presenter, &with_cursor), "");
    }

    #[test]
    fn links_open_before_their_cells_and_close_after_the_frame() {
        use zydra_proto::pane::Hyperlink;
        let link = crate::frame::Link::new(&Hyperlink { id: 1, uri: "https://zydra.sh/".into() });
        let mut presenter = TextPresenter::new(false, false);
        let mut linked = frame(&["ab c"]);
        for col in [1, 3] {
            linked.cell_mut(col, 0).unwrap().link.clone_from(&link);
        }
        let out = present(&mut presenter, &linked);
        let (open, close) = ("\x1b]8;;https://zydra.sh/\x1b\\", "\x1b]8;;\x1b\\");
        assert!(out.contains(&format!("a{open}b{close} {open}c{close}")), "{out:?}");
        // A link change alone redraws the cell.
        let mut unlinked = linked.clone();
        unlinked.cell_mut(3, 0).unwrap().link = None;
        let out = present(&mut presenter, &unlinked);
        assert!(out.starts_with("\x1b[1;4H") && out.contains("mc\x1b[?25l") && !out.contains("\x1b]8"), "{out:?}");
    }

    #[test]
    fn nearest_colours() {
        assert_eq!(nearest_xterm(Rgb { r: 255, g: 0, b: 0 }), 196);
        assert_eq!(nearest_xterm(Rgb { r: 0, g: 0, b: 0 }), 16);
        assert_eq!(nearest_xterm(Rgb { r: 128, g: 128, b: 128 }), 244);
        assert_eq!(nearest_xterm(Rgb { r: 255, g: 255, b: 255 }), 231);
    }
}
