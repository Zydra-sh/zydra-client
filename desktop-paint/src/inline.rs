// SPDX-License-Identifier: AGPL-3.0-only
//! Screen cells to pixels: where a cell rectangle's edges fall on a
//! terminal whose pixel size need not divide evenly into its cells.
use crate::{frame::AppSize, layout::Rect};

const FALLBACK_CELL_WIDTH: u32 = 8;
const FALLBACK_CELL_HEIGHT: u32 = 16;

pub fn rect_pixel_geometry(rect: Rect, size: AppSize) -> (i64, i64, u32, u32) {
    let (left, top, right, bottom) = pixel_boundaries(rect, size);
    (
        left,
        top,
        u32::try_from(right.saturating_sub(left))
            .unwrap_or(u32::MAX)
            .max(1),
        u32::try_from(bottom.saturating_sub(top))
            .unwrap_or(u32::MAX)
            .max(1),
    )
}

fn pixel_boundaries(rect: Rect, size: AppSize) -> (i64, i64, i64, i64) {
    let total_width = if size.pixel_width == 0 {
        u32::from(size.cols).saturating_mul(FALLBACK_CELL_WIDTH)
    } else {
        u32::from(size.pixel_width)
    };
    let total_height = if size.pixel_height == 0 {
        u32::from(size.rows).saturating_mul(FALLBACK_CELL_HEIGHT)
    } else {
        u32::from(size.pixel_height)
    };
    (
        pixel_boundary(rect.left, size.cols, total_width),
        pixel_boundary(rect.top, size.rows, total_height),
        pixel_boundary(rect.right(), size.cols, total_width),
        pixel_boundary(rect.bottom(), size.rows, total_height),
    )
}

fn pixel_boundary(cell: isize, cells: u16, pixels: u32) -> i64 {
    if cells == 0 {
        return 0;
    }
    let scaled = i128::try_from(cell)
        .unwrap_or(if cell < 0 { i128::MIN } else { i128::MAX })
        .saturating_mul(i128::from(pixels))
        .div_euclid(i128::from(cells));
    i64::try_from(scaled).unwrap_or(if scaled < 0 { i64::MIN } else { i64::MAX })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cell_rectangles_use_exact_non_divisible_pixel_boundaries() {
        let size = AppSize {
            cols: 3,
            rows: 2,
            pixel_width: 8,
            pixel_height: 5,
        };
        assert_eq!(rect_pixel_geometry(Rect::new(0, 1, 2, 1), size), (0, 2, 5, 3));
        assert_eq!(rect_pixel_geometry(Rect::new(1, 1, 2, 1), size), (2, 2, 6, 3));
    }
}
