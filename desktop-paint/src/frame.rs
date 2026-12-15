// SPDX-License-Identifier: AGPL-3.0-only
//! What apps draw: a terminal's styled cells or an RGBA picture, and the
//! terminal size they are drawn for.
use anyhow::Result;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AppSize {
    pub cols: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CellColor {
    Default,
    Indexed(u8),
    Rgb([u8; 3]),
}

/// SGR attribute bits of a [`StyledCell`]. The values match the timeline
/// format's `model::attrs`, so a recorder copies them unchanged.
pub mod cell_attrs {
    pub const BOLD: u16 = 1;
    pub const ITALIC: u16 = 2;
    pub const UNDERLINE: u16 = 4;
    pub const REVERSE: u16 = 8;
    pub const DIM: u16 = 16;
    pub const STRIKE: u16 = 32;
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StyledCell {
    pub text: String,
    /// Colours as shown: reverse video, selection and concealed text are
    /// already applied, so `REVERSE` in `attrs` only records the SGR.
    pub fg: CellColor,
    pub bg: CellColor,
    pub bold: bool,
    /// [`cell_attrs`] bits of the cell's own SGR state.
    pub attrs: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellFrame {
    pub width: u16,
    pub height: u16,
    pub cells: Vec<StyledCell>,
    pub lines: Vec<Vec<u8>>,
    pub cursor: Option<(u16, u16)>,
}

/// Nonempty pixel geometry whose complete RGBA buffer fits in memory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PixelExtent {
    width: u32,
    height: u32,
    byte_len: usize,
}

impl PixelExtent {
    pub fn new(width: u32, height: u32) -> Result<Self> {
        anyhow::ensure!(
            width != 0 && height != 0,
            "pixel dimensions must be nonzero"
        );
        let byte_len = usize::try_from(width)
            .ok()
            .zip(usize::try_from(height).ok())
            .and_then(|(width, height)| width.checked_mul(height))
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|bytes| *bytes <= isize::MAX as usize)
            .ok_or_else(|| anyhow::anyhow!("RGBA frame byte length exceeds addressable memory"))?;
        Ok(Self {
            width,
            height,
            byte_len,
        })
    }

    pub fn width(self) -> u32 {
        self.width
    }
    pub fn height(self) -> u32 {
        self.height
    }
    pub fn byte_len(self) -> usize {
        self.byte_len
    }
}

/// A complete RGBA frame. Mutation cannot change its dimensions or buffer length.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PixelFrame {
    extent: PixelExtent,
    rgba: Arc<[u8]>,
}

impl PixelFrame {
    pub fn new(width: u32, height: u32, rgba: Arc<[u8]>) -> Result<Self> {
        let extent = PixelExtent::new(width, height)?;
        anyhow::ensure!(
            rgba.len() == extent.byte_len(),
            "RGBA buffer length does not match pixel dimensions"
        );
        Ok(Self { extent, rgba })
    }

    pub fn extent(&self) -> PixelExtent {
        self.extent
    }
    pub fn width(&self) -> u32 {
        self.extent.width()
    }
    pub fn height(&self) -> u32 {
        self.extent.height()
    }
    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }
    pub fn pixels_mut(&mut self) -> &mut [u8] {
        Arc::make_mut(&mut self.rgba)
    }
    pub fn shared_rgba(&self) -> &Arc<[u8]> {
        &self.rgba
    }
}

/// Resizes `frame` to `width` x `height`: each target pixel is the average of
/// the source pixels it covers, or the nearest one when enlarging.
pub fn resample(frame: &PixelFrame, width: u32, height: u32) -> PixelFrame {
    let (width, height) = (width.max(1), height.max(1));
    let span = |index: u32, target: u32, source: u32| {
        let start = u64::from(index) * u64::from(source) / u64::from(target);
        let end = (u64::from(index + 1) * u64::from(source) / u64::from(target)).max(start + 1);
        (start as usize, end.min(u64::from(source)) as usize)
    };
    let stride = frame.width() as usize * 4;
    let source = frame.rgba();
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        let (top, bottom) = span(y, height, frame.height());
        for x in 0..width {
            let (left, right) = span(x, width, frame.width());
            let mut sum = [0u32; 4];
            for row in top..bottom {
                let start = row * stride + left * 4;
                for pixel in source[start..start + (right - left) * 4].chunks_exact(4) {
                    for (total, value) in sum.iter_mut().zip(pixel) {
                        *total += u32::from(*value);
                    }
                }
            }
            let count = ((bottom - top) * (right - left)).max(1) as u32;
            rgba.extend(sum.map(|total| ((total + count / 2) / count) as u8));
        }
    }
    PixelFrame::new(width, height, rgba.into()).expect("a nonempty resampled frame")
}
