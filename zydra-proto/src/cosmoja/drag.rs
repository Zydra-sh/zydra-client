// SPDX-License-Identifier: AGPL-3.0-only
//! The arithmetic of a Cosmoja drag, in thousandths of the work area:
//! where the pointer's travel puts a window, where a maximised window comes
//! back to its size under the pointer, and what a title bar move would drop
//! into. The guest decides a drag with these; a client calls them to draw
//! the same window and snap preview before the guest answers.

use super::snap::{Armed, Reach, align, screen_zone, zone_geometry};
use super::{Geometry, Point, SCALE, SnapZone, clamp, edges, keep_size};
use crate::common::Rect;

/// Where a drag that began at `origin` on a window at `start` puts it with
/// the pointer at `pointer`: moved by the pointer's travel ([`shifted`])
/// for a move (`moving` 0), else with the dragged [`edges`] following the
/// pointer, at least a thousandth wide and tall, within `-SCALE..=SCALE`.
pub fn dragged(start: Geometry, moving: u8, origin: Point, pointer: Point) -> Geometry {
    let dx = i32::from(pointer.x) - i32::from(origin.x);
    let dy = i32::from(pointer.y) - i32::from(origin.y);
    if moving == 0 {
        return shifted(start, origin, pointer);
    }
    let (mut x0, mut y0, mut x1, mut y1) = (i32::from(start.x), i32::from(start.y), start.right(), start.bottom());
    if moving & edges::LEFT != 0 {
        x0 = (x0 + dx).min(x1 - 1);
    }
    if moving & edges::RIGHT != 0 {
        x1 = (x1 + dx).max(x0 + 1);
    }
    if moving & edges::TOP != 0 {
        y0 = (y0 + dy).min(y1 - 1);
    }
    if moving & edges::BOTTOM != 0 {
        y1 = (y1 + dy).max(y0 + 1);
    }
    let scale = i32::from(SCALE);
    Geometry {
        x: x0.clamp(-scale, scale) as i16,
        y: y0.clamp(-scale, scale) as i16,
        w: (x1 - x0).clamp(1, scale) as u16,
        h: (y1 - y0).clamp(1, scale) as u16,
    }
}

/// `start` moved by the pointer's travel from `from` to `to`.
pub fn shifted(start: Geometry, from: Point, to: Point) -> Geometry {
    let at = |v: i16, d: i32| (i32::from(v) + d).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
    Geometry { x: at(start.x, i32::from(to.x) - i32::from(from.x)), y: at(start.y, i32::from(to.y) - i32::from(from.y)), ..start }
}

/// Where a maximised window comes back to its normal geometry `normal`
/// when a drag pressed its title bar at `origin`: the maximised window
/// spans the work area, so the pressed point lies `origin.x` thousandths
/// along it, and stays as far along the restored window. The top is the
/// work area's top. The move goes on from there ([`shifted`] from
/// `origin`).
pub fn restored_at(normal: Geometry, origin: Point) -> Geometry {
    let along = f64::from(origin.x) / f64::from(SCALE);
    Geometry { x: round(f64::from(origin.x) - along * f64::from(normal.w)) as i16, y: 0, ..normal }
}

/// `value` rounded to the nearest whole number, halves away from zero, as
/// `f64::round`, which `core` lacks. Subtracting the truncated part is
/// exact, so the comparison with a half is too.
fn round(value: f64) -> f64 {
    let whole = value as i64 as f64;
    let rest = value - whole;
    if rest >= 0.5 {
        whole + 1.0
    } else if rest <= -0.5 {
        whole - 1.0
    } else {
        whole
    }
}

/// One step of a title bar move. `geometry` is where the pointer's travel
/// puts the window ([`dragged`], or a client's own), `start` its geometry
/// when the drag began, `min` the least size ([`super::min_size`]),
/// `others` the other visible windows of its row and `work_area` the work
/// area in cells.
///
/// Returns where the window shows: kept usable ([`clamp`]) and as many
/// columns and rows as at `start` ([`keep_size`]), since a move must not
/// reflow its terminal. And the zone a drop now lands in with where the
/// window goes: the screen zone under the pointer on an `armed` edge
/// ([`screen_zone`], [`zone_geometry`]; `MAXIMISE` maximises instead),
/// else `NEIGHBOUR` where a neighbour's edge pulls the window ([`align`]),
/// once it travelled more than `reach` from `start` on either axis: a
/// nudge smaller than that stays where it is dropped, or the edge it left
/// would pull it back.
#[allow(clippy::too_many_arguments)]
pub fn move_step(
    geometry: Geometry,
    start: Geometry,
    pointer: Point,
    armed: Armed,
    reach: Reach,
    min: (u16, u16),
    others: &[Geometry],
    work_area: Rect,
) -> (Geometry, Option<(SnapZone, Geometry)>) {
    let geometry = keep_size(clamp(geometry, min.0, min.1), start, work_area);
    let zone = screen_zone(pointer, reach, armed).and_then(|zone| zone_geometry(zone).map(|to| (zone, to))).or_else(|| {
        let travelled = (i32::from(geometry.x) - i32::from(start.x)).abs() > reach.x
            || (i32::from(geometry.y) - i32::from(start.y)).abs() > reach.y;
        let (aligned, neighbour) = align(geometry, 0, others, reach);
        let aligned = keep_size(aligned, start, work_area);
        (travelled && neighbour && aligned != geometry).then_some((SnapZone::NEIGHBOUR, aligned))
    });
    (geometry, zone)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cosmoja::{frame_rect, min_size, work_area};

    const START: Geometry = Geometry { x: 100, y: 100, w: 400, h: 400 };

    #[test]
    fn a_drag_without_travel_leaves_the_window_and_edges_follow_the_pointer() {
        let origin = Point { x: 300, y: 100 };
        for moving in 0..=edges::ALL {
            assert_eq!(dragged(START, moving, origin, origin), START, "{moving}");
        }
        assert_eq!(dragged(START, 0, origin, Point { x: 350, y: 80 }), Geometry { x: 150, y: 80, w: 400, h: 400 });
        let grown = dragged(START, edges::RIGHT | edges::BOTTOM, origin, Point { x: 400, y: 150 });
        assert_eq!(grown, Geometry { x: 100, y: 100, w: 500, h: 450 });
        // A left edge pulled past the right one stops a thousandth short of it.
        assert_eq!(dragged(START, edges::LEFT, origin, Point { x: 900, y: 100 }), Geometry { x: 499, y: 100, w: 1, h: 400 });
    }

    #[test]
    fn a_restored_window_keeps_the_pressed_point_as_far_along() {
        for x in (0..=1000).step_by(13) {
            for w in (100..=1000).step_by(37) {
                let normal = Geometry { x: 0, y: 300, w, h: 500 };
                let restored = restored_at(normal, Point { x, y: 4 });
                let pressed = f64::from(restored.x) + f64::from(x) / 1000.0 * f64::from(w);
                assert!((pressed - f64::from(x)).abs() <= 0.5 + 1e-9, "{x} {w}: {restored:?}");
                assert_eq!((restored.y, restored.w, restored.h), (0, w, 500));
            }
        }
    }

    #[test]
    fn halves_round_away_from_zero() {
        for (value, rounded) in [(2.5, 3.0), (-2.5, -3.0), (2.4999, 2.0), (-0.5, -1.0), (0.49999999999999994, 0.0), (7.0, 7.0)] {
            assert_eq!(round(value), rounded, "{value}");
        }
    }

    #[test]
    fn a_move_snaps_to_a_zone_or_a_neighbour_it_travelled_to_and_keeps_its_cells() {
        let area = work_area(100, 43);
        let min = min_size(area.width, area.height);
        let reach = Reach::for_cells(area.width, area.height);
        let neighbour = Geometry { x: 0, y: 0, w: 400, h: 1000 };
        let pointer = Point { x: 500, y: 500 };
        // Into the left edge: the left half.
        let (_, zone) = move_step(START, START, Point { x: 0, y: 500 }, Armed::ALL, reach, min, &[], area);
        assert_eq!(zone, Some((SnapZone::LEFT, Geometry { x: 0, y: 0, w: 500, h: 1000 })));
        // Within a cell of a neighbour's edge after real travel: pulled onto it.
        let from = Geometry { x: 600, y: 300, w: 300, h: 300 };
        let moved = Geometry { x: 408, ..from };
        let (shown, zone) = move_step(moved, from, pointer, Armed::ALL, reach, min, &[neighbour], area);
        assert_eq!(shown, moved);
        let (zone, to) = zone.unwrap();
        assert_eq!((zone, to.x), (SnapZone::NEIGHBOUR, 400));
        assert_eq!(frame_rect(to, area).width, frame_rect(from, area).width);
        // A nudge inside the reach stays where it is dropped.
        let nudged = Geometry { x: 410, ..from };
        let (_, zone) = move_step(nudged, Geometry { x: 400, ..from }, pointer, Armed::ALL, reach, min, &[neighbour], area);
        assert_eq!(zone, None);
    }
}
