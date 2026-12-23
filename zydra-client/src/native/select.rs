// SPDX-License-Identifier: AGPL-3.0-only
//! Text marked in a terminal pane with the pointer. The window has no
//! terminal around it to select in, so it marks text itself, where the
//! pane's program does not read the mouse, or with Shift held. The ends lie
//! between cells and name the pane's stable rows, so output that scrolls
//! moves the mark along with its text.

use std::ops::Range;

use unicode_width::UnicodeWidthChar;
use zydra_proto::mirror::PaneMirror;
use zydra_proto::pane::CellPos;

/// The mark in window `window`, whose pane is `pane`: from the press to
/// where the pointer went, and what it says once the button is up.
#[derive(Clone, Debug, PartialEq)]
pub struct Marked {
    pub window: u32,
    pub pane: u32,
    pub from: CellPos,
    pub to: CellPos,
    pub text: String,
}

impl Marked {
    /// The two ends in reading order.
    fn ends(&self) -> (CellPos, CellPos) {
        let key = |at: &CellPos| (at.row, at.col);
        if key(&self.from) <= key(&self.to) { (self.from, self.to) } else { (self.to, self.from) }
    }

    /// The marked columns of row `row` in a pane `cols` wide.
    pub fn columns(&self, row: u64, cols: u16) -> Range<u16> {
        let (from, to) = self.ends();
        if row < from.row || row > to.row {
            return 0..0;
        }
        let start = if row == from.row { from.col } else { 0 };
        start..(if row == to.row { to.col.min(cols) } else { cols }).max(start)
    }

    /// The marked text as `pane` has it now: blanks at a line's end left
    /// out, a line the terminal wrapped kept whole.
    pub fn read(&self, pane: &PaneMirror) -> String {
        let (from, to) = self.ends();
        let mut out = String::new();
        for row in from.row..=to.row {
            let Some(held) = pane.row(row) else { continue };
            let line = cut(held, self.columns(row, pane.size().cols));
            let last = row == to.row;
            if held.wrapped && !last {
                out.push_str(&line);
                // Blanks at the row's end are not sent; here they are part
                // of the line.
                let blank = u64::from(pane.size().cols).saturating_sub(held.cols().max(u64::from(self.columns(row, pane.size().cols).start)));
                out.extend(std::iter::repeat_n(' ', blank as usize));
            } else {
                out.push_str(line.trim_end());
                if !last {
                    out.push('\n');
                }
            }
        }
        out
    }
}

/// The text of `row` in `columns`; a wide character counts where it starts.
fn cut(row: &zydra_proto::common::Row, columns: Range<u16>) -> String {
    let mut out = String::new();
    let mut start = 0u16;
    for run in &row.runs {
        let mut col = start;
        let mut taken = false;
        for character in run.text.chars() {
            let width = character.width().unwrap_or(0) as u16;
            // A combining mark goes with the character before it.
            if width > 0 {
                taken = columns.contains(&col) && col < start.saturating_add(run.cols);
                col = col.saturating_add(width);
            }
            if taken {
                out.push(character);
            }
        }
        start = start.saturating_add(run.cols);
    }
    out
}

#[cfg(test)]
mod tests {
    use zydra_proto::common::{GridSize, Row, Run};
    use zydra_proto::mirror::Mirror;
    use zydra_proto::pane::{Pane, PaneSnapshot};
    use zydra_proto::Message;

    use super::*;

    fn mirror(rows: &[(&str, bool)]) -> Mirror {
        let rows = rows
            .iter()
            .map(|(text, wrapped)| Row { runs: vec![Run { text: (*text).into(), cols: text.chars().map(|character| character.width().unwrap_or(0) as u16).sum(), ..Run::default() }], wrapped: *wrapped })
            .collect::<Vec<_>>();
        let mut mirror = Mirror::new();
        mirror.apply(&Message::Pane(Pane::Snapshot(PaneSnapshot { pane: 1, size: GridSize { cols: 12, rows: rows.len() as u16 }, top: 100, rows, ..PaneSnapshot::default() })));
        mirror
    }

    fn read(mirror: &Mirror, from: (u64, u16), to: (u64, u16)) -> String {
        let at = |(row, col)| CellPos { row, col };
        Marked { window: 1, pane: 1, from: at(from), to: at(to), text: String::new() }.read(mirror.pane(1).unwrap())
    }

    #[test]
    fn marked_text_reads_as_it_was_typed_either_way_round() {
        let mirror = mirror(&[("ls  -la     ", false), ("a long line ", true), ("goes on     ", false), ("漢字e\u{301} end", false)]);
        assert_eq!(read(&mirror, (100, 0), (100, 12)), "ls  -la");
        assert_eq!(read(&mirror, (100, 4), (101, 6)), "-la\na long");
        assert_eq!(read(&mirror, (101, 6), (100, 4)), "-la\na long");
        assert_eq!(read(&mirror, (101, 2), (102, 12)), "long line goes on");
        assert_eq!(read(&mirror, (103, 0), (103, 5)), "漢字e\u{301}");
        assert_eq!(read(&mirror, (103, 2), (103, 5)), "字e\u{301}");
        assert_eq!(read(&mirror, (100, 3), (100, 3)), "");
    }
}
