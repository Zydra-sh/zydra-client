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

/// A tile's frame shape: which corners round, or, in Boxy, which edges
/// carry a line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CornerMask {
    pub top_left: bool,
    pub top_right: bool,
    pub bottom_right: bool,
    pub bottom_left: bool,
    /// Empty: the rounded frame (corners as above, a stack's connected
    /// edges). Not empty: a Boxy tile, square, with a 1 px line on these
    /// edges only; a neighbour draws the line it shares on the others.
    pub edges: Edges,
}

impl CornerMask {
    pub const ALL: Self = Self {
        top_left: true,
        top_right: true,
        bottom_right: true,
        bottom_left: true,
        edges: Edges::ROUNDED,
    };

    /// A Boxy tile drawing the lines of `edges`.
    pub const fn boxy(edges: Edges) -> Self {
        Self { top_left: false, top_right: false, bottom_right: false, bottom_left: false, edges }
    }

    pub const fn is_boxy(self) -> bool {
        self.edges.0 != 0
    }

    /// From the wire's `corner_bits` (zydra-proto's and the recording's,
    /// the same values): the low four bits round corners, the high four
    /// are Boxy's drawn edges.
    pub const fn from_bits(bits: u8) -> Self {
        Self {
            top_left: bits & 1 != 0,
            top_right: bits & 2 != 0,
            bottom_right: bits & 4 != 0,
            bottom_left: bits & 8 != 0,
            edges: Edges(bits >> 4),
        }
    }

    pub const fn bits(self) -> u8 {
        self.top_left as u8 | (self.top_right as u8) << 1 | (self.bottom_right as u8) << 2 | (self.bottom_left as u8) << 3 | self.edges.0 << 4
    }
}

/// The edges of a Boxy tile that carry its line, as bits.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct Edges(pub u8);

impl Edges {
    /// Not Boxy: the rounded frame.
    pub const ROUNDED: Self = Self(0);
    pub const LEFT: u8 = 1;
    pub const TOP: u8 = 2;
    pub const RIGHT: u8 = 4;
    pub const BOTTOM: u8 = 8;
    pub const ALL: Self = Self(15);

    pub const fn has(self, edge: u8) -> bool {
        self.0 & edge != 0
    }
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
