// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's rules (`zydra_proto::cosmoja`, README "Cosmoja rules") behind
//! a C ABI, so the page draws a drag, its snap preview and a resize with
//! the guest's own arithmetic (`frontend/src/app/cosmoja/model.ts` wraps
//! them). They hold no session state: they run in any instance of the
//! module, and a trap in the session leaves them working.
//!
//! Numbers cross as `i32`: a geometry as `x, y, w, h` in thousandths of the
//! work area, a rect as `left, top, width, height` in cells, a point as
//! `x, y`. Values outside a field's type saturate (`i16`, `u16`). Lists
//! (other windows, a group's geometries) and answers go through one
//! scratch buffer of `i32`s in linear memory: `pw_cj_scratch(len)` makes
//! it hold at least `len` (16 at least) and answers where it is. The page
//! keeps that pointer: no other call moves the buffer, so a drag step
//! allocates nothing at the boundary. A list is read from the buffer's
//! start before the answer is written over it. The `Armed` edges are bits:
//! left 1, right 2, top 4.

use std::cell::Cell;

use zydra_proto::common::Rect;
use zydra_proto::cosmoja::snap::{self, Armed, Reach, SharedEdge};
use zydra_proto::cosmoja::{self, Geometry, Point, SnapZone, WindowState, drag};

/// The scratch buffer's least length: every fixed answer fits.
const SCRATCH_MIN: usize = 16;

// Each is taken out for one call and put back at its end (no export calls
// another), which moves the `Vec` and never its contents.
thread_local! {
    static SCRATCH: Cell<Vec<i32>> = const { Cell::new(Vec::new()) };
    /// The geometries a list call reads, kept so their room is reused.
    static GEOMETRIES: Cell<Vec<Geometry>> = const { Cell::new(Vec::new()) };
    /// `0..count`, the members of a group made of every geometry given.
    static MEMBERS: Cell<Vec<usize>> = const { Cell::new(Vec::new()) };
}

/// Makes the scratch buffer hold at least `len` `i32`s; answers its start.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_scratch(len: usize) -> *mut i32 {
    let mut scratch = SCRATCH.take();
    let len = len.max(SCRATCH_MIN);
    if scratch.len() < len {
        scratch.resize(len, 0);
    }
    let ptr = scratch.as_mut_ptr();
    SCRATCH.set(scratch);
    ptr
}

/// The scratch buffer, for `SCRATCH.set` to put back.
fn take_scratch() -> Vec<i32> {
    let mut scratch = SCRATCH.take();
    // Only before the page ever asked for it: no pointer to keep yet.
    if scratch.len() < SCRATCH_MIN {
        scratch.resize(SCRATCH_MIN, 0);
    }
    scratch
}

/// A fixed answer at the buffer's start.
fn answer(values: &[i32]) {
    let mut scratch = take_scratch();
    scratch[..values.len()].copy_from_slice(values);
    SCRATCH.set(scratch);
}

fn short(value: i32) -> i16 {
    value.clamp(i16::MIN.into(), i16::MAX.into()) as i16
}

fn size(value: i32) -> u16 {
    value.clamp(0, u16::MAX.into()) as u16
}

fn geometry(x: i32, y: i32, w: i32, h: i32) -> Geometry {
    Geometry { x: short(x), y: short(y), w: size(w), h: size(h) }
}

fn rect(left: i32, top: i32, width: i32, height: i32) -> Rect {
    Rect { left, top, width: size(width), height: size(height) }
}

fn point(x: i32, y: i32) -> Point {
    Point { x: short(x), y: short(y) }
}

fn armed(bits: i32) -> Armed {
    Armed { left: bits & 1 != 0, right: bits & 2 != 0, top: bits & 4 != 0 }
}

fn armed_bits(armed: Armed) -> i32 {
    i32::from(armed.left) | i32::from(armed.right) << 1 | i32::from(armed.top) << 2
}

fn geometry_values(g: Geometry) -> [i32; 4] {
    [g.x.into(), g.y.into(), g.w.into(), g.h.into()]
}

fn rect_values(r: Rect) -> [i32; 4] {
    [r.left, r.top, r.width.into(), r.height.into()]
}

/// The first `count` geometries of the buffer (as many as it holds), in
/// `GEOMETRIES`' room, for `GEOMETRIES.set` to put back.
fn read_geometries(scratch: &[i32], count: i32) -> Vec<Geometry> {
    let count = usize::try_from(count).unwrap_or(0).min(scratch.len() / 4);
    let mut geometries = GEOMETRIES.take();
    geometries.clear();
    geometries.extend(scratch[..4 * count].chunks_exact(4).map(|g| geometry(g[0], g[1], g[2], g[3])));
    geometries
}

/// `0..count` in `MEMBERS`' room, for `MEMBERS.set` to put back.
fn every_member(count: usize) -> Vec<usize> {
    let mut members = MEMBERS.take();
    members.clear();
    members.extend(0..count);
    members
}

/// `cosmoja::work_area` of a screen `cols` by `rows`: a rect.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_work_area(cols: i32, rows: i32) {
    answer(&rect_values(cosmoja::work_area(size(cols), size(rows))));
}

/// `cosmoja::window_frame_halves` (`frame_halves` for any `state` but
/// maximised): left, top, right, bottom in half cells.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pw_cj_frame_halves(x: i32, y: i32, w: i32, h: i32, state: i32, left: i32, top: i32, width: i32, height: i32) {
    let state = WindowState(state.clamp(0, 255) as u8);
    let halves = cosmoja::window_frame_halves(geometry(x, y, w, h), state, rect(left, top, width, height));
    answer(&[halves.left, halves.top, halves.right, halves.bottom]);
}

/// `cosmoja::window_frame` (`frame_rect` for any `state` but maximised):
/// a rect.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pw_cj_frame_rect(x: i32, y: i32, w: i32, h: i32, state: i32, left: i32, top: i32, width: i32, height: i32) {
    let state = WindowState(state.clamp(0, 255) as u8);
    answer(&rect_values(cosmoja::window_frame(geometry(x, y, w, h), state, rect(left, top, width, height))));
}

/// `cosmoja::keep_size(moved, from, work_area)`: a geometry.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pw_cj_keep_size(
    mx: i32,
    my: i32,
    mw: i32,
    mh: i32,
    fx: i32,
    fy: i32,
    fw: i32,
    fh: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) {
    let kept = cosmoja::keep_size(geometry(mx, my, mw, mh), geometry(fx, fy, fw, fh), rect(left, top, width, height));
    answer(&geometry_values(kept));
}

/// `cosmoja::point_at` for a pointer anywhere in a cell (`col`, `row` with
/// fractions): x, y. The cells are cut into parts, a multiple of 120 where
/// the work area's longer side leaves room in an `i16`, so tenths, eighths
/// and thirds of a cell count exactly (a CSS pixel of a 10 px cell); any
/// other fraction is off by under a tenth of a thousandth on a screen of a
/// few hundred cells.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_point_at(left: i32, top: i32, width: i32, height: i32, col: f64, row: f64) {
    let (width, height) = (width.clamp(1, i32::from(i16::MAX)), height.clamp(1, i32::from(i16::MAX)));
    let most = i32::from(i16::MAX) / width.max(height);
    let parts = if most >= 120 { most - most % 120 } else { most };
    // As far off the work area as an `i16` of thousandths reaches, and no
    // further: `point_at` multiplies by a thousand in an `i32`.
    let along = |at: f64, start: i32, len: i32| {
        let start = i64::from(start) * i64::from(parts);
        let reach = 33 * i64::from(len * parts);
        ((at * f64::from(parts)).round() as i64).clamp(start - reach, start + reach) as i32
    };
    let area = Rect {
        left: left.saturating_mul(parts),
        top: top.saturating_mul(parts),
        width: (width * parts) as u16,
        height: (height * parts) as u16,
    };
    let at = cosmoja::point_at(area, along(col, left, width), along(row, top, height));
    answer(&[at.x.into(), at.y.into()]);
}

/// `cosmoja::dock_item_rects`: `count` rects, as many as the buffer holds
/// (`pw_cj_scratch(4 * count)` first). Answers how many it wrote.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_dock_item_rects(cols: i32, rows: i32, count: i32) -> i32 {
    let mut out = take_scratch();
    let count = usize::try_from(count).unwrap_or(0).min(out.len() / 4);
    for (index, item) in cosmoja::dock_item_rects(size(cols), size(rows), count).enumerate() {
        out[4 * index..4 * index + 4].copy_from_slice(&rect_values(item));
    }
    SCRATCH.set(out);
    count as i32
}

/// `snap::Reach::for_cells` of a work area `cols` by `rows`: x, y.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_reach(cols: i32, rows: i32) {
    let reach = Reach::for_cells(size(cols), size(rows));
    answer(&[reach.x, reach.y]);
}

/// `armed.step(pointer, reach)` on the `armed` bits; answers the new bits.
/// From 0 it is `Armed::at_start`.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_armed(bits: i32, px: i32, py: i32, rx: i32, ry: i32) -> i32 {
    let mut state = armed(bits);
    state.step(point(px, py), Reach { x: rx, y: ry });
    armed_bits(state)
}

/// `snap::screen_zone(pointer, reach, armed)`: the zone, or -1 for none.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_screen_zone(px: i32, py: i32, rx: i32, ry: i32, bits: i32) -> i32 {
    snap::screen_zone(point(px, py), Reach { x: rx, y: ry }, armed(bits)).map_or(-1, |zone| zone.0.into())
}

/// `snap::zone_geometry(zone)`: 1 with the geometry, 0 for none.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_zone_geometry(zone: i32) -> i32 {
    let Ok(zone) = u8::try_from(zone) else { return 0 };
    let Some(g) = snap::zone_geometry(SnapZone(zone)) else { return 0 };
    answer(&geometry_values(g));
    1
}

/// `snap::align(geometry, moving, others, reach)` with `count` others in
/// the buffer: the geometry; answers 1 when a neighbour pulled.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pw_cj_align(x: i32, y: i32, w: i32, h: i32, moving: i32, count: i32, rx: i32, ry: i32) -> i32 {
    let mut scratch = take_scratch();
    let others = read_geometries(&scratch, count);
    let (aligned, neighbour) = snap::align(geometry(x, y, w, h), moving.clamp(0, 255) as u8, &others, Reach { x: rx, y: ry });
    GEOMETRIES.set(others);
    scratch[..4].copy_from_slice(&geometry_values(aligned));
    SCRATCH.set(scratch);
    i32::from(neighbour)
}

/// `cosmoja::min_size(cols, rows)`: w, h.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_min_size(cols: i32, rows: i32) {
    let (w, h) = cosmoja::min_size(size(cols), size(rows));
    answer(&[w.into(), h.into()]);
}

/// `cosmoja::clamp(geometry, min_w, min_h)`: a geometry.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_clamp(x: i32, y: i32, w: i32, h: i32, min_w: i32, min_h: i32) {
    answer(&geometry_values(cosmoja::clamp(geometry(x, y, w, h), size(min_w), size(min_h))));
}

/// `snap::move_shared_edge` over the `count` geometries in the buffer, all
/// of them the group's members: the vertical (`vertical` 1) or horizontal
/// edge at `at` goes to `to`. The geometries are written back in place;
/// answers the edge's new position.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_move_shared_edge(count: i32, vertical: i32, at: i32, to: i32, min_w: i32, min_h: i32) -> i32 {
    let edge = if vertical != 0 { SharedEdge::Vertical(at) } else { SharedEdge::Horizontal(at) };
    let mut scratch = take_scratch();
    let mut geometries = read_geometries(&scratch, count);
    let members = every_member(geometries.len());
    let moved = snap::move_shared_edge(&mut geometries, &members, edge, to, (size(min_w), size(min_h)));
    for (index, g) in geometries.iter().enumerate() {
        scratch[4 * index..4 * index + 4].copy_from_slice(&geometry_values(*g));
    }
    MEMBERS.set(members);
    GEOMETRIES.set(geometries);
    SCRATCH.set(scratch);
    moved
}

/// `snap::shared_edge_at` over the `count` geometries in the buffer, all
/// of them the group's members: 1 for a vertical edge, 2 for a horizontal
/// one, with its position first in the buffer; 0 for none.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_shared_edge_at(count: i32, px: i32, py: i32, rx: i32, ry: i32) -> i32 {
    let mut scratch = take_scratch();
    let geometries = read_geometries(&scratch, count);
    let members = every_member(geometries.len());
    let edge = snap::shared_edge_at(&geometries, &members, point(px, py), Reach { x: rx, y: ry });
    MEMBERS.set(members);
    GEOMETRIES.set(geometries);
    let (kind, at) = match edge {
        Some(SharedEdge::Vertical(x)) => (1, x),
        Some(SharedEdge::Horizontal(y)) => (2, y),
        None => (0, 0),
    };
    scratch[0] = at;
    SCRATCH.set(scratch);
    kind
}

/// `drag::dragged(start, moving, origin, pointer)`: a geometry.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pw_cj_dragged(x: i32, y: i32, w: i32, h: i32, moving: i32, ox: i32, oy: i32, px: i32, py: i32) {
    answer(&geometry_values(drag::dragged(geometry(x, y, w, h), moving.clamp(0, 255) as u8, point(ox, oy), point(px, py))));
}

/// `drag::shifted(start, from, to)`: a geometry.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pw_cj_shifted(x: i32, y: i32, w: i32, h: i32, fx: i32, fy: i32, tx: i32, ty: i32) {
    answer(&geometry_values(drag::shifted(geometry(x, y, w, h), point(fx, fy), point(tx, ty))));
}

/// `drag::restored_at(normal, origin)`: a geometry.
#[unsafe(no_mangle)]
pub extern "C" fn pw_cj_restored_at(x: i32, y: i32, w: i32, h: i32, ox: i32, oy: i32) {
    answer(&geometry_values(drag::restored_at(geometry(x, y, w, h), point(ox, oy))));
}

/// `drag::move_step` with `count` others in the buffer: where the window
/// shows (a geometry), then where a drop now puts it (a geometry); answers
/// the drop's zone, or -1 for none (the second geometry is then the
/// first).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub extern "C" fn pw_cj_move_step(
    gx: i32,
    gy: i32,
    gw: i32,
    gh: i32,
    sx: i32,
    sy: i32,
    sw: i32,
    sh: i32,
    px: i32,
    py: i32,
    bits: i32,
    rx: i32,
    ry: i32,
    min_w: i32,
    min_h: i32,
    count: i32,
    left: i32,
    top: i32,
    width: i32,
    height: i32,
) -> i32 {
    let mut scratch = take_scratch();
    let others = read_geometries(&scratch, count);
    let (shown, zone) = drag::move_step(
        geometry(gx, gy, gw, gh),
        geometry(sx, sy, sw, sh),
        point(px, py),
        armed(bits),
        Reach { x: rx, y: ry },
        (size(min_w), size(min_h)),
        &others,
        rect(left, top, width, height),
    );
    GEOMETRIES.set(others);
    scratch[..4].copy_from_slice(&geometry_values(shown));
    scratch[4..8].copy_from_slice(&geometry_values(zone.map_or(shown, |(_, to)| to)));
    SCRATCH.set(scratch);
    zone.map_or(-1, |(zone, _)| zone.0.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect { left: 0, top: 1, width: 144, height: 37 };

    fn g(x: i16, y: i16, w: u16, h: u16) -> Geometry {
        Geometry { x, y, w, h }
    }

    /// The scratch buffer as the page sees it, at least `len` long.
    fn scratch(len: usize) -> &'static mut [i32] {
        let ptr = pw_cj_scratch(len);
        let buffer = SCRATCH.take();
        let held = buffer.len();
        SCRATCH.set(buffer);
        // SAFETY: the buffer is this thread's and holds `held` i32s at `ptr`
        // until a later `pw_cj_scratch` grows it; each test reads it before then.
        unsafe { std::slice::from_raw_parts_mut(ptr, held) }
    }

    fn out_geometry(at: usize) -> Geometry {
        let s = scratch(0);
        geometry(s[at], s[at + 1], s[at + 2], s[at + 3])
    }

    fn out_rect() -> Rect {
        let s = scratch(0);
        rect(s[0], s[1], s[2], s[3])
    }

    fn put(geometries: &[Geometry]) {
        let s = scratch(4 * geometries.len());
        for (index, g) in geometries.iter().enumerate() {
            s[4 * index..4 * index + 4].copy_from_slice(&geometry_values(*g));
        }
    }

    fn args(g: Geometry) -> (i32, i32, i32, i32) {
        (g.x.into(), g.y.into(), g.w.into(), g.h.into())
    }

    #[test]
    fn scratch_keeps_its_place_until_it_grows() {
        let first = pw_cj_scratch(4);
        assert_eq!(pw_cj_scratch(16), first, "16 is the least, already held");
        pw_cj_align(0, 0, 500, 500, 0, 0, 13, 54);
        pw_cj_move_step(0, 0, 500, 500, 0, 0, 500, 500, 10, 10, 0, 13, 54, 84, 109, 0, 0, 1, 144, 37);
        assert_eq!(pw_cj_scratch(0), first, "no call but pw_cj_scratch moves it");
        assert!(scratch(1000).len() >= 1000);
    }

    #[test]
    fn work_area_is_the_shared_one() {
        for (cols, rows) in [(144, 40), (80, 2), (0, 0), (300, 100)] {
            pw_cj_work_area(cols, rows);
            assert_eq!(out_rect(), cosmoja::work_area(cols as u16, rows as u16));
        }
    }

    #[test]
    fn frames_are_the_shared_ones() {
        for geometry in [g(0, 0, 500, 1000), g(500, 500, 500, 500), g(-120, 30, 333, 777), g(250, 120, 420, 560)] {
            let (x, y, w, h) = args(geometry);
            let area = (AREA.left, AREA.top, i32::from(AREA.width), i32::from(AREA.height));
            for state in [WindowState::NORMAL, WindowState::MAXIMISED, WindowState::MINIMISED] {
                pw_cj_frame_halves(x, y, w, h, state.0.into(), area.0, area.1, area.2, area.3);
                let halves = cosmoja::window_frame_halves(geometry, state, AREA);
                assert_eq!(scratch(0)[..4], [halves.left, halves.top, halves.right, halves.bottom]);
                pw_cj_frame_rect(x, y, w, h, state.0.into(), area.0, area.1, area.2, area.3);
                assert_eq!(out_rect(), cosmoja::window_frame(geometry, state, AREA));
            }
        }
    }

    #[test]
    fn keep_size_is_the_shared_one() {
        let from = g(250, 120, 420, 560);
        for moved in [g(0, 0, 420, 560), g(3, 1, 420, 560), g(700, 500, 420, 560), g(-50, 40, 400, 590)] {
            let (mx, my, mw, mh) = args(moved);
            let (fx, fy, fw, fh) = args(from);
            pw_cj_keep_size(mx, my, mw, mh, fx, fy, fw, fh, AREA.left, AREA.top, AREA.width.into(), AREA.height.into());
            assert_eq!(out_geometry(0), cosmoja::keep_size(moved, from, AREA));
        }
    }

    #[test]
    fn point_at_is_the_shared_one_on_whole_cells_and_keeps_fractions() {
        for (col, row) in [(0, 1), (72, 19), (143, 37), (-5, -3), (400, 90)] {
            pw_cj_point_at(AREA.left, AREA.top, AREA.width.into(), AREA.height.into(), col.into(), row.into());
            let at = cosmoja::point_at(AREA, col, row);
            assert_eq!(scratch(0)[..2], [i32::from(at.x), i32::from(at.y)]);
        }
        // Half a cell past column 72 of 144: 503.47 thousandths, truncated.
        pw_cj_point_at(AREA.left, AREA.top, AREA.width.into(), AREA.height.into(), 72.5, 1.0);
        assert_eq!(scratch(0)[..2], [503, 0]);
        // Far off the screen it saturates, never overflows.
        pw_cj_point_at(0, 1, 144, 37, 1e12, -1e12);
        assert_eq!(scratch(0)[..2], [i32::from(i16::MAX), i32::from(i16::MIN)]);
        pw_cj_point_at(0, 1, 0, 0, 3.0, 2.0);
        assert_eq!(scratch(0)[..2], [3000, 1000]);
    }

    #[test]
    fn dock_item_rects_are_the_shared_ones_as_far_as_the_buffer_holds() {
        scratch(4 * 9);
        assert_eq!(pw_cj_dock_item_rects(144, 40, 9), 9);
        let s = scratch(0);
        for (index, item) in cosmoja::dock_item_rects(144, 40, 9).enumerate() {
            assert_eq!(rect(s[4 * index], s[4 * index + 1], s[4 * index + 2], s[4 * index + 3]), item);
        }
        let room = (scratch(0).len() / 4) as i32;
        assert_eq!(pw_cj_dock_item_rects(144, 40, room + 5), room);
        assert_eq!(pw_cj_dock_item_rects(144, 40, -1), 0);
    }

    #[test]
    fn reach_and_min_size_are_the_shared_ones() {
        for (cols, rows) in [(144, 37), (1, 1), (0, 0), (500, 200)] {
            pw_cj_reach(cols, rows);
            let reach = Reach::for_cells(cols as u16, rows as u16);
            assert_eq!(scratch(0)[..2], [reach.x, reach.y]);
            pw_cj_min_size(cols, rows);
            let (w, h) = cosmoja::min_size(cols as u16, rows as u16);
            assert_eq!(scratch(0)[..2], [i32::from(w), i32::from(h)]);
        }
    }

    #[test]
    fn armed_steps_as_the_shared_one() {
        let reach = Reach::for_cells(144, 37);
        for bits in 0..8 {
            for (x, y) in [(0, 0), (5, 500), (500, 5), (995, 500), (-3, -3), (1003, 40), (500, 500)] {
                let mut expected = armed(bits);
                expected.step(point(x, y), reach);
                assert_eq!(pw_cj_armed(bits, x, y, reach.x, reach.y), armed_bits(expected));
            }
        }
        assert_eq!(armed(pw_cj_armed(0, 10, 0, reach.x, reach.y)), Armed::at_start(point(10, 0), reach));
    }

    #[test]
    fn zones_are_the_shared_ones() {
        let reach = Reach::for_cells(144, 37);
        for bits in [0, 1, 2, 4, 7] {
            for (x, y) in [(0, 500), (999, 500), (500, 0), (0, 50), (0, 950), (999, 50), (50, 0), (980, 0), (500, 500)] {
                let expected = snap::screen_zone(point(x, y), reach, armed(bits)).map_or(-1, |zone| i32::from(zone.0));
                assert_eq!(pw_cj_screen_zone(x, y, reach.x, reach.y, bits), expected);
            }
        }
        for zone in -1..10 {
            let expected = u8::try_from(zone).ok().and_then(|zone| snap::zone_geometry(SnapZone(zone)));
            assert_eq!(pw_cj_zone_geometry(zone) == 1, expected.is_some());
            if let Some(expected) = expected {
                assert_eq!(out_geometry(0), expected);
            }
        }
    }

    #[test]
    fn align_is_the_shared_one() {
        let reach = Reach::for_cells(144, 37);
        let others = [g(0, 0, 400, 1000), g(600, 0, 400, 500), g(600, 500, 400, 500)];
        for (geometry, moving) in [
            (g(408, 300, 150, 300), 0),
            (g(415, 300, 150, 300), 0),
            (g(12, 500, 300, 300), 0),
            (g(100, 100, 495, 500), 4),
            (g(405, 495, 190, 300), 8 | 1),
            (g(700, 0, 300, 300), 0),
        ] {
            put(&others);
            let (x, y, w, h) = args(geometry);
            let neighbour = pw_cj_align(x, y, w, h, moving.into(), others.len() as i32, reach.x, reach.y);
            let (expected, pulled) = snap::align(geometry, moving, &others, reach);
            assert_eq!((out_geometry(0), neighbour == 1), (expected, pulled));
        }
        // No others: the screen's edges alone.
        let neighbour = pw_cj_align(12, 500, 300, 300, 0, 0, reach.x, reach.y);
        assert_eq!((out_geometry(0), neighbour), (g(0, 500, 300, 300), 0));
    }

    #[test]
    fn clamp_is_the_shared_one() {
        for geometry in [g(-900, -40, 5, 5), g(950, 990, 2000, 2000), g(100, 100, 300, 300), g(-300, 500, 400, 30)] {
            let (x, y, w, h) = args(geometry);
            pw_cj_clamp(x, y, w, h, 84, 109);
            assert_eq!(out_geometry(0), cosmoja::clamp(geometry, 84, 109));
        }
        // Out of the fields' ranges: saturated, then clamped.
        pw_cj_clamp(100_000, -100_000, -5, 100_000, 84, 109);
        assert_eq!(out_geometry(0), cosmoja::clamp(g(i16::MAX, i16::MIN, 0, u16::MAX), 84, 109));
    }

    #[test]
    fn shared_edges_are_the_shared_ones() {
        let group = [g(0, 0, 500, 1000), g(500, 0, 500, 500), g(500, 500, 500, 500)];
        for (vertical, at, to) in [(1, 500, 600), (1, 500, 10), (1, 500, 990), (0, 500, 300), (0, 500, 0), (1, 300, 400)] {
            put(&group);
            let edge = pw_cj_move_shared_edge(group.len() as i32, vertical, at, to, 84, 109);
            let mut expected = group;
            let line = if vertical == 1 { SharedEdge::Vertical(at) } else { SharedEdge::Horizontal(at) };
            let moved = snap::move_shared_edge(&mut expected, &[0, 1, 2], line, to, (84, 109));
            assert_eq!(edge, moved);
            for (index, g) in expected.iter().enumerate() {
                assert_eq!(out_geometry(4 * index), *g);
            }
        }
        let reach = Reach::for_cells(144, 37);
        for (x, y) in [(502, 200), (700, 497), (200, 500), (900, 900)] {
            put(&group);
            let kind = pw_cj_shared_edge_at(group.len() as i32, x, y, reach.x, reach.y);
            let expected = snap::shared_edge_at(&group, &[0, 1, 2], point(x, y), reach);
            let got = match kind {
                1 => Some(SharedEdge::Vertical(scratch(0)[0])),
                2 => Some(SharedEdge::Horizontal(scratch(0)[0])),
                _ => None,
            };
            assert_eq!(got, expected);
        }
    }

    #[test]
    fn drags_are_the_shared_ones() {
        let start = g(250, 120, 420, 560);
        let (x, y, w, h) = args(start);
        for moving in [0u8, 1, 2, 4, 8, 5, 9, 15] {
            for (px, py) in [(300, 200), (-800, 900), (1200, -300), (250, 120)] {
                pw_cj_dragged(x, y, w, h, moving.into(), 250, 120, px, py);
                assert_eq!(out_geometry(0), drag::dragged(start, moving, point(250, 120), point(px, py)));
                pw_cj_shifted(x, y, w, h, 250, 120, px, py);
                assert_eq!(out_geometry(0), drag::shifted(start, point(250, 120), point(px, py)));
            }
        }
        for ox in [-20, 0, 333, 500, 999, 1020] {
            pw_cj_restored_at(x, y, w, h, ox, 0);
            assert_eq!(out_geometry(0), drag::restored_at(start, point(ox, 0)));
        }
    }

    #[test]
    fn move_step_is_the_shared_one() {
        let reach = Reach::for_cells(144, 37);
        let min = cosmoja::min_size(144, 37);
        let start = g(250, 120, 420, 560);
        let others = [g(0, 0, 200, 1000), g(700, 0, 300, 600)];
        for (geometry, pointer, bits) in [
            (g(30, 200, 420, 560), point(40, 300), 7),
            (g(205, 200, 420, 560), point(300, 300), 7),
            (g(255, 125, 420, 560), point(300, 300), 7),
            (g(500, 0, 420, 560), point(600, 3), 7),
            (g(500, 0, 420, 560), point(600, 3), 3),
            (g(-900, -50, 420, 560), point(-5, 500), 1),
        ] {
            put(&others);
            let (gx, gy, gw, gh) = args(geometry);
            let (sx, sy, sw, sh) = args(start);
            let zone = pw_cj_move_step(
                gx,
                gy,
                gw,
                gh,
                sx,
                sy,
                sw,
                sh,
                pointer.x.into(),
                pointer.y.into(),
                bits,
                reach.x,
                reach.y,
                min.0.into(),
                min.1.into(),
                others.len() as i32,
                AREA.left,
                AREA.top,
                AREA.width.into(),
                AREA.height.into(),
            );
            let (shown, expected) = drag::move_step(geometry, start, pointer, armed(bits), reach, min, &others, AREA);
            assert_eq!(out_geometry(0), shown);
            assert_eq!(zone, expected.map_or(-1, |(zone, _)| i32::from(zone.0)));
            assert_eq!(out_geometry(4), expected.map_or(shown, |(_, to)| to));
        }
    }
}
