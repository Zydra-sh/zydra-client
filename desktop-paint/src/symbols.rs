// SPDX-License-Identifier: AGPL-3.0-only
//! The symbols panels draw as icons (`zydra_proto::scene::Symbol`, by
//! number): the desktop strokes them into its own panels, and a client that
//! draws the desktop's shapes itself (the native client's Kitty tier)
//! strokes the same ones from the number the scene names.

use crate::canvas::IconFrame;

/// The side of a symbol's icon, in pixels.
pub const ICON_SIZE: u32 = 48;

/// The symbol numbered `number` (`zydra_proto::scene::Symbol`) as a square
/// icon stroked in `color`; `None` for a number with no drawing.
pub fn icon(number: u16, color: [u8; 3]) -> Option<IconFrame> {
    distance(number, (0.0, 0.0))?;
    stroked(|point| distance(number, point).unwrap_or(f32::MAX), color)
}

/// A terminal app's icon in the symbols' line style: a rounded screen
/// with a prompt and a cursor line, stroked in `color`. A desktop that has
/// no picture of its own for a terminal window shows it (the local
/// desktop's title bars and dock).
pub fn terminal_icon(color: [u8; 3]) -> Option<IconFrame> {
    stroked(
        |point| {
            rounded_box(point, (24.0, 24.0), (17.0, 15.0), 4.0).min(segments_at(point, &[((15.0, 18.0), (21.0, 24.0)), ((21.0, 24.0), (15.0, 30.0)), ((24.0, 31.0), (32.0, 31.0))]))
        },
        color,
    )
}

/// A 48 px square icon of the line `distance` measures to, stroked in
/// `color`.
fn stroked(distance: impl Fn((f32, f32)) -> f32, color: [u8; 3]) -> Option<IconFrame> {
    const STROKE: f32 = 4.5;
    let mut rgba = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let coverage = (STROKE / 2.0 + 0.5 - distance((x as f32 + 0.5, y as f32 + 0.5))).clamp(0.0, 1.0);
            rgba.extend_from_slice(&[color[0], color[1], color[2], (coverage * 255.0).round() as u8]);
        }
    }
    IconFrame::new(ICON_SIZE, ICON_SIZE, rgba).ok()
}

fn segments_at(point: (f32, f32), lines: &[((f32, f32), (f32, f32))]) -> f32 {
    lines.iter().map(|(a, b)| segment(point, *a, *b)).fold(f32::MAX, f32::min)
}

/// Distance from `point` to symbol `number`'s centre line, on a 48 px grid.
fn distance(number: u16, point: (f32, f32)) -> Option<f32> {
    let segments = |lines: &[((f32, f32), (f32, f32))]| lines.iter().map(|(a, b)| segment(point, *a, *b)).fold(f32::MAX, f32::min);
    let ring = |center: (f32, f32), radius: f32| (length(point, center) - radius).abs();
    Some(match number {
        // Apps
        1 => [(15.0, 15.0), (33.0, 15.0), (15.0, 33.0), (33.0, 33.0)].into_iter().map(|center| square(point, center, 6.0)).fold(f32::MAX, f32::min),
        // Account
        2 => {
            let shoulders = if point.1 < 40.0 { ring((24.0, 44.0), 15.0) } else { f32::MAX };
            ring((24.0, 18.0), 8.0).min(shoulders)
        }
        // Download
        3 => segments(&[
            ((24.0, 7.0), (24.0, 30.0)),
            ((15.0, 22.0), (24.0, 31.0)),
            ((33.0, 22.0), (24.0, 31.0)),
            ((8.0, 32.0), (8.0, 40.0)),
            ((8.0, 40.0), (40.0, 40.0)),
            ((40.0, 40.0), (40.0, 32.0)),
        ]),
        // Gear: six broad teeth, capsules wider than the stroke, so the
        // gear does not read as a sun at icon size.
        4 => {
            let teeth = (0..6)
                .map(|index| {
                    let angle = index as f32 * std::f32::consts::FRAC_PI_3;
                    let (sin, cos) = angle.sin_cos();
                    segment(point, (24.0 + 14.0 * cos, 24.0 + 14.0 * sin), (24.0 + 16.0 * cos, 24.0 + 16.0 * sin)) - 3.0
                })
                .fold(f32::MAX, f32::min);
            ring((24.0, 24.0), 12.0).min(ring((24.0, 24.0), 5.0)).min(teeth)
        }
        // Power: the arc leaves a gap of 35 degrees either side of straight
        // up.
        5 => {
            let (dx, dy) = (point.0 - 24.0, point.1 - 25.0);
            let arc = if dy < 0.0 && dx.abs() < -dy * 0.7 { f32::MAX } else { ring((24.0, 25.0), 15.0) };
            arc.min(segment(point, (24.0, 6.0), (24.0, 22.0)))
        }
        // Exit
        6 => segments(&[
            ((22.0, 8.0), (9.0, 8.0)),
            ((9.0, 8.0), (9.0, 40.0)),
            ((9.0, 40.0), (22.0, 40.0)),
            ((18.0, 24.0), (40.0, 24.0)),
            ((32.0, 16.0), (40.0, 24.0)),
            ((32.0, 32.0), (40.0, 24.0)),
        ]),
        // Search
        7 => ring((20.0, 20.0), 11.0).min(segment(point, (28.5, 28.5), (40.0, 40.0))),
        // Phone
        8 => rounded_box(point, (24.0, 24.0), (11.0, 18.0), 4.0).min(segment(point, (21.0, 36.0), (27.0, 36.0))),
        // Lock: a shackle arc over a rounded body with a keyhole.
        9 => {
            let shackle = if point.1 <= 22.0 { ring((24.0, 18.0), 8.5) } else { f32::MAX };
            let legs = segments(&[((15.5, 18.0), (15.5, 23.0)), ((32.5, 18.0), (32.5, 23.0))]);
            shackle.min(legs).min(rounded_box(point, (24.0, 32.0), (13.0, 9.0), 3.0)).min(segment(point, (24.0, 30.0), (24.0, 35.0)))
        }
        // Folder: a tab on the left of the lid over a rounded box.
        10 => rounded_box(point, (24.0, 27.0), (17.0, 12.0), 3.0).min(segments(&[((7.0, 15.0), (7.0, 11.0)), ((7.0, 11.0), (19.0, 11.0)), ((19.0, 11.0), (22.0, 15.0))])),
        // File: a sheet with its top right corner folded.
        11 => segments(&[
            ((12.0, 6.0), (28.0, 6.0)),
            ((28.0, 6.0), (37.0, 15.0)),
            ((37.0, 15.0), (37.0, 42.0)),
            ((37.0, 42.0), (12.0, 42.0)),
            ((12.0, 42.0), (12.0, 6.0)),
            ((28.0, 6.0), (28.0, 15.0)),
            ((28.0, 15.0), (37.0, 15.0)),
        ]),
        // Globe: a circle with its equator and a narrow meridian ellipse.
        12 => {
            let (dx, dy) = (point.0 - 24.0, point.1 - 24.0);
            let meridian = ((dx / 0.45).hypot(dy) - 16.0).abs() * 0.45;
            ring((24.0, 24.0), 16.0).min(meridian).min(segment(point, (8.0, 24.0), (40.0, 24.0)))
        }
        // Play and Pause are filled shapes: no distance inside them, so the
        // stroke only rounds their corners.
        13 => triangle(point, [(17.0, 13.0), (17.0, 35.0), (35.0, 24.0)]),
        14 => filled_box(point, (17.0, 24.0), (3.0, 11.0)).min(filled_box(point, (31.0, 24.0), (3.0, 11.0))),
        // Previous, Next
        15 => segments(&[((13.0, 13.0), (13.0, 35.0)), ((33.0, 13.0), (22.0, 24.0)), ((22.0, 24.0), (33.0, 35.0))]),
        16 => segments(&[((35.0, 13.0), (35.0, 35.0)), ((15.0, 13.0), (26.0, 24.0)), ((26.0, 24.0), (15.0, 35.0))]),
        // Branch: two dots on a stem and a third whose limb curves into it.
        17 => {
            let curve = (0..8)
                .map(|step| {
                    let at = |t: f32| {
                        let (a, c, b) = ((33.0, 18.0), (33.0, 31.0), (16.0, 31.0));
                        let u = 1.0 - t;
                        (u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1)
                    };
                    segment(point, at(step as f32 / 8.0), at((step + 1) as f32 / 8.0))
                })
                .fold(f32::MAX, f32::min);
            ring((16.0, 11.0), 4.0).min(ring((16.0, 37.0), 4.0)).min(ring((33.0, 13.0), 4.0)).min(segment(point, (16.0, 15.0), (16.0, 33.0))).min(curve)
        }
        // Back: an arrow pointing left whose tail turns down and back.
        18 => {
            let turn = if point.0 >= 29.0 { ring((29.0, 27.5), 9.5) } else { f32::MAX };
            turn.min(segments(&[((19.0, 11.0), (12.0, 18.0)), ((12.0, 18.0), (19.0, 25.0)), ((12.0, 18.0), (29.0, 18.0)), ((29.0, 37.0), (17.0, 37.0))]))
        }
        // History: a clock face open at the upper left, where an arrow head
        // points down the left side: time running backwards.
        19 => {
            let (dx, dy) = (point.0 - 25.0, point.1 - 24.0);
            let face = if dx < 0.0 && dy < 0.0 && -dy <= -dx * 1.5 { f32::MAX } else { ring((25.0, 24.0), 15.0) };
            face.min(segments(&[((5.0, 19.0), (10.0, 25.0)), ((10.0, 25.0), (15.0, 19.0)), ((25.0, 15.0), (25.0, 24.0)), ((25.0, 24.0), (31.0, 28.0))]))
        }
        // Mail: a rounded box with the flap's two strokes meeting below the
        // top edge's middle.
        20 => rounded_box(point, (24.0, 24.0), (17.0, 12.0), 3.0).min(segments(&[((9.0, 15.0), (24.0, 26.0)), ((24.0, 26.0), (39.0, 15.0))])),
        _ => return None,
    })
}

fn length(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn segment(point: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((point.0 - a.0) * dx + (point.1 - a.1) * dy) / (dx * dx + dy * dy).max(f32::EPSILON)).clamp(0.0, 1.0);
    length(point, (a.0 + t * dx, a.1 + t * dy))
}

/// Distance to the outline of a rounded box with half extents `half`.
fn rounded_box(point: (f32, f32), center: (f32, f32), half: (f32, f32), radius: f32) -> f32 {
    let qx = (point.0 - center.0).abs() - half.0 + radius;
    let qy = (point.1 - center.1).abs() - half.1 + radius;
    let outside = length((qx.max(0.0), qy.max(0.0)), (0.0, 0.0));
    (outside + qx.max(qy).min(0.0) - radius).abs()
}

/// Distance to a filled box with half extents `half`: none inside it.
fn filled_box(point: (f32, f32), center: (f32, f32), half: (f32, f32)) -> f32 {
    let qx = (point.0 - center.0).abs() - half.0;
    let qy = (point.1 - center.1).abs() - half.1;
    length((qx.max(0.0), qy.max(0.0)), (0.0, 0.0))
}

/// Distance to a filled triangle: none inside it.
fn triangle(point: (f32, f32), corners: [(f32, f32); 3]) -> f32 {
    let side = |a: (f32, f32), b: (f32, f32)| (b.0 - a.0) * (point.1 - a.1) - (b.1 - a.1) * (point.0 - a.0);
    let [a, b, c] = corners;
    let signs = [side(a, b), side(b, c), side(c, a)];
    if signs.iter().all(|s| *s >= 0.0) || signs.iter().all(|s| *s <= 0.0) {
        return 0.0;
    }
    segment(point, a, b).min(segment(point, b, c)).min(segment(point, c, a))
}

/// Distance to the outline of a small rounded square.
fn square(point: (f32, f32), center: (f32, f32), half: f32) -> f32 {
    rounded_box(point, center, (half, half), 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_symbol_draws_inside_its_square_and_unknown_numbers_none() {
        let mut seen = Vec::new();
        for number in 1..=20 {
            let icon = icon(number, [240, 240, 240]).expect("a drawing");
            let alpha = |x: u32, y: u32| icon.rgba[((y * ICON_SIZE + x) * 4 + 3) as usize];
            assert!((0..ICON_SIZE).any(|x| (0..ICON_SIZE).any(|y| alpha(x, y) == 255)), "{number} is blank");
            assert!((0..ICON_SIZE).all(|i| alpha(i, 0) == 0 && alpha(0, i) == 0), "{number} touches the edge");
            assert!(!seen.contains(&icon.rgba), "{number} looks like another symbol");
            seen.push(icon.rgba.clone());
        }
        assert!(icon(0, [1, 2, 3]).is_none());
        assert!(icon(21, [1, 2, 3]).is_none());
    }
}
