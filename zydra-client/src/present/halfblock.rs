// SPDX-License-Identifier: AGPL-3.0-only
//! The text tier's pictures: each cell an image would show is drawn as an
//! upper half block, its foreground the average of the cell's top half and
//! its background the average of its bottom half, as the guest's half-block
//! painter draws them (`compositor/output.rs`, `paint_half_blocks`). The
//! cells then go through [`TextPresenter`], so they take its row diff, its
//! synchronized updates and its 256-colour fallback.
//!
//! A cell shows the picture under the same rule as in the image tiers
//! ([`super::sixel::pixel_cells`]); half blocks are text, so the last row
//! shows pictures too.

use zydra_proto::Screen;

use super::Presenter;
use super::sixel::{Covers, cell_pixels, pixel_cells};
use super::text::TextPresenter;
use crate::frame::{Cell, CellText, Frame, ImageStore, Rgb};

const UPPER_HALF: &str = "\u{2580}";

pub struct HalfBlockPresenter {
    text: TextPresenter,
    covers: Covers,
    /// The screen `cells` describes.
    screen: Option<Screen>,
    /// Per cell: the [`Covers::mark`] it was composed at (`None`: not
    /// yet), the sides that left a pixel, and its half block.
    cells: Vec<(Option<u64>, u8, Cell)>,
    pixels: Vec<bool>,
    /// One cell's composed pixels.
    scratch: Vec<u8>,
    /// The frame handed to the text presenter, kept for its buffers.
    drawn: Frame,
}

impl HalfBlockPresenter {
    pub fn new(truecolor: bool, sync: bool) -> Self {
        Self {
            text: TextPresenter::new(truecolor, sync),
            covers: Covers::default(),
            screen: None,
            cells: Vec::new(),
            pixels: Vec::new(),
            scratch: Vec::new(),
            drawn: Frame::default(),
        }
    }
}

/// The average colour of `rows` of a cell `width` pixels wide.
fn average(rgb: &[u8], width: usize, rows: std::ops::Range<usize>) -> Rgb {
    let mut sum = [0u32; 3];
    let mut count = 0;
    for pixel in rgb[rows.start * width * 3..rows.end * width * 3].chunks_exact(3) {
        for (total, value) in sum.iter_mut().zip(pixel) {
            *total += u32::from(*value);
        }
        count += 1;
    }
    let [r, g, b] = sum.map(|total| (total / u32::max(count, 1)) as u8);
    Rgb { r, g, b }
}

impl Presenter for HalfBlockPresenter {
    fn present(&mut self, frame: &Frame, images: &mut ImageStore, out: &mut Vec<u8>) {
        let count = usize::from(frame.screen.cols) * usize::from(frame.screen.rows);
        if frame.cells.len() != count {
            return;
        }
        if self.screen != Some(frame.screen) || self.cells.len() != count {
            self.cells.clear();
            self.cells.resize(count, (None, 0, Cell::default()));
            self.screen = Some(frame.screen);
        }
        let (width, height) = cell_pixels(frame.screen);
        self.scratch.resize(width * height * 3, 0);
        self.covers.update(frame, images);
        for (index, (composed, sides, half)) in self.cells.iter_mut().enumerate() {
            let mark = self.covers.mark(index);
            if *composed == Some(mark) {
                continue;
            }
            *composed = Some(mark);
            *sides = self.covers.compose(index, &frame.cells[index], &mut self.scratch);
            let split = height / 2;
            *half = Cell {
                text: CellText::new(UPPER_HALF),
                fg: average(&self.scratch, width, 0..split.max(1)),
                bg: average(&self.scratch, width, split..height),
                attrs: 0,
                link: None,
            };
        }
        pixel_cells(frame, |index| self.cells[index].1, true, &mut self.pixels);
        self.drawn.screen = frame.screen;
        self.drawn.cells.clone_from(&frame.cells);
        self.drawn.cursor = frame.cursor;
        self.drawn.pointer = frame.pointer;
        for (index, cell) in self.drawn.cells.iter_mut().enumerate() {
            if self.pixels[index] {
                cell.clone_from(&self.cells[index].2);
            }
        }
        self.text.present(&self.drawn, images, out);
    }

    fn invalidate(&mut self) {
        self.screen = None;
        self.text.invalidate();
    }
}
