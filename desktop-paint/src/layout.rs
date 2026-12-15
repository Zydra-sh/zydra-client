// SPDX-License-Identifier: AGPL-3.0-only
//! Screen cells: rectangles of them, a tile's rounded corners and the
//! desktop area above the status bar.
use crate::frame::AppSize;

pub(crate) fn signed(value: u16) -> isize {
    isize::try_from(value).expect("u16 layout dimensions fit isize")
}

/// The terminal area tiles may use: every row above the status bar. Its
/// pixel height ends at the status bar's top edge. A one-row terminal keeps
/// its single row.
pub fn desktop_area(size: AppSize) -> AppSize {
    area_above(size, size.rows.saturating_sub(1).max(1))
}

/// The terminal's top `rows` rows, its pixel height ending at their bottom
/// edge (Cosmoja's windows above the raised dock).
pub fn area_above(size: AppSize, rows: u16) -> AppSize {
    AppSize {
        rows,
        pixel_height: if size.rows == 0 {
            size.pixel_height
        } else {
            (u32::from(size.pixel_height) * u32::from(rows) / u32::from(size.rows)) as u16
        },
        ..size
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rect {
    pub left: isize,
    pub top: isize,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub const fn new(left: isize, top: isize, width: u16, height: u16) -> Self {
        Self {
            left,
            top,
            width,
            height,
        }
    }

    pub fn right(self) -> isize {
        self.left.saturating_add(signed(self.width))
    }

    pub fn bottom(self) -> isize {
        self.top.saturating_add(signed(self.height))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CornerMask {
    pub top_left: bool,
    pub top_right: bool,
    pub bottom_right: bool,
    pub bottom_left: bool,
}

impl CornerMask {
    pub const ALL: Self = Self {
        top_left: true,
        top_right: true,
        bottom_right: true,
        bottom_left: true,
    };
}
#[derive(Clone, Copy)]
pub struct Visible {
    pub left: u16,
    pub top: u16,
    pub width: u16,
    pub height: u16,
    pub skip_x: u16,
    pub skip_y: u16,
}

pub fn visible(rect: Rect, size: AppSize) -> Option<Visible> {
    let left = rect.left.max(0);
    let top = rect.top.max(0);
    let right = rect.right().min(signed(size.cols));
    let bottom = rect.bottom().min(signed(size.rows));
    if left >= right || top >= bottom {
        return None;
    }
    Some(Visible {
        left: left as u16,
        top: top as u16,
        width: (right - left) as u16,
        height: (bottom - top) as u16,
        skip_x: (left - rect.left) as u16,
        skip_y: (top - rect.top) as u16,
    })
}
