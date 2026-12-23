// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja snapping, as pure functions over geometries in thousandths of
//! the work area: the screen zones a dragged window lights up, alignment to
//! a neighbour's edge, and resizing a shared edge, which moves every
//! window on that edge so a group keeps its tiles. The guest decides with
//! these; a client calls them to preview the same drop the guest will make.

use super::{Geometry, Point, SCALE, SnapZone, edges, metrics};

/// How far, in thousandths of the work area, an edge or the pointer snaps
/// on each axis: `metrics::SNAP_CELLS` cells, at least one thousandth.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach {
    pub x: i32,
    pub y: i32,
}

impl Reach {
    /// The reach on a work area of `cols` by `rows` cells.
    pub fn for_cells(cols: u16, rows: u16) -> Self {
        let part = |cells: u16, of: u16| (i32::from(cells) * i32::from(SCALE) / i32::from(of.max(1))).max(1);
        Self { x: part(metrics::SNAP_CELLS, cols), y: part(metrics::SNAP_CELLS, rows) }
    }
}

/// The share of the other axis, at either end of a screen edge, that picks
/// a quarter instead of a half.
const CORNER: i32 = SCALE as i32 / 8;

/// The screen edges a pointer lies within `reach` of: left, right, top.
fn near_edges(pointer: Point, reach: Reach) -> (bool, bool, bool) {
    let (x, y) = (i32::from(pointer.x), i32::from(pointer.y));
    (x <= reach.x, x >= i32::from(SCALE) - reach.x, y <= reach.y)
}

/// The screen zone under the pointer of a title bar drag, if any: a half
/// at the left or right edge, a quarter near a corner, maximise at the top
/// edge. The bottom edge is the dock's and snaps nothing. `armed` says
/// which edges may snap ([`Armed`]).
pub fn screen_zone(pointer: Point, reach: Reach, armed: Armed) -> Option<SnapZone> {
    let y = i32::from(pointer.y);
    let x = i32::from(pointer.x);
    let scale = i32::from(SCALE);
    let (left, right, top) = near_edges(pointer, reach);
    let (left, right, top) = (left && armed.left, right && armed.right, top && armed.top);
    if left || right {
        let zone = if y < CORNER {
            if left { SnapZone::TOP_LEFT } else { SnapZone::TOP_RIGHT }
        } else if y > scale - CORNER {
            if left { SnapZone::BOTTOM_LEFT } else { SnapZone::BOTTOM_RIGHT }
        } else if left {
            SnapZone::LEFT
        } else {
            SnapZone::RIGHT
        };
        return Some(zone);
    }
    if top {
        return Some(if x < CORNER {
            SnapZone::TOP_LEFT
        } else if x > scale - CORNER {
            SnapZone::TOP_RIGHT
        } else {
            SnapZone::MAXIMISE
        });
    }
    None
}

/// The screen edges a title bar drag may snap to. An edge counts once the
/// pointer has been away from it since the drag began, or pushed past it,
/// so only a drag *into* a zone snaps: a window whose title bar starts at
/// the top of the work area (most do) is not maximised by a click on its
/// title bar or a small sideways move.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Armed {
    pub left: bool,
    pub right: bool,
    pub top: bool,
}

impl Armed {
    /// Every edge, for a caller that wants plain zones.
    pub const ALL: Self = Self { left: true, right: true, top: true };

    /// The edges a drag that began with the pointer at `origin` may snap to.
    pub fn at_start(origin: Point, reach: Reach) -> Self {
        let mut armed = Self::default();
        armed.step(origin, reach);
        armed
    }

    /// The pointer moved to `pointer`: edges it is away from, or past, arm.
    pub fn step(&mut self, pointer: Point, reach: Reach) {
        let (left, right, top) = near_edges(pointer, reach);
        self.left |= !left || pointer.x < 0;
        self.right |= !right || i32::from(pointer.x) > i32::from(SCALE);
        self.top |= !top || pointer.y < 0;
    }
}

/// Where a window dropped in a screen zone goes. `MAXIMISE` is the whole
/// work area; the caller maximises instead of placing it there. None for
/// `NEIGHBOUR` and unknown zones.
pub fn zone_geometry(zone: SnapZone) -> Option<Geometry> {
    let half = SCALE / 2;
    let g = |x: u16, y: u16, w: u16, h: u16| Geometry { x: x as i16, y: y as i16, w, h };
    Some(match zone {
        SnapZone::LEFT => g(0, 0, half, SCALE),
        SnapZone::RIGHT => g(half, 0, SCALE - half, SCALE),
        SnapZone::TOP_LEFT => g(0, 0, half, half),
        SnapZone::TOP_RIGHT => g(half, 0, SCALE - half, half),
        SnapZone::BOTTOM_LEFT => g(0, half, half, SCALE - half),
        SnapZone::BOTTOM_RIGHT => g(half, half, SCALE - half, SCALE - half),
        SnapZone::MAXIMISE => Geometry::FULL,
        _ => return None,
    })
}

/// The nearest edge among `targets` within `reach` of `at`: the offset to
/// it.
fn nearest(at: i32, targets: impl Iterator<Item = i32>, reach: i32) -> Option<i32> {
    targets.map(|target| target - at).filter(|delta| delta.abs() <= reach).min_by_key(|delta| delta.abs())
}

/// [`align`]'s offset for one edge at `at`: to the nearest of `targets` (a
/// neighbour's edges) within `cell`, unless the work area's edge within
/// `reach` is nearer. Sets `neighbour` when a neighbour's edge wins.
fn snap_edge(at: i32, targets: impl Iterator<Item = i32>, reach: i32, cell: i32, neighbour: &mut bool) -> Option<i32> {
    let to_neighbour = nearest(at, targets, cell);
    let to_screen = nearest(at, [0, i32::from(SCALE)].into_iter(), reach);
    match (to_neighbour, to_screen) {
        (Some(n), Some(s)) if s.abs() < n.abs() => Some(s),
        (Some(n), _) => {
            *neighbour = true;
            Some(n)
        }
        (None, s) => s,
    }
}

/// Aligns the moving edges of `geometry` (`moving` holds [`edges`] bits,
/// 0 for a move by the title bar) to the nearest edge of a neighbour
/// within one cell, or of the work area within `reach`, the two sides
/// independently. A neighbour counts only where it overlaps the window on
/// the other axis, so a window above or below never pulls a side edge (two
/// cells on every neighbour edge made drops jump for no visible reason). A
/// move keeps the size; a resize moves only the edges it drags. True with
/// the geometry when an edge snapped to a neighbour.
pub fn align(geometry: Geometry, moving: u8, others: &[Geometry], reach: Reach) -> (Geometry, bool) {
    let cells = i32::from(metrics::SNAP_CELLS.max(1));
    let cell = Reach { x: (reach.x / cells).max(1), y: (reach.y / cells).max(1) };
    let overlap = |a0: i32, a1: i32, b0: i32, b1: i32| a0 < b1 && b0 < a1;
    let (x0, x1, y0, y1) = (i32::from(geometry.x), geometry.right(), i32::from(geometry.y), geometry.bottom());
    // Nothing collected: a drag aligns on every step.
    let xs = || others.iter().filter(move |other| overlap(y0, y1, i32::from(other.y), other.bottom())).flat_map(|other| [i32::from(other.x), other.right()]);
    let ys = || others.iter().filter(move |other| overlap(x0, x1, i32::from(other.x), other.right())).flat_map(|other| [i32::from(other.y), other.bottom()]);
    let mut neighbour = false;
    let moving = if moving == 0 { edges::ALL | 0x10 } else { moving };
    let whole = moving & 0x10 != 0;
    let mut result = geometry;
    let left = if moving & edges::LEFT != 0 { snap_edge(x0, xs(), reach.x, cell.x, &mut neighbour) } else { None };
    let right = if moving & edges::RIGHT != 0 { snap_edge(x1, xs(), reach.x, cell.x, &mut neighbour) } else { None };
    let top = if moving & edges::TOP != 0 { snap_edge(y0, ys(), reach.y, cell.y, &mut neighbour) } else { None };
    let bottom = if moving & edges::BOTTOM != 0 { snap_edge(y1, ys(), reach.y, cell.y, &mut neighbour) } else { None };
    let pick = |a: Option<i32>, b: Option<i32>| match (a, b) {
        (Some(a), Some(b)) => Some(if a.abs() <= b.abs() { a } else { b }),
        (a, b) => a.or(b),
    };
    if whole {
        if let Some(dx) = pick(left, right) {
            result.x = (x0 + dx) as i16;
        }
        if let Some(dy) = pick(top, bottom) {
            result.y = (y0 + dy) as i16;
        }
    } else {
        let (mut nx0, mut nx1, mut ny0, mut ny1) = (x0, x1, y0, y1);
        if let Some(d) = left {
            nx0 += d;
        }
        if let Some(d) = right {
            nx1 += d;
        }
        if let Some(d) = top {
            ny0 += d;
        }
        if let Some(d) = bottom {
            ny1 += d;
        }
        if nx1 > nx0 && ny1 > ny0 {
            result = Geometry { x: nx0 as i16, y: ny0 as i16, w: (nx1 - nx0) as u16, h: (ny1 - ny0) as u16 };
        }
    }
    (result, neighbour)
}

/// The edge two geometries share: `Vertical(x)` when one's right edge is
/// the other's left edge at `x` with overlapping vertical spans,
/// `Horizontal(y)` likewise for bottom and top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedEdge {
    Vertical(i32),
    Horizontal(i32),
}

impl SharedEdge {
    /// The line a resize of `geometry`'s one `side` (an [`edges`] bit) drags;
    /// None for a corner or a move.
    pub fn of_side(geometry: Geometry, side: u8) -> Option<Self> {
        Some(match side {
            edges::LEFT => Self::Vertical(geometry.x.into()),
            edges::RIGHT => Self::Vertical(geometry.right()),
            edges::TOP => Self::Horizontal(geometry.y.into()),
            edges::BOTTOM => Self::Horizontal(geometry.bottom()),
            _ => return None,
        })
    }

    /// Where a resize of `side` (an [`edges`] bit) that shows its window at
    /// `geometry` puts this line: the window's left or top for a `LEFT` or
    /// `TOP` side, else its right or bottom.
    pub fn dragged_to(self, side: u8, geometry: Geometry) -> i32 {
        match (self, side) {
            (Self::Vertical(_), edges::LEFT) => i32::from(geometry.x),
            (Self::Vertical(_), _) => geometry.right(),
            (Self::Horizontal(_), edges::TOP) => i32::from(geometry.y),
            (Self::Horizontal(_), _) => geometry.bottom(),
        }
    }
}

/// The edge `a` and `b` share, if any: their spans along it overlap, and
/// touching corners share nothing.
pub fn share_edge(a: Geometry, b: Geometry) -> Option<SharedEdge> {
    let overlaps = |a0: i32, a1: i32, b0: i32, b1: i32| a0 < b1 && b0 < a1;
    let (ay0, ay1, by0, by1) = (i32::from(a.y), a.bottom(), i32::from(b.y), b.bottom());
    let (ax0, ax1, bx0, bx1) = (i32::from(a.x), a.right(), i32::from(b.x), b.right());
    if overlaps(ay0, ay1, by0, by1) {
        if ax1 == bx0 {
            return Some(SharedEdge::Vertical(ax1));
        }
        if bx1 == ax0 {
            return Some(SharedEdge::Vertical(bx1));
        }
    }
    if overlaps(ax0, ax1, bx0, bx1) {
        if ay1 == by0 {
            return Some(SharedEdge::Horizontal(ay1));
        }
        if by1 == ay0 {
            return Some(SharedEdge::Horizontal(by1));
        }
    }
    None
}

/// Moves the shared edge `edge` of a group to `to`: every window whose far
/// side lies on the edge grows or shrinks with it, every window whose near
/// side lies on it follows. `members` are the group's windows, by index
/// into `geometries`. The edge stops where a window would get smaller than
/// `min` (thousandths, per axis, [`super::min_size`]). Returns the edge's
/// new position.
pub fn move_shared_edge(geometries: &mut [Geometry], members: &[usize], edge: SharedEdge, to: i32, min: (u16, u16)) -> i32 {
    let (at, vertical) = match edge {
        SharedEdge::Vertical(x) => (x, true),
        SharedEdge::Horizontal(y) => (y, false),
    };
    let near = |g: &Geometry| if vertical { i32::from(g.x) } else { i32::from(g.y) };
    let far = |g: &Geometry| if vertical { g.right() } else { g.bottom() };
    let least = i32::from(if vertical { min.0 } else { min.1 });
    // The edge may go as far as every window on it keeps its minimum.
    let (mut lo, mut hi) = (i32::MIN, i32::MAX);
    for &index in members {
        let g = &geometries[index];
        if far(g) == at {
            lo = lo.max(near(g) + least);
        }
        if near(g) == at {
            hi = hi.min(far(g) - least);
        }
    }
    if lo > hi {
        return at;
    }
    let to = to.clamp(lo, hi);
    for &index in members {
        let g = &mut geometries[index];
        let (n, f) = (near(g), far(g));
        if f == at {
            let len = (to - n) as u16;
            if vertical { g.w = len } else { g.h = len }
        } else if n == at {
            let len = (f - to) as u16;
            if vertical {
                g.x = to as i16;
                g.w = len;
            } else {
                g.y = to as i16;
                g.h = len;
            }
        }
    }
    to
}

/// The shared edge of a group under a drag on the gutter at `point`: a
/// line some members end on and others start on, within `reach`.
pub fn shared_edge_at(geometries: &[Geometry], members: &[usize], point: Point, reach: Reach) -> Option<SharedEdge> {
    let (px, py) = (i32::from(point.x), i32::from(point.y));
    for (i, &a) in members.iter().enumerate() {
        for &b in &members[i + 1..] {
            match share_edge(geometries[a], geometries[b]) {
                Some(SharedEdge::Vertical(x)) if (px - x).abs() <= reach.x => {
                    let span = |g: &Geometry| i32::from(g.y) <= py && py < g.bottom();
                    if span(&geometries[a]) || span(&geometries[b]) {
                        return Some(SharedEdge::Vertical(x));
                    }
                }
                Some(SharedEdge::Horizontal(y)) if (py - y).abs() <= reach.y => {
                    let span = |g: &Geometry| i32::from(g.x) <= px && px < g.right();
                    if span(&geometries[a]) || span(&geometries[b]) {
                        return Some(SharedEdge::Horizontal(y));
                    }
                }
                _ => {}
            }
        }
    }
    None
}

/// Where a new window goes when it can split the largest window
/// `largest` in two along its longer side (on a work area `cols` by
/// `rows` cells): the largest keeps the left or top half, the new window
/// takes the other, so a few windows grow into tiles as the tiler would.
/// When the longer side's half would be under [`LEAST_SPLIT`] of the work
/// area, it splits along the other side, so a full screen goes halves
/// then quarters on any aspect. None for no window (the first takes the
/// whole work area, see the caller) and when both halves would be under
/// [`LEAST_SPLIT`]: then the new window opens at its own size, so many
/// windows never halve each other down to slivers. Returns the largest
/// window's new geometry and the new window's.
pub fn split_for_new(largest: Geometry, cols: u16, rows: u16) -> Option<(Geometry, Geometry)> {
    let across = || {
        let left = largest.w / 2;
        (left >= LEAST_SPLIT).then(|| {
            (Geometry { w: left, ..largest }, Geometry { x: largest.x + left as i16, w: largest.w - left, ..largest })
        })
    };
    let down = || {
        let top = largest.h / 2;
        (top >= LEAST_SPLIT).then(|| {
            (Geometry { h: top, ..largest }, Geometry { y: largest.y + top as i16, h: largest.h - top, ..largest })
        })
    };
    let wide = u32::from(largest.w) * u32::from(cols) >= u32::from(largest.h) * u32::from(rows) * 2;
    if wide { across().or_else(down) } else { down().or_else(across) }
}

/// The least half a split leaves, in thousandths of the work area across
/// the split: a full screen splits into halves and those into quarters,
/// then new windows open at their own size.
pub const LEAST_SPLIT: u16 = 400;

#[cfg(test)]
mod tests {
    use super::*;

    fn g(x: i16, y: i16, w: u16, h: u16) -> Geometry {
        Geometry { x, y, w, h }
    }

    #[test]
    fn every_zone_lies_on_the_work_area_and_only_the_top_maximises() {
        let reach = Reach::for_cells(100, 40);
        assert_eq!(reach, Reach { x: 20, y: 50 });
        for x in (-50..=1050).step_by(10) {
            for y in (-50..=1050).step_by(10) {
                let pointer = Point { x, y };
                // Nothing snaps where no edge is armed.
                assert_eq!(screen_zone(pointer, reach, Armed::default()), None);
                let Some(zone) = screen_zone(pointer, reach, Armed::ALL) else { continue };
                let to = zone_geometry(zone).unwrap();
                assert!(to.x >= 0 && to.y >= 0 && to.right() <= 1000 && to.bottom() <= 1000, "{zone:?} {to:?}");
                if zone == SnapZone::MAXIMISE {
                    assert!(i32::from(y) <= reach.y, "{pointer:?}");
                }
            }
        }
    }

    #[test]
    fn a_shared_edge_keeps_its_group_tiled_and_every_window_at_its_minimum() {
        let start = [g(0, 0, 500, 1000), g(500, 0, 500, 400), g(500, 400, 500, 600)];
        for to in (-200..=1200).step_by(7) {
            let mut windows = start;
            let at = move_shared_edge(&mut windows, &[0, 1, 2], SharedEdge::Vertical(500), to, (120, 100));
            assert_eq!(at, to.clamp(120, 880));
            assert!(windows.iter().all(|window| window.w >= 120), "{windows:?}");
            assert_eq!((windows[0].right(), i32::from(windows[1].x), i32::from(windows[2].x)), (at, at, at));
            assert_eq!((windows[1].right(), windows[2].right()), (1000, 1000));
        }
    }

    #[test]
    fn a_side_names_the_line_its_resize_drags() {
        let window = g(100, 200, 300, 400);
        let grown = g(90, 190, 320, 420);
        for (side, line, to) in [
            (edges::LEFT, SharedEdge::Vertical(100), 90),
            (edges::RIGHT, SharedEdge::Vertical(400), 410),
            (edges::TOP, SharedEdge::Horizontal(200), 190),
            (edges::BOTTOM, SharedEdge::Horizontal(600), 610),
        ] {
            assert_eq!(SharedEdge::of_side(window, side), Some(line));
            assert_eq!(line.dragged_to(side, grown), to);
        }
        assert_eq!(SharedEdge::of_side(window, edges::LEFT | edges::TOP), None);
        assert_eq!(SharedEdge::of_side(window, 0), None);
    }

    #[test]
    fn a_split_covers_the_largest_window_exactly() {
        for (w, h) in [(1000, 1000), (800, 1000), (1000, 800), (500, 1000), (1000, 500), (790, 790)] {
            let largest = g(0, 0, w, h);
            let Some((old, new)) = split_for_new(largest, 160, 45) else {
                assert!(w / 2 < LEAST_SPLIT && h / 2 < LEAST_SPLIT, "{largest:?}");
                continue;
            };
            assert!(share_edge(old, new).is_some(), "{old:?} {new:?}");
            assert_eq!(u32::from(old.w) * u32::from(old.h) + u32::from(new.w) * u32::from(new.h), u32::from(w) * u32::from(h));
        }
    }
}
