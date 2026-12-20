// SPDX-License-Identifier: AGPL-3.0-only
//! Presenters: one [`Frame`] in, the bytes that take the terminal from what
//! it shows to that frame out. Each keeps its own record of the terminal
//! and writes the difference.
//!
//! A presenter writes only its own sequences and [`crate::frame::CellText`];
//! nothing from the stream reaches the terminal any other way.

pub mod halfblock;
pub mod iterm;
pub mod kitty;
pub mod sixel;
pub mod text;

use crate::frame::{Frame, ImageSource, ImageStore};

pub trait Presenter {
    /// Appends to `out` what takes the terminal from what it shows to
    /// `frame`.
    fn present(&mut self, frame: &Frame, images: &mut ImageStore, out: &mut Vec<u8>);

    /// The terminal's screen is no longer what the presenter drew (a
    /// resize, the alternate screen entered again after a terminal
    /// session): the next `present` draws everything.
    fn invalidate(&mut self);

    /// The app wrote `bytes` of this presenter's output in `took`: the
    /// terminal's pace (Kitty paces its uploads by it).
    fn wrote(&mut self, _bytes: usize, _took: std::time::Duration) {}

    /// Something waits for room: present again in about 16 ms.
    fn pending(&self) -> bool {
        false
    }

    /// When the terminal is to draw once more with nothing new (Kitty's
    /// touch): the app presents again then, not before. Unlike
    /// [`Presenter::pending`] it holds no new pixels back.
    fn redraw_at(&self) -> Option<std::time::Instant> {
        None
    }

    /// Appends what takes the presenter's images off the terminal, before
    /// a terminal session or the end.
    fn clear(&mut self, _out: &mut Vec<u8>) {}

    /// Pixel window commits on the terminal's screen since the last call,
    /// as `(window, commit)`: the app reports them (`Control::TileShown`)
    /// and the local desktop paces each window's pictures by them. A frame's
    /// pictures are on screen once its bytes are written, unless the
    /// presenter knows better (Kitty: once its fence is answered).
    fn shown(&mut self, frame: &Frame) -> Vec<(u32, u64)> {
        frame
            .images
            .iter()
            .filter_map(|placement| match placement.source {
                ImageSource::Tile { window, commit } => Some((window, commit)),
                ImageSource::Paint { .. } => None,
            })
            .collect()
    }
}
