// SPDX-License-Identifier: AGPL-3.0-only
//! The empty workspace's placeholder: a window-sized rounded slot, filled a
//! little lighter than the canvas, with a dashed border. The compositor
//! animates the dashes on Kitty (`compositor/placeholder.rs`); at rest they
//! are what [`OutlineKey::paint`] draws with no offset.
use crate::{
    canvas::{Canvas, DashedOutline},
    cells::{cell_pixels, over},
    chrome::{SourceRect, rounded_coverage},
    frame::AppSize,
    inline::rect_pixel_geometry,
    layout::{self, CornerMask, Rect, Visible, signed, visible},
    palette::ThemeColors,
};
use anyhow::Result;

/// The empty workspace's rectangle, in cells, and its border colour.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkspacePlaceholder {
    pub rect: Rect,
    pub color: [u8; 4],
}

const RADIUS_PIXELS: u32 = 10;
/// One round of the dashes takes `ANIMATION_FRAMES` steps of
/// `FRAME_GAP_MS` each, on the guest's Kitty animation and the native
/// client alike.
pub const ANIMATION_FRAMES: u32 = 8;
pub const FRAME_GAP_MS: u32 = 70;
/// How far the slot's inside is lifted from the canvas towards the foreground.
const FILL_ALPHA: u8 = 10;
/// The dashes' alpha over the interface accent.
const BORDER_ALPHA: u8 = 220;

/// The opaque colour inside the placeholder slot. The empty-workspace hint
/// drawn inside the slot uses it as its background.
pub fn placeholder_fill(theme: &impl ThemeColors) -> [u8; 3] {
    let foreground = theme.foreground();
    over([foreground[0], foreground[1], foreground[2], FILL_ALPHA], theme.canvas())
}

/// The placeholder's dashed border: the interface accent at 220/255.
pub fn placeholder_color(theme: &impl ThemeColors) -> [u8; 4] {
    let [r, g, b] = theme.ui_accent();
    [r, g, b, BORDER_ALPHA]
}

impl WorkspacePlaceholder {
    /// The cells inside the border ring, clipped to `area`.
    pub fn inside(self, area: AppSize) -> Option<Visible> {
        let rect = self.rect;
        let inner = Rect::new(
            rect.left.saturating_add(1),
            rect.top.saturating_add(1),
            rect.width.saturating_sub(2),
            rect.height.saturating_sub(2),
        );
        visible(inner, area)
    }

    /// Visits each pixel of the border ring at rest, fill and dashes, at
    /// its desktop-area pixel position, as straight RGBA; clear pixels are
    /// skipped. The cells inside the ring are [`Self::inside`].
    pub fn visit_ring(self, theme: &impl ThemeColors, size: AppSize, mut visit: impl FnMut(i64, i64, [u8; 4])) -> Result<()> {
        let area = layout::desktop_area(size);
        let key = OutlineKey::new(self, theme, size);
        let (left, top, _, _) = rect_pixel_geometry(self.rect, area);
        let (cell_width, cell_height) = key.cell;
        let slot = (u32::from(key.columns) * cell_width, u32::from(key.rows) * cell_height);
        for strip in key.strips() {
            let (x, y) = (strip.left as u32 * cell_width, strip.top as u32 * cell_height);
            let (width, height) = (u32::from(strip.width) * cell_width, u32::from(strip.height) * cell_height);
            if width == 0 || height == 0 {
                continue;
            }
            let mut canvas = Canvas::new(width, height)?;
            key.paint(&mut canvas, slot, x, y, 0.0, true);
            let frame = canvas.into_frame();
            for (index, pixel) in frame.rgba().chunks_exact(4).enumerate() {
                if pixel[3] != 0 {
                    let (column, row) = (index as u32 % width, index as u32 / width);
                    visit(left + i64::from(x + column), top + i64::from(y + row), [pixel[0], pixel[1], pixel[2], pixel[3]]);
                }
            }
        }
        Ok(())
    }
}

/// What the outline's pixels depend on. Strips are drawn at whole-cell pixel
/// sizes; the terminal fits each placement to its cells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutlineKey {
    pub columns: u16,
    pub rows: u16,
    pub cell: (u32, u32),
    /// The dashes, precomposed over the fill.
    pub color: [u8; 3],
    pub fill: [u8; 3],
}

impl OutlineKey {
    pub fn new(placeholder: WorkspacePlaceholder, theme: &impl ThemeColors, size: AppSize) -> Self {
        let fill = placeholder_fill(theme);
        Self {
            columns: placeholder.rect.width,
            rows: placeholder.rect.height,
            cell: cell_pixels(size),
            color: over(placeholder.color, fill),
            fill,
        }
    }

    fn stroke(self) -> u32 {
        (self.cell.1 / 12).clamp(1, 3)
    }

    fn radius(self) -> u32 {
        RADIUS_PIXELS.min(self.cell.1.saturating_sub(self.stroke()))
    }

    pub fn outline(self, width: u32, height: u32) -> DashedOutline {
        let [r, g, b] = self.color;
        DashedOutline::new(width, height, self.radius(), self.stroke(), [r, g, b, 255])
    }

    /// Paints the part of the `slot`-sized placeholder that `canvas` shows
    /// from `(x, y)`: the rounded fill, then the dashes moved `offset`. With
    /// `ring_only`, the fill stops at the border's cells.
    pub fn paint(self, canvas: &mut Canvas, slot: (u32, u32), x: u32, y: u32, offset: f64, ring_only: bool) {
        let (width, height) = slot;
        let outline = self.outline(width, height);
        let bounds = SourceRect { x: 0, y: 0, width, height };
        let radius = self.radius();
        let (cell_width, cell_height) = self.cell;
        let [r, g, b] = self.fill;
        for row in 0..canvas.height() {
            let slot_y = y.saturating_add(row);
            let edge_row = slot_y < cell_height || slot_y >= height.saturating_sub(cell_height);
            for column in 0..canvas.width() {
                let slot_x = x.saturating_add(column);
                let ring = edge_row || slot_x < cell_width || slot_x >= width.saturating_sub(cell_width);
                if ring_only && !ring {
                    continue;
                }
                let coverage = rounded_coverage(bounds, radius, CornerMask::ALL, slot_x, slot_y);
                if coverage != 0 {
                    canvas.blend(column as i32, row as i32, [r, g, b, coverage]);
                }
            }
        }
        outline.paint(canvas, x, y, offset);
    }

    /// Each strip's cells relative to the rectangle.
    pub fn strips(self) -> [Rect; 4] {
        let (width, height) = (self.columns, self.rows);
        let last_column = signed(width.saturating_sub(1));
        let sides = height.saturating_sub(2);
        [
            Rect::new(0, 0, width, 1),
            Rect::new(0, signed(height.saturating_sub(1)), width, 1),
            Rect::new(0, 1, 1, sides),
            Rect::new(last_column, 1, 1, sides),
        ]
    }
}
