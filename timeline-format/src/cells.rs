// SPDX-License-Identifier: AGPL-3.0-only
//! Terminal cell keyframes and diffs.
//!
//! A diff is a list of ops applied in order to the previous grid:
//! `Scroll` moves a band of rows (what a scrolling log does every frame),
//! `Write` replaces a run of cells inside one row, `Cursor` moves the cursor.

use alloc::vec::Vec;
use core::hash::{Hash, Hasher};

use crate::model::{Cell, Grid, MAX_GRID_CELLS, put_cells, put_cursor, take_cells, take_cursor};
use crate::wire::{Cursor, put_i64, put_u64};
use crate::Error;

pub fn encode_key(grid: &Grid) -> Vec<u8> {
    let mut out = Vec::new();
    put_u64(&mut out, grid.cols.into());
    put_u64(&mut out, grid.rows.into());
    put_cursor(&mut out, grid.cursor);
    put_cells(&mut out, &grid.cells);
    out
}

/// Bytes that hold a key's column and row counts (two varints of a u16).
pub const KEY_HEADER_MAX: usize = 6;

/// The cell count a key's header names, read without decoding a cell.
pub fn key_cells(bytes: &[u8]) -> Result<usize, Error> {
    let mut cursor = Cursor::new(bytes);
    Ok(usize::from(cursor.u16()?) * usize::from(cursor.u16()?))
}

pub fn decode_key(bytes: &[u8]) -> Result<Grid, Error> {
    let mut cursor = Cursor::new(bytes);
    let cols = cursor.u16()?;
    let rows = cursor.u16()?;
    let grid_cursor = take_cursor(&mut cursor)?;
    let size = usize::from(cols) * usize::from(rows);
    if size > MAX_GRID_CELLS {
        return Err(Error::Malformed("cell grid larger than MAX_GRID_CELLS"));
    }
    let mut cells = Vec::new();
    take_cells(&mut cursor, &mut cells, size)?;
    if cells.len() != size {
        return Err(Error::Malformed("cell key size does not match its grid"));
    }
    Ok(Grid { cols, rows, cells, cursor: grid_cursor })
}

const OP_SCROLL: u8 = 1;
const OP_WRITE: u8 = 2;
const OP_CURSOR: u8 = 3;

/// Rows `[top, bottom)` move up by `count` (down when negative); vacated rows
/// become blank cells.
fn scroll(grid: &mut Grid, top: u16, bottom: u16, count: i64) -> Result<(), Error> {
    if top > bottom || bottom > grid.rows {
        return Err(Error::Malformed("scroll band outside the grid"));
    }
    let cols = usize::from(grid.cols);
    let band = &mut grid.cells[usize::from(top) * cols..usize::from(bottom) * cols];
    let height = i64::from(bottom - top);
    let shift = count.clamp(-height, height);
    let moved = shift.unsigned_abs() as usize * cols;
    if shift > 0 {
        band.rotate_left(moved);
        let len = band.len();
        band[len - moved..].fill(Cell::default());
    } else if shift < 0 {
        band.rotate_right(moved);
        band[..moved].fill(Cell::default());
    }
    Ok(())
}

pub fn apply_delta(grid: &mut Grid, bytes: &[u8]) -> Result<(), Error> {
    let mut cursor = Cursor::new(bytes);
    let mut run = Vec::new();
    while !cursor.is_empty() {
        match cursor.u8()? {
            OP_SCROLL => {
                let top = cursor.u16()?;
                let bottom = cursor.u16()?;
                let count = cursor.i64()?;
                scroll(grid, top, bottom, count)?;
            }
            OP_WRITE => {
                let row = cursor.u16()?;
                let col = cursor.u16()?;
                if row >= grid.rows || col > grid.cols {
                    return Err(Error::Malformed("cell write outside the grid"));
                }
                run.clear();
                take_cells(&mut cursor, &mut run, usize::from(grid.cols - col))?;
                let start = usize::from(row) * usize::from(grid.cols) + usize::from(col);
                for (slot, cell) in grid.cells[start..start + run.len()].iter_mut().zip(run.drain(..)) {
                    *slot = cell;
                }
            }
            OP_CURSOR => grid.cursor = take_cursor(&mut cursor)?,
            _ => return Err(Error::Unsupported("unknown cell diff op")),
        }
    }
    Ok(())
}

/// Calls `text` with every cell's text a cell key (`key`) or diff holds,
/// without the grid it applies to: what a reader looks at to know which
/// characters a recording will show before it shows them.
pub fn texts(bytes: &[u8], key: bool, mut text: impl FnMut(&str)) -> Result<(), Error> {
    if key {
        decode_key(bytes)?.cells.iter().for_each(|cell| text(&cell.text));
        return Ok(());
    }
    let mut cursor = Cursor::new(bytes);
    let mut run = Vec::new();
    while !cursor.is_empty() {
        match cursor.u8()? {
            OP_SCROLL => {
                cursor.u16()?;
                cursor.u16()?;
                cursor.i64()?;
            }
            OP_WRITE => {
                cursor.u16()?;
                cursor.u16()?;
                run.clear();
                take_cells(&mut cursor, &mut run, usize::from(u16::MAX))?;
                run.iter().for_each(|cell| text(&cell.text));
            }
            OP_CURSOR => {
                take_cursor(&mut cursor)?;
            }
            _ => return Err(Error::Unsupported("unknown cell diff op")),
        }
    }
    Ok(())
}

fn row_hash(cells: &[Cell]) -> u64 {
    // FNV-1a through the derived Hash impls; only compared within one diff.
    struct Fnv(u64);
    impl Hasher for Fnv {
        fn finish(&self) -> u64 {
            self.0
        }
        fn write(&mut self, bytes: &[u8]) {
            for &byte in bytes {
                self.0 = (self.0 ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    let mut hasher = Fnv(0xcbf2_9ce4_8422_2325);
    cells.hash(&mut hasher);
    hasher.finish()
}

/// Finds the upward shift of rows `[0, bottom)` that leaves the most rows of
/// the whole grid unchanged; returns `(shift, unchanged rows)`.
fn best_scroll(prev: &[u64], next: &[u64], bottom: usize) -> Option<(usize, usize)> {
    let below = (bottom..next.len()).filter(|&row| prev[row] == next[row]).count();
    let mut best: Option<(usize, usize)> = None;
    for shift in 1..bottom {
        let matches = below + (0..bottom - shift).filter(|&row| next[row] == prev[row + shift]).count();
        if best.is_none_or(|(_, most)| matches > most) {
            best = Some((shift, matches));
        }
    }
    best
}

/// Encodes `next` as ops over `prev`. Grids must have equal dimensions.
pub fn encode_delta(prev: &Grid, next: &Grid) -> Vec<u8> {
    debug_assert_eq!((prev.cols, prev.rows), (next.cols, next.rows));
    let mut out = Vec::new();
    let rows = usize::from(next.rows);
    let unshifted = (0..next.rows).filter(|&row| prev.row(row) == next.row(row)).count();

    // Try the full screen, and everything above a fixed status line. A scroll
    // must line up at least two more rows than leaving the grid in place, so
    // typing and other small edits skip the row hashing entirely.
    let mut band = None;
    if unshifted + 2 < rows {
        let prev_hashes: Vec<u64> = (0..next.rows).map(|row| row_hash(prev.row(row))).collect();
        let next_hashes: Vec<u64> = (0..next.rows).map(|row| row_hash(next.row(row))).collect();
        band = [rows, rows - 1]
            .into_iter()
            .filter(|&bottom| bottom >= 2)
            .filter_map(|bottom| best_scroll(&prev_hashes, &next_hashes, bottom).map(|(shift, score)| (bottom, shift, score)))
            .filter(|&(_, _, score)| score > unshifted + 1)
            .max_by_key(|&(bottom, _, score)| (score, bottom))
            .map(|(bottom, shift, _)| (bottom, shift));
    }
    if let Some((bottom, shift)) = band {
        out.push(OP_SCROLL);
        put_u64(&mut out, 0);
        put_u64(&mut out, bottom as u64);
        put_i64(&mut out, shift as i64);
    }
    // The previous screen after the scroll; `None` is a vacated (blank) row.
    let base_row = |row: usize| -> Option<&[Cell]> {
        match band {
            Some((bottom, shift)) if row < bottom => (row + shift < bottom).then(|| prev.row((row + shift) as u16)),
            _ => Some(prev.row(row as u16)),
        }
    };
    let blank = Cell::default();

    // Equal cells shorter than this between two changes are rewritten rather
    // than starting a new op (an op header costs about four bytes).
    const BRIDGE: usize = 3;
    for row in 0..rows {
        let old = base_row(row);
        let new = next.row(row as u16);
        if old == Some(new) {
            continue;
        }
        let differs = |col: usize| old.map_or(&blank, |old| &old[col]) != &new[col];
        let mut col = 0;
        while col < new.len() {
            if !differs(col) {
                col += 1;
                continue;
            }
            let start = col;
            let mut end = col + 1;
            let mut probe = end;
            while probe < new.len() {
                if differs(probe) {
                    end = probe + 1;
                    probe = end;
                } else if probe - end >= BRIDGE {
                    break;
                } else {
                    probe += 1;
                }
            }
            out.push(OP_WRITE);
            put_u64(&mut out, row as u64);
            put_u64(&mut out, start as u64);
            put_cells(&mut out, &new[start..end]);
            col = end;
        }
    }
    if prev.cursor != next.cursor {
        out.push(OP_CURSOR);
        put_cursor(&mut out, next.cursor);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    fn grid_from(lines: &[&str]) -> Grid {
        let cols = lines.iter().map(|line| line.len()).max().unwrap() as u16;
        let mut grid = Grid::blank(cols, lines.len() as u16);
        for (row, line) in lines.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                grid.cells[row * usize::from(cols) + col].text = String::from(ch);
            }
        }
        grid
    }

    #[test]
    fn a_scrolled_log_encodes_as_one_scroll_and_one_new_line() {
        let prev = grid_from(&["line 1", "line 2", "line 3", "line 4", "status"]);
        let next = grid_from(&["line 2", "line 3", "line 4", "line 5", "status"]);
        let delta = encode_delta(&prev, &next);
        assert_eq!(delta[0], OP_SCROLL);
        assert!(delta.len() < 24, "delta was {} bytes", delta.len());
        let mut grid = prev.clone();
        apply_delta(&mut grid, &delta).unwrap();
        assert_eq!(grid, next);
    }

    #[test]
    fn keys_keep_ascii_readable() {
        let grid = grid_from(&["cargo test"]);
        let key = encode_key(&grid);
        assert!(key.windows(10).any(|window| window == b"cargo test"));
        assert_eq!(decode_key(&key).unwrap(), grid);
    }

    #[test]
    fn keys_claiming_more_cells_than_the_limit_or_their_bytes_are_refused() {
        // 65535 x 65535 with no cells: refused before anything is allocated.
        assert!(decode_key(&[0xff, 0xff, 0x03, 0xff, 0xff, 0x03, 0x00, 0x00]).is_err());
        // Just over MAX_GRID_CELLS, with a matching count and enough bytes.
        let (cols, rows) = (1025u16, 1024u16);
        let mut key = Vec::new();
        put_u64(&mut key, cols.into());
        put_u64(&mut key, rows.into());
        put_cursor(&mut key, None);
        put_u64(&mut key, u64::from(cols) * u64::from(rows));
        key.resize(key.len() + usize::from(cols) * usize::from(rows), b'x');
        assert!(decode_key(&key).is_err());
        // A count that matches the grid but not the bytes that follow.
        let mut key = encode_key(&grid_from(&["ab"]));
        key.truncate(key.len() - 1);
        assert!(decode_key(&key).is_err());
        // At the limit the key decodes.
        let grid = Grid::blank(1024, 1024);
        assert_eq!(decode_key(&encode_key(&grid)).unwrap(), grid);
    }

    #[test]
    fn writes_running_past_the_row_end_are_refused_before_decoding() {
        let grid = grid_from(&["abcd", "efgh"]);
        let write = |col: u16, count: u64, cells: &[u8]| {
            let mut delta = alloc::vec![OP_WRITE];
            put_u64(&mut delta, 1);
            put_u64(&mut delta, col.into());
            put_u64(&mut delta, count);
            delta.extend_from_slice(cells);
            let mut target = grid.clone();
            apply_delta(&mut target, &delta).map(|()| target)
        };
        assert_eq!(write(2, 2, b"XY").unwrap(), grid_from(&["abcd", "efXY"]));
        assert!(write(3, 2, b"XY").is_err());
        assert!(write(5, 0, b"").is_err());
        // A count of 2^62 with no cells behind it fails on the count.
        assert!(write(0, 1 << 62, b"").is_err());
    }
}
