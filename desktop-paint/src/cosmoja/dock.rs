// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's dock as the web draws it, scaled from the web's 44 px dock
//! (two 22 px rows) to the screen's two rows:
//!
//! - The click areas are the guest's cells: each item 4 columns by the
//!   last two rows, 2 columns between ([`dock_item_cells`]).
//! - Each item draws a square (34 px of 44) centred in its cells' columns.
//!   The drawn shelf hugs the squares with the same padding on all four
//!   sides (5 px), so it is the band's height and its sides are not on
//!   column lines; 26 px lie between the squares at a 10 px column.
//! - The shelf floats 3 px above the screen's bottom edge ([`FLOAT`]), its
//!   squares with it, so its rounded foot, rim and edge all show over the
//!   wallpaper. Kitty's grid has no pixels below the last row, so a shelf
//!   filling the band sat its edge on the screen's last pixel row and lost
//!   its shadow off the screen (Kitty at 192x49 with 22 px rows).
//! - In the square, centred together: the icon (20 px) and 3 px under it
//!   the running dot (4 px round; the focused window's a 10 x 4 px accent
//!   pill), whose room is kept when it is off. A hover lights the square
//!   (radius 9 px), inside the shelf. A 1 x 22 px separator (the text at
//!   14 %) is centred in the gap where a group starts. A minimised
//!   window's icon shows at 55 %, a group of one app's windows stacks two
//!   faint plates behind its icon, and the "+n more" slot is its "+n" on a
//!   30 x 22 px pill.
//! - The shelf (radius 14 px) is the look's glass ([`Glass`](super::Glass))
//!   in the dock's paper (#4a413a on dark, light enough that the dock does
//!   not read as a dark hole), thickened only as far as its text needs to
//!   read over the picture under it ([`shelf_glass`]): Clear adds a paper
//!   halo round each icon; Frosted blurs; Solid is the paper. In every look
//!   a 1 px rim lies
//!   just inside it, a 1 px dark edge round it and a soft shadow (0 8 24 on
//!   dark, 0 10 28 on light) under it.
//! - The dock is the timeline: one unbroken 3 px track with round caps,
//!   inset 14 px from each end, runs just inside the top rim; the gaps are
//!   fainter stretches of it, the snapshots small ticks across it, and
//!   while watching the playhead is a white knob (9 px) ringed in the
//!   accent, centred where the guest's hit test puts it. Raised (the pointer on the
//!   dock or the timeline's sheet), the dock rises 4 px and grows 4 % from
//!   its bottom centre, the track 4 px thick, into the row above the band.
//!
//! The image covers whole cells (the shelf's columns and one more each
//! side for the shadow, the band's rows and the row above, which the
//! floating shelf's top reaches and the raised dock grows into), drawn
//! over the wallpaper under it, so it is opaque.
use super::{
    DOCK_ITEM_COLS, DOCK_ROWS, Look, Metrics, dock_item_cells,
    glass::{Part, readable_glass, rim, shadow_alpha},
};
use crate::{
    canvas::{Canvas, IconFrame, PixelRect},
    cells::{TimelineStrip, shade},
    chrome::{SourceRect, rounded_coverage},
    frame::PixelFrame,
    layout::CornerMask,
};
use anyhow::Result;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DockKind {
    Pinned,
    Window,
    /// One app's windows in one entry: two faint plates stack behind its
    /// icon.
    Group,
    /// The "+n more" slot: its label's "+n" on a small pill, no icon.
    More,
    Launcher,
    /// The desktop's mailbox, after the launcher: an envelope outlined in
    /// the text colour; its dot says some mail is unread.
    Mailbox,
}

/// One item of the dock.
#[derive(Clone, Copy, Debug)]
pub struct DockItem<'a> {
    pub kind: DockKind,
    pub label: &'a str,
    pub icon: Option<&'a IconFrame>,
    pub running: bool,
    pub focused: bool,
    pub minimised: bool,
}

/// What changes the dock's look besides its items.
#[derive(Clone, Copy, Debug, Default)]
pub struct DockState<'a> {
    /// The item under the pointer.
    pub hover: Option<usize>,
    /// The pointer is on the dock or the timeline's sheet: the dock rises.
    pub raised: bool,
    /// The timeline's line and the columns it was laid out for.
    pub timeline: Option<(&'a TimelineStrip, u16)>,
}

/// The web's dock height, which every size below scales from.
const WEB_DOCK: f32 = 44.0;
/// How far the raised dock grows, from its bottom centre.
const RAISED_SCALE: f32 = 1.04;
/// How far the resting shelf floats above the screen's bottom edge, in the
/// web's px: the track's own drop below the shelf's top, so the line still
/// lies wholly on the band's top row, where the guest hit-tests it
/// (`timeline_edge_row`), and only the rim and edge reach the row above.
const FLOAT: f32 = 3.0;

/// Where the dock's parts lie, in screen pixels.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DockLayout {
    /// The drawn shelf and its corner radius.
    pub shelf: PixelRect,
    pub radius: u32,
    /// The padding round the squares, the same on all four sides.
    pub pad: u32,
    /// Each item's cells, as the guest's hit test reads them.
    pub cells: Vec<PixelRect>,
    /// Each item's square (the hover lights it) and its radius.
    pub squares: Vec<PixelRect>,
    pub square_radius: u32,
    pub icons: Vec<PixelRect>,
    pub dots: Vec<PixelRect>,
    /// The divider's rectangle in the gap before each item (used where a
    /// group starts).
    pub dividers: Vec<PixelRect>,
    /// The timeline track's thickness.
    pub line: u32,
    /// The timeline's track: inset by the shelf's radius from each end,
    /// just inside the top rim, `line` px tall.
    pub track: PixelRect,
    /// The playhead knob's diameter on the track, its ring included.
    pub knob: u32,
    /// What the image covers, on whole cells.
    pub image: PixelRect,
}

fn px(value: f32) -> u32 {
    value.round().max(0.0) as u32
}

/// Grows `rect` by `scale` from `(cx, bottom)` and lifts it `lift` px.
fn raise(rect: PixelRect, cx: f32, bottom: f32, lift: f32) -> PixelRect {
    let edge = |at: u32, origin: f32| origin + (at as f32 - origin) * RAISED_SCALE;
    let (left, right) = (edge(rect.x, cx).round(), edge(rect.x + rect.width, cx).round());
    let (top, foot) = ((edge(rect.y, bottom) - lift).round(), (edge(rect.y + rect.height, bottom) - lift).round());
    PixelRect::new(left.max(0.0) as u32, top.max(0.0) as u32, (right - left).max(1.0) as u32, (foot - top).max(1.0) as u32)
}

/// Where `count` items go on the screen, at rest or `raised`.
pub fn dock_layout(metrics: &Metrics, count: usize, raised: bool) -> DockLayout {
    let band = metrics.dock_band();
    let height = band.height.max(4);
    let scale = height as f32 / WEB_DOCK;
    let span = DOCK_ITEM_COLS * metrics.cell.0;
    // The square: the band less the padding, no wider than the item's
    // cells, with the band's parity so the padding is even above and below.
    let mut square = height.saturating_sub(2 * px(5.0 * scale).max(1)).min(span).max(4);
    if (height - square) % 2 == 1 {
        square -= 1;
    }
    let pad = (height - square) / 2;
    let cells: Vec<PixelRect> = dock_item_cells(metrics.cols(), metrics.rows(), count)
        .into_iter()
        .map(|(left, top)| metrics.cells(left as i32, top as i32, DOCK_ITEM_COLS, DOCK_ROWS))
        .collect();
    // The shelf and its squares float above the screen's bottom edge, into
    // the row above the band (none when there is no row above).
    let float = px(FLOAT * scale).max(1).min(band.y);
    let shelf_top = band.y - float;
    let mut squares: Vec<PixelRect> = cells.iter().map(|cell| PixelRect::new(cell.x + (cell.width - square) / 2, shelf_top + pad, square, square)).collect();
    let (left, right) = match (squares.first(), squares.last()) {
        // The shelf stays on the screen whatever the items: a dock whose
        // first item stood on column 0 underflowed here and crashed the
        // guest (glass crop at x = -2). Items past the screen's edge (more
        // than fit) are cut off with it.
        (Some(first), Some(last)) => (first.x.saturating_sub(pad), (last.x + last.width + pad).min(band.x + band.width)),
        _ => (band.width / 2, band.width / 2 + 1),
    };
    let mut shelf = PixelRect::new(left, shelf_top, right.saturating_sub(left).max(1), height);
    // In the square: the icon, a gap and the dot, centred together; the dot
    // has the icon's parity so it centres under it exactly.
    // No larger than its square (a 3 px square on a band of 4 px rows).
    let icon = px(20.0 * scale).min(square.saturating_sub(px(14.0 * scale))).max(4).min(square);
    let mut dot = px(4.0 * scale).max(3);
    if (icon + dot) % 2 == 1 {
        dot += 1;
    }
    let gap = px(3.0 * scale).max(2);
    let group = icon + gap + dot;
    let mut icons: Vec<PixelRect> =
        squares.iter().map(|rect| PixelRect::new(rect.x + (square - icon) / 2, rect.y + square.saturating_sub(group) / 2, icon, icon)).collect();
    let mut dots: Vec<PixelRect> = icons.iter().map(|rect| PixelRect::new(rect.x + icon.saturating_sub(dot) / 2, rect.y + icon + gap, dot, dot)).collect();
    let inset = square.saturating_sub(px(22.0 * scale).max(1)) / 2;
    let thick = px(scale).max(1);
    let mut dividers: Vec<PixelRect> = squares
        .iter()
        .enumerate()
        .map(|(index, rect)| {
            let before = index.checked_sub(1).map_or(rect.x.saturating_sub(pad * 2), |previous| squares[previous].x + square);
            let middle = (before + rect.x) / 2;
            PixelRect::new(middle.saturating_sub(thick / 2), rect.y + inset, thick, square.saturating_sub(inset * 2).max(1))
        })
        .collect();
    let mut radius = px(14.0 * scale).max(2);
    let mut square_radius = px(9.0 * scale).max(2);
    let mut line = px(3.0 * scale).max(2);
    // The image's top: the row the shelf's top lies in.
    let mut top = shelf_top - shelf_top % metrics.cell.1;
    if raised {
        let (cx, bottom, lift) = (shelf.x as f32 + shelf.width as f32 / 2.0, (shelf.y + shelf.height) as f32, 4.0 * scale);
        let lift_all = |rects: &mut Vec<PixelRect>| rects.iter_mut().for_each(|rect| *rect = raise(*rect, cx, bottom, lift));
        lift_all(&mut squares);
        lift_all(&mut icons);
        lift_all(&mut dots);
        lift_all(&mut dividers);
        shelf = raise(shelf, cx, bottom, lift);
        radius = px(radius as f32 * RAISED_SCALE);
        square_radius = px(square_radius as f32 * RAISED_SCALE);
        line = px(4.0 * scale).max(3);
        top = band.y.saturating_sub(metrics.cell.1).min(shelf.y);
        top -= top % metrics.cell.1;
    }
    // The track: inset by the radius from each end (none on a shelf too
    // short for it), its top just inside the edge and the rim, and the
    // knob no taller than twice the track's middle's depth, so it stays
    // inside the shelf.
    let ends = if shelf.width > radius.saturating_mul(2).saturating_add(2) { radius } else { 0 };
    let drop = px(3.0 * scale).max(2).min(shelf.height.saturating_sub(line) / 2);
    let line = line.min(shelf.height.saturating_sub(drop)).max(1);
    let track = PixelRect::new(shelf.x.saturating_add(ends), shelf.y.saturating_add(drop), shelf.width.saturating_sub(ends * 2).max(1), line);
    let knob = px(9.0 * scale * if raised { RAISED_SCALE } else { 1.0 }).max(line + 2).min(drop * 2 + line).min(shelf.height);
    // The shelf's columns and one more each side for the shadow.
    let cw = metrics.cell.0;
    let first = (shelf.x / cw).saturating_sub(1);
    let last = ((shelf.x + shelf.width).div_ceil(cw) + 1).min(metrics.cols()).max(first + 1);
    let image = PixelRect::new(first * cw, top, (last - first) * cw, (band.y + band.height).saturating_sub(top).max(1));
    DockLayout { shelf, radius, pad, cells, squares, square_radius, icons, dots, dividers, line, track, knob, image }
}

/// An app without an icon: a rounded square in a colour picked from its
/// label, with the label's first letter.
pub fn letter_icon(label: &str, side: u32) -> Result<IconFrame> {
    const TINTS: [[u8; 3]; 6] = [[94, 129, 244], [233, 112, 88], [92, 184, 128], [178, 112, 230], [236, 168, 64], [72, 168, 196]];
    let hash = label.bytes().fold(0_u32, |hash, byte| hash.wrapping_mul(31).wrapping_add(u32::from(byte)));
    let [r, g, b] = TINTS[hash as usize % TINTS.len()];
    let side = side.max(4);
    let mut canvas = Canvas::new(side, side)?;
    canvas.rounded_panel(PixelRect::new(0, 0, side, side), side / 4, CornerMask::ALL, [r, g, b, 255], [0; 4]);
    let letter: String = label.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
    let size = side * 3 / 5;
    let x = side.saturating_sub(Canvas::text_width(&letter, size)) / 2;
    let y = side.saturating_sub(Canvas::text_height(size)) / 2;
    canvas.text_sized(x as i32, y as i32, &letter, size, [255, 255, 255, 240]);
    let frame = canvas.into_frame();
    IconFrame::new(side, side, frame.rgba().to_vec())
}

/// The launcher's mark: four rounded squares outlined in the text colour,
/// as the web draws it.
fn draw_launcher(canvas: &mut Canvas, rect: PixelRect, look: &Look) {
    let [r, g, b] = look.text;
    let gap = (rect.width / 6).max(2);
    let side = rect.width.saturating_sub(gap) / 2;
    let stroke = (rect.width / 12).max(1);
    for (column, row) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let square = PixelRect::new(rect.x + column * (side + gap), rect.y + row * (side + gap), side, side);
        super::ring(canvas, square, (side / 4).max(1), stroke, [r, g, b, 235]);
    }
}

/// The mailbox's mark: an envelope outlined in the text colour, its flap
/// two strokes meeting below the middle of its top edge.
fn draw_mailbox(canvas: &mut Canvas, rect: PixelRect, look: &Look) {
    let [r, g, b] = look.text;
    let stroke = (rect.width / 12).max(1);
    let height = rect.height.saturating_mul(3) / 4;
    let body = PixelRect::new(rect.x, rect.y + rect.height.saturating_sub(height) / 2, rect.width, height);
    super::ring(canvas, body, (rect.width / 8).max(1), stroke, [r, g, b, 235]);
    let (left, top) = (body.x as f32 + stroke as f32, body.y as f32 + stroke as f32);
    let right = (body.x + body.width) as f32 - stroke as f32;
    let (middle, low) = ((left + right) / 2.0, body.y as f32 + body.height as f32 * 0.58);
    let half = stroke as f32 / 2.0;
    let near = |px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy).max(f32::EPSILON)).clamp(0.0, 1.0);
        let (qx, qy) = (ax + t * dx - px, ay + t * dy - py);
        qx * qx + qy * qy <= half * half
    };
    shade(canvas, (left - half, top - half, right + half, low + half), |px, py| {
        (near(px, py, (left, top), (middle, low)) || near(px, py, (middle, low), (right, top))).then_some([r, g, b])
    });
}

/// `icon` at `rect` with, when `halo`, a paper glow round its shape (the
/// web's `drop-shadow(0 0 1.5px paper)`) so it reads over a busy picture.
fn draw_icon(canvas: &mut Canvas, icon: &IconFrame, rect: PixelRect, halo: Option<([u8; 3], u32)>) -> Result<()> {
    let Some((paper, reach)) = halo else {
        canvas.icon(icon, rect);
        return Ok(());
    };
    let (width, height) = (rect.width + reach * 2, rect.height + reach * 2);
    let mut drawn = Canvas::new(width, height)?;
    drawn.icon(icon, PixelRect::new(reach, reach, rect.width, rect.height));
    let pixels = drawn.to_straight();
    let alpha = |x: i64, y: i64| {
        if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) { 0 } else { pixels[((y as u32 * width + x as u32) * 4 + 3) as usize] }
    };
    let reach_i = i64::from(reach);
    for y in 0..i64::from(height) {
        for x in 0..i64::from(width) {
            let mut glow = 0_u32;
            for dy in -reach_i..=reach_i {
                for dx in -reach_i..=reach_i {
                    let distance = ((dx * dx + dy * dy) as f32).sqrt();
                    if distance <= reach as f32 + 0.5 {
                        let fade = 1.0 - distance / (reach as f32 + 1.0);
                        glow = glow.max((f32::from(alpha(x + dx, y + dy)) * fade) as u32);
                    }
                }
            }
            if glow != 0 {
                let (sx, sy) = (rect.x as i64 - reach_i + x, rect.y as i64 - reach_i + y);
                canvas.blend(sx as i32, sy as i32, [paper[0], paper[1], paper[2], (glow * 9 / 10) as u8]);
            }
        }
    }
    canvas.icon(icon, rect);
    Ok(())
}

/// The shelf's glass under `shelf`, opaque: the dock's paper at its tint,
/// thickened to the least alpha at which the text reads at 4.5:1 over the
/// darkest and brightest of the picture under it (the web's
/// `readableAlpha`), so the icons' ink reads there too.
pub fn shelf_glass(wallpaper: &PixelFrame, shelf: PixelRect, metrics: &Metrics, look: &Look) -> Result<Canvas> {
    Ok(readable_glass(wallpaper, shelf, look, Part::Dock, metrics.cell.1)?.0)
}

/// The 1 px edge just outside the rim: black at 30 % on dark paper, 12 %
/// on light (the web's `0 0 0 1px`).
fn outer_edge(look: &Look) -> [u8; 4] {
    super::ChromePalette::new(look.dark).dock_edge
}

/// The timeline's track on the dock, one unbroken round-capped stroke like
/// a video's scrubber from the first recorded moment to the last: recorded
/// time in `line` (watched up to the playhead in `played`), each gap a
/// stretch of the same stroke in the fainter `gap`, the snapshots as small
/// ticks across it and, while watching, the playhead a white knob `knob` px
/// across ringed in the accent, centred exactly where the playhead is (the
/// guest maps the pointer through this same track). `columns` is the width
/// the strip was laid out for.
fn draw_track(canvas: &mut Canvas, track: PixelRect, knob: u32, strip: &TimelineStrip, columns: u16) {
    let colors = &strip.colors;
    let (left, width) = (track.x as f32, track.width as f32);
    let per_eighth = width / f32::from(columns.max(1)) / 8.0;
    let x = |at: u16| left + (f32::from(at) * per_eighth).min(width);
    let half = track.height as f32 / 2.0;
    let middle = track.y as f32 + half;
    let played = x(strip.played);
    if let (Some(first), Some(last)) = (strip.pieces.first(), strip.pieces.last()) {
        let spans: Vec<(f32, f32)> = strip.pieces.iter().map(|&(start, end)| (x(start), x(end))).collect();
        let (from, to) = (x(first.0), x(last.1));
        if to > from {
            // The caps lie inside the track: a track shorter than it is
            // thick draws as a dot.
            let (a, b) = ((from + half).min((from + to) / 2.0), (to - half).max((from + to) / 2.0));
            shade(canvas, (from, middle - half, to, middle + half), |px, py| {
                let (dx, dy) = (px - px.clamp(a, b), py - middle);
                if dx * dx + dy * dy > half * half {
                    None
                } else if !spans.iter().any(|&(start, end)| (start..end).contains(&px)) {
                    Some(colors.gap)
                } else if px < played {
                    Some(colors.played)
                } else {
                    Some(colors.line)
                }
            });
        }
    }
    // A snapshot: a tick a pixel or so wide, a pixel past the track above
    // and below.
    let tick = (track.height as f32 / 3.0).clamp(1.0, 2.0);
    for &at in &strip.dots {
        let centre = x(at);
        shade(canvas, (centre - tick / 2.0, middle - half - 1.0, centre + tick / 2.0, middle + half + 1.0), |_, _| Some(colors.snapshot));
    }
    if let Some(head) = strip.head {
        let outer = knob as f32 / 2.0;
        let inner = (outer - (knob as f32 / 4.5).max(1.0)).max(0.5);
        let centre = x(head);
        shade(canvas, (centre - outer, middle - outer, centre + outer, middle + outer), |px, py| {
            let distance = (px - centre) * (px - centre) + (py - middle) * (py - middle);
            if distance <= inner * inner {
                Some(colors.playhead)
            } else {
                (distance <= outer * outer).then_some(colors.played)
            }
        });
    }
}

/// Two faint plates stacked up and to the right behind a group's icon at
/// `rect`, `step` px apart.
fn draw_plates(canvas: &mut Canvas, rect: PixelRect, step: u32, text: [u8; 3]) {
    for (offset, alpha) in [(step * 2, 18), (step, 36)] {
        let plate = PixelRect::new(rect.x.saturating_add(offset), rect.y.saturating_sub(offset), rect.width, rect.height);
        super::rounded_fill(canvas, plate, rect.width / 4, [text[0], text[1], text[2], alpha]);
    }
}

/// The "+n more" slot: the label's first word on a 30 x 22 px pill (text
/// at 10 %) centred on `rect`.
fn draw_more(canvas: &mut Canvas, rect: PixelRect, label: &str, scale: f32, look: &Look) {
    let [r, g, b] = look.text;
    let (width, height) = (px(30.0 * scale).max(4), px(22.0 * scale).max(4));
    let (cx, cy) = (rect.x + rect.width / 2, rect.y + rect.height / 2);
    let pill = PixelRect::new(cx.saturating_sub(width / 2), cy.saturating_sub(height / 2), width, height);
    super::rounded_fill(canvas, pill, height / 2, [r, g, b, 26]);
    let text = label.split_whitespace().next().unwrap_or("");
    let size = px(12.0 * scale).max(6);
    let x = pill.x + pill.width.saturating_sub(Canvas::text_width(text, size)) / 2;
    let y = pill.y + pill.height.saturating_sub(Canvas::text_height(size)) / 2;
    canvas.text_sized(x as i32, y as i32, text, size, [r, g, b, 235]);
}

/// The dock's image and its layout. The shelf is opaque, drawn from the
/// screen's covered `wallpaper` under it; round it the image is clear but
/// for the shelf's shadow, so a window near the dock (or under the raised
/// dock's top) shows as it is.
pub fn dock_image(wallpaper: &PixelFrame, metrics: &Metrics, items: &[DockItem<'_>], state: &DockState<'_>, look: &Look) -> Result<(PixelFrame, DockLayout)> {
    let layout = dock_layout(metrics, items.len(), state.raised);
    let (area, shelf) = (layout.image, layout.shelf);
    // Every part lies inside the image but for an item past the screen's
    // edge, which the canvas clips.
    let local = |rect: PixelRect| PixelRect::new(rect.x.saturating_sub(area.x), rect.y.saturating_sub(area.y), rect.width, rect.height);
    let mut canvas = Canvas::new(area.width, area.height)?;
    let shelf_local = local(shelf);
    let outline = SourceRect { x: shelf_local.x, y: shelf_local.y, width: shelf_local.width, height: shelf_local.height };
    let scale = metrics.dock_band().height as f32 / WEB_DOCK;
    // The soft shadow (0 8px 24px on dark paper) round the shelf, in every
    // look.
    {
        let palette = super::ChromePalette::new(look.dark);
        let reach = (f32::from(palette.shadow_reach) * scale).max(4.0);
        let drop = f32::from(palette.shadow_drop) * scale;
        let darkest = f32::from(shadow_alpha(look));
        let bounds = [shelf_local.x as f32, shelf_local.y as f32 + drop, (shelf_local.x + shelf_local.width) as f32, (shelf_local.y + shelf_local.height) as f32 + drop];
        for y in 0..area.height {
            for x in 0..area.width {
                if rounded_coverage(outline, layout.radius, CornerMask::ALL, x, y) == 255 {
                    continue;
                }
                let distance = super::chrome::rounded_distance(x as f32 + 0.5, y as f32 + 0.5, bounds, layout.radius as f32);
                let fade = (1.0 - distance.max(0.0) / reach).clamp(0.0, 1.0);
                let alpha = darkest * fade * fade;
                if alpha >= 0.5 {
                    canvas.blend(x as i32, y as i32, [0, 0, 0, alpha.round() as u8]);
                }
            }
        }
    }
    let glass = shelf_glass(wallpaper, shelf, metrics, look)?.to_straight();
    for y in 0..shelf.height {
        for x in 0..shelf.width {
            let (cx, cy) = (shelf_local.x + x, shelf_local.y + y);
            let coverage = rounded_coverage(outline, layout.radius, CornerMask::ALL, cx, cy);
            if coverage != 0 {
                let at = ((y * shelf.width + x) * 4) as usize;
                canvas.blend(cx as i32, cy as i32, [glass[at], glass[at + 1], glass[at + 2], coverage]);
            }
        }
    }
    // The 1 px outer edge, then the rim just inside it.
    super::ring(&mut canvas, shelf_local, layout.radius, 1, outer_edge(look));
    if shelf_local.width > 2 && shelf_local.height > 2 {
        let inner = PixelRect::new(shelf_local.x + 1, shelf_local.y + 1, shelf_local.width - 2, shelf_local.height - 2);
        super::ring(&mut canvas, inner, layout.radius.saturating_sub(1), 1, rim(look));
    }
    if let Some((strip, columns)) = state.timeline.filter(|(_, columns)| *columns != 0) {
        draw_track(&mut canvas, local(layout.track), layout.knob, strip, columns);
    }
    let palette = super::ChromePalette::new(look.dark);
    let [tr, tg, tb] = look.text;
    let halo = (look.glass == super::Glass::Clear).then(|| (look.paper_for(super::glass::Part::Dock), px(1.5 * scale).max(1)));
    let group_kind = |kind: DockKind| match kind {
        DockKind::Pinned => 0,
        DockKind::Window | DockKind::Group | DockKind::More => 1,
        DockKind::Launcher | DockKind::Mailbox => 2,
    };
    for (index, item) in items.iter().enumerate() {
        if index != 0 && group_kind(items[index - 1].kind) != group_kind(item.kind) {
            canvas.blend_rect(local(layout.dividers[index]), [tr, tg, tb, 36]);
        }
        let square = local(layout.squares[index]);
        if state.hover == Some(index) {
            super::rounded_fill(&mut canvas, square, layout.square_radius, palette.hover);
        }
        let rect = local(layout.icons[index]);
        match item.kind {
            DockKind::Launcher if item.icon.is_none() => draw_launcher(&mut canvas, rect, look),
            // Its envelope whatever mark the caller found for its label.
            DockKind::Mailbox => draw_mailbox(&mut canvas, rect, look),
            DockKind::More => draw_more(&mut canvas, rect, item.label, scale, look),
            _ => {
                if item.kind == DockKind::Group {
                    draw_plates(&mut canvas, rect, px(2.0 * scale).max(1), look.text);
                }
                let fallback;
                let icon = match item.icon {
                    Some(icon) => icon,
                    None => {
                        fallback = letter_icon(item.label, rect.width)?;
                        &fallback
                    }
                };
                if item.minimised {
                    // At 55 %.
                    let dimmed = IconFrame::new(icon.width, icon.height, icon.rgba.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2], (u16::from(p[3]) * 140 / 255) as u8]).collect())?;
                    draw_icon(&mut canvas, &dimmed, rect, halo)?;
                } else {
                    draw_icon(&mut canvas, icon, rect, halo)?;
                }
            }
        }
        if item.running {
            let dot = local(layout.dots[index]);
            if item.focused && !item.minimised {
                // The focused window's dot is a 10 x 4 px accent pill.
                let width = px(10.0 * scale).max(dot.width);
                let pill = PixelRect::new((dot.x + dot.width / 2).saturating_sub(width / 2), dot.y, width, dot.height);
                super::rounded_fill(&mut canvas, pill, dot.height / 2, [look.accent[0], look.accent[1], look.accent[2], 255]);
            } else {
                super::rounded_fill(&mut canvas, dot, dot.width / 2, [tr, tg, tb, palette.dot_alpha]);
            }
        }
    }
    Ok((canvas.into_frame(), layout))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cosmoja::{
            Glass,
            glass::{TEXT_CONTRAST, extremes, worst_contrast},
            preview::tests::{dark_colors, light_colors},
            wallpaper::{builtin, cover},
        },
        palette::Colors,
    };

    fn items() -> Vec<DockItem<'static>> {
        let item = |kind, label, running, focused| DockItem { kind, label, icon: None, running, focused, minimised: false };
        vec![
            item(DockKind::Pinned, "Terminal", true, false),
            item(DockKind::Pinned, "Firefox", false, false),
            item(DockKind::Window, "Hermes Agent", true, true),
            item(DockKind::Launcher, "Applications", false, false),
        ]
    }

    /// The web's numbers at its own size: a 44 px dock of 10 x 22 cells.
    #[test]
    fn layout_matches_the_web_at_its_size() {
        let metrics = Metrics::new((1600, 990), (10, 22));
        let layout = dock_layout(&metrics, 4, false);
        let band = metrics.dock_band();
        assert_eq!((layout.shelf.y, layout.shelf.height), (band.y - 3, 44), "floating 3 px over the screen's bottom edge");
        assert_eq!((layout.squares[0].width, layout.squares[0].height, layout.pad), (34, 34, 5));
        assert_eq!(layout.squares[1].x - (layout.squares[0].x + 34), 26, "26 px between squares");
        assert_eq!((layout.icons[0].width, layout.dots[0].width), (20, 4));
        assert_eq!(layout.dots[0].y - (layout.icons[0].y + 20), 3, "the dot 3 px under its icon");
        assert_eq!((layout.radius, layout.square_radius), (14, 9));
        // The separator centred in the gap: 13 px each side at the web's
        // size, 22 px tall and centred on the squares.
        let divider = layout.dividers[3];
        let (left, right) = (divider.x - (layout.squares[2].x + 34), layout.squares[3].x - (divider.x + divider.width));
        assert!(left.abs_diff(right) <= 1 && left + right + divider.width == 26, "{left} {right}");
        assert_eq!((divider.y - layout.squares[3].y, divider.height), (6, 22));
        // The track: 3 px, inset by the radius from each end, just inside
        // the top rim; the knob 9 px and inside the shelf.
        let track = layout.track;
        assert_eq!((track.x - layout.shelf.x, layout.shelf.x + layout.shelf.width - (track.x + track.width)), (14, 14));
        assert_eq!((track.y - layout.shelf.y, track.height, layout.knob), (3, 3, 9));
    }

    /// At every size the track and the knob stay inside the shelf, the
    /// knob centred on the track can never poke out of its top, and the
    /// track clears the rounded corners.
    #[test]
    fn the_track_and_knob_stay_inside_the_shelf() {
        for (screen, cell) in [((1440, 900), (9, 20)), ((2560, 1440), (16, 36)), ((3840, 2160), (19, 40)), ((200, 60), (4, 5)), ((80, 24), (1, 1))] {
            for raised in [false, true] {
                let layout = dock_layout(&Metrics::new(screen, cell), 4, raised);
                let (shelf, track) = (layout.shelf, layout.track);
                assert!(track.x >= shelf.x && track.x + track.width <= shelf.x + shelf.width, "{screen:?} {raised}: {track:?} in {shelf:?}");
                let middle2 = track.y * 2 + track.height;
                assert!(middle2 >= shelf.y * 2 + layout.knob, "{screen:?} {raised}: the knob clears the top");
                assert!(middle2 + layout.knob <= (shelf.y + shelf.height) * 2, "{screen:?} {raised}: and the bottom");
                assert!(track.y + track.height <= shelf.y + shelf.height);
            }
        }
    }

    /// Tiny and huge screens, no items to many, every kind, a playhead at
    /// each end: the dock draws or refuses with an error, never a panic
    /// (a paint panic takes the guest down).
    #[test]
    fn dock_paint_never_panics_on_tiny_or_huge_screens() {
        use crate::cells::StripColors;
        let look = Look::new(&Colors::DEFAULT);
        let colors = StripColors { line: [1; 3], branch: [2; 3], played: [3; 3], snapshot: [4; 3], playhead: [5; 3], gap: [6; 3] };
        let kinds = [DockKind::Pinned, DockKind::Window, DockKind::Group, DockKind::More, DockKind::Launcher];
        for (screen, cell) in [((1, 1), (1, 1)), ((3, 3), (1, 1)), ((40, 9), (9, 4)), ((90, 44), (9, 20)), ((300, 90), (40, 45)), ((3840, 2160), (16, 36))] {
            let wallpaper = cover(&builtin(true), screen.0, screen.1).unwrap();
            let metrics = Metrics::new(screen, cell);
            for count in [0_usize, 1, 7, 40] {
                let labels: Vec<String> = (0..count).map(|index| if index % 5 == 3 { format!("+{index} more") } else { format!("App {index}") }).collect();
                let items: Vec<DockItem<'_>> = labels
                    .iter()
                    .enumerate()
                    .map(|(index, label)| DockItem { kind: kinds[index % kinds.len()], label, icon: None, running: index % 2 == 0, focused: index == 2, minimised: index % 3 == 1 })
                    .collect();
                for (head, raised) in [(None, false), (Some(0), true), (Some(u16::MAX), false)] {
                    let strip = TimelineStrip { pieces: vec![(0, 3), (5, u16::MAX)], played: u16::MAX / 2, dots: vec![1, 9], head, colors };
                    let state = DockState { hover: Some(count / 2), raised, timeline: Some((&strip, 1 + count as u16)) };
                    let _ = dock_image(&wallpaper, &metrics, &items, &state, &look);
                }
            }
        }
    }

    /// A group stacks plates behind its icon, the "+n" slot is a pill with
    /// its words, a minimised icon is fainter and the focused window's dot
    /// is a wide accent pill.
    #[test]
    fn groups_more_minimised_and_focus_each_have_their_mark() {
        let metrics = Metrics::new((1440, 900), (9, 20));
        let wallpaper = cover(&builtin(true), 1440, 900).unwrap();
        let look = Look::new(&Colors::DEFAULT).with_glass(Glass::Solid);
        let item = |kind, label, minimised| DockItem { kind, label, icon: None, running: true, focused: false, minimised };
        let plain = [item(DockKind::Window, "Hermes", false), item(DockKind::Window, "+3 more", false)];
        let marked = [item(DockKind::Group, "Hermes", false), item(DockKind::More, "+3 more", false)];
        let (before, layout) = dock_image(&wallpaper, &metrics, &plain, &DockState::default(), &look).unwrap();
        let (after, _) = dock_image(&wallpaper, &metrics, &marked, &DockState::default(), &look).unwrap();
        let read = |frame: &PixelFrame, image: PixelRect, x: u32, y: u32| frame.rgba()[(((y - image.y) * frame.width() + x - image.x) * 4) as usize..][..3].to_vec();
        let at = |frame: &PixelFrame, x: u32, y: u32| read(frame, layout.image, x, y);
        // A plate shows up and right of the group's icon.
        let icon = layout.icons[0];
        let step = 2;
        assert_ne!(at(&before, icon.x + icon.width + step, icon.y), at(&after, icon.x + icon.width + step, icon.y), "a plate behind the group");
        // The "+n" slot draws no letter square: its icon's corner is the
        // pill's paper, not the letter tile's colour.
        let more = layout.icons[1];
        assert_ne!(at(&before, more.x + more.width / 2, more.y + 1), at(&after, more.x + more.width / 2, more.y + 1));
        let faint = [item(DockKind::Window, "Hermes", true)];
        let (dimmed, _) = dock_image(&wallpaper, &metrics, &faint, &DockState::default(), &look).unwrap();
        let (full, one) = dock_image(&wallpaper, &metrics, &[item(DockKind::Window, "Hermes", false)], &DockState::default(), &look).unwrap();
        let middle = one.icons[0];
        let centre = (middle.x + middle.width / 2, middle.y + middle.height / 2);
        assert_ne!(read(&dimmed, one.image, centre.0, centre.1), read(&full, one.image, centre.0, centre.1), "a minimised icon is fainter");
        // The focused dot: the accent wider than the dot.
        let focused = [DockItem { focused: true, ..item(DockKind::Window, "Hermes", false) }];
        let (frame, layout) = dock_image(&wallpaper, &metrics, &focused, &DockState::default(), &look).unwrap();
        let dot = layout.dots[0];
        let y = dot.y + dot.height / 2;
        let lit = (dot.x.saturating_sub(4)..dot.x + dot.width + 4).filter(|&x| read(&frame, layout.image, x, y) == look.accent.to_vec()).count() as u32;
        assert!(lit > dot.width, "a pill wider than the dot: {lit}");
    }

    /// The layout rule at every size: the same padding on all four sides
    /// of the squares, the hover square inside the shelf, the dot centred
    /// under its icon, the image on whole cells. Raised, the dock grows into
    /// the row above.
    #[test]
    fn padding_is_even_and_everything_stays_inside_the_shelf() {
        for (screen, cell) in [((1440, 900), (9, 20)), ((2560, 1440), (16, 36)), ((3840, 2160), (19, 40))] {
            let metrics = Metrics::new(screen, cell);
            let layout = dock_layout(&metrics, 4, false);
            let (shelf, first, last) = (layout.shelf, layout.squares[0], layout.squares[3]);
            let pads = (first.x - shelf.x, first.y - shelf.y, shelf.x + shelf.width - (last.x + last.width), shelf.y + shelf.height - (first.y + first.height));
            assert_eq!(pads, (layout.pad, layout.pad, layout.pad, layout.pad), "{screen:?}");
            assert_eq!(shelf.height, metrics.dock_band().height);
            for (index, square) in layout.squares.iter().enumerate() {
                let (cells, icon, dot) = (layout.cells[index], layout.icons[index], layout.dots[index]);
                assert!(square.x >= cells.x && square.x + square.width <= cells.x + cells.width, "the square inside its click area");
                assert!(square.y >= cells.y && square.y + square.height <= cells.y + cells.height, "and inside its rows");
                assert_eq!(dot.x * 2 + dot.width, icon.x * 2 + icon.width, "the dot centred under the icon");
                assert!(dot.y + dot.height <= square.y + square.height);
            }
            assert_eq!((layout.image.x % cell.0, layout.image.width % cell.0, layout.image.y % cell.1), (0, 0, 0));
            let raised = dock_layout(&metrics, 4, true);
            assert!(raised.shelf.y < shelf.y && raised.shelf.y >= raised.image.y && raised.image.y + cell.1 == metrics.dock_band().y, "{screen:?}");
            assert!(raised.shelf.width > shelf.width && raised.line > layout.line);
            assert_eq!(raised.shelf.y + raised.shelf.height + (4.0 * metrics.dock_band().height as f32 / WEB_DOCK).round() as u32, shelf.y + shelf.height);
        }
    }

    /// The shelf floats over the screen's bottom edge: its edge, rim and
    /// rounded foot lie on the screen with the gap clear under them, on
    /// screens of whole rows (Kitty's 192x49 and 120x35 at 22 px) and on
    /// 1078 px at 23 and 24 px rows, with pixels left below the last row;
    /// the line stays on the band's top row, where the guest finds it.
    #[test]
    fn the_shelf_floats_clear_of_the_screens_bottom_edge() {
        let look = Look::new(&dark_colors());
        for (screen, cell) in [((1920, 1078), (10, 22)), ((1200, 770), (10, 22)), ((1920, 1078), (10, 23)), ((1920, 1078), (10, 24))] {
            let metrics = Metrics::new(screen, cell);
            let band = metrics.dock_band();
            let gap = (FLOAT * band.height as f32 / WEB_DOCK).round() as u32;
            assert!(gap >= 3, "{screen:?} {cell:?}");
            let wallpaper = cover(&builtin(true), screen.0, screen.1).unwrap();
            let (frame, layout) = dock_image(&wallpaper, &metrics, &items(), &DockState::default(), &look).unwrap();
            let (shelf, image) = (layout.shelf, layout.image);
            let foot = shelf.y + shelf.height;
            assert_eq!(band.y + band.height - foot, gap, "{screen:?} {cell:?}: the gap under the shelf");
            assert!(foot + gap <= screen.1, "{screen:?} {cell:?}: the shelf and its gap on the screen");
            if screen.1 % cell.1 == 0 {
                assert_eq!(foot + gap, screen.1, "{screen:?} {cell:?}: on whole rows the gap is all that lies under it");
            }
            assert_eq!(layout.track.y, band.y, "{screen:?} {cell:?}: the line on the band's top row");
            assert!(image.y <= shelf.y && image.y + image.height == band.y + band.height && image.y % cell.1 == 0);
            let alpha = |x: u32, y: u32| frame.rgba()[(((y - image.y) * frame.width() + x - image.x) * 4 + 3) as usize];
            let middle = shelf.x + shelf.width / 2;
            assert_eq!((alpha(middle, foot - 1), alpha(middle, foot - 2)), (255, 255), "{screen:?} {cell:?}: the edge and the rim drawn");
            for y in foot..band.y + band.height {
                assert!(alpha(middle, y) < 255, "{screen:?} {cell:?}: the wallpaper shows under the shelf at {y}");
            }
        }
    }

    #[test]
    fn shelf_is_opaque_with_running_dots_and_a_hover_square() {
        let metrics = Metrics::new((1440, 900), (9, 20));
        let wallpaper = cover(&builtin(true), 1440, 900).unwrap();
        let look = Look::new(&Colors::DEFAULT);
        let (plain, layout) = dock_image(&wallpaper, &metrics, &items(), &DockState::default(), &look).unwrap();
        assert_eq!((plain.width(), plain.height()), (layout.image.width, layout.image.height));
        let alpha = |x: u32, y: u32| plain.rgba()[(((y - layout.image.y) * plain.width() + x - layout.image.x) * 4 + 3) as usize];
        let shelf = layout.shelf;
        for y in shelf.y..shelf.y + shelf.height {
            assert_eq!(alpha(shelf.x + layout.radius, y), 255, "the shelf is opaque");
        }
        assert!(alpha(layout.image.x, layout.image.y) < 128, "only the shadow round the shelf");
        let (hovered, _) = dock_image(&wallpaper, &metrics, &items(), &DockState { hover: Some(1), ..DockState::default() }, &look).unwrap();
        assert_ne!(plain, hovered);
        // The focused window's dot is the accent.
        let dot = layout.dots[2];
        let (x, y) = (dot.x + dot.width / 2 - layout.image.x, dot.y + dot.height / 2 - layout.image.y);
        let at = ((y * plain.width() + x) * 4) as usize;
        assert_eq!(plain.rgba()[at..at + 3], look.accent);
    }

    /// The timeline's line lies along the shelf's top edge only, thicker
    /// while raised.
    #[test]
    fn the_timeline_line_runs_along_the_top_edge() {
        use crate::cells::StripColors;
        let metrics = Metrics::new((1440, 900), (9, 20));
        let wallpaper = cover(&builtin(true), 1440, 900).unwrap();
        let look = Look::new(&Colors::DEFAULT).with_glass(Glass::Solid);
        let red = [250, 0, 0];
        let colors = StripColors { line: red, branch: red, played: red, snapshot: red, playhead: red, gap: red };
        let strip = TimelineStrip { pieces: vec![(0, 40 * 8)], played: 40 * 8, dots: Vec::new(), head: None, colors };
        for raised in [false, true] {
            let state = DockState { hover: None, raised, timeline: Some((&strip, 40)) };
            let (frame, layout) = dock_image(&wallpaper, &metrics, &items(), &state, &look).unwrap();
            let red_at = |x: u32, y: u32| {
                let at = (((y - layout.image.y) * frame.width() + x - layout.image.x) * 4) as usize;
                frame.rgba()[at] > 200 && frame.rgba()[at + 1] < 60
            };
            let middle = layout.shelf.x + layout.shelf.width / 2;
            let rows = (layout.shelf.y..layout.shelf.y + layout.shelf.height).filter(|&y| red_at(middle, y)).count() as u32;
            assert_eq!(rows, layout.line, "raised {raised}");
            assert!(!red_at(layout.shelf.x + 1, layout.shelf.y + layout.shelf.height / 2), "not down the sides");
        }
    }

    /// Text (and so the icons' ink) reads at 4.5:1 on the shelf's glass
    /// wherever the shelf lands on the picture, in every look; the built-in
    /// picture stands in for the jacaranda here (the evidence renders
    /// measure the jacaranda). The tenth of slack is the 8-bit blend's
    /// rounding.
    #[test]
    fn text_reads_on_the_shelf_in_every_look() {
        let metrics = Metrics::new((1440, 900), (9, 20));
        for (colors, dark) in [(dark_colors(), true), (light_colors(), false)] {
            let wallpaper = cover(&builtin(dark), 1440, 900).unwrap();
            for glass in [Glass::Solid, Glass::Clear, Glass::Frosted] {
                let look = Look::new(&colors).with_glass(glass);
                for (x, y) in [(0, 0), (480, 430), (960, 860)] {
                    let shelf = shelf_glass(&wallpaper, PixelRect::new(x, y, 480, 40), &metrics, &look).unwrap();
                    let worst = worst_contrast(look.text, extremes(&shelf.to_straight()));
                    assert!(worst >= TEXT_CONTRAST - 0.1, "{glass:?} dark {dark} at {x},{y}: {worst}");
                }
            }
        }
    }

    #[test]
    fn letter_icon_marks_the_first_letter() {
        let icon = letter_icon("hermes", 24).unwrap();
        assert_eq!((icon.width, icon.height), (24, 24));
        // Corners are clear, the middle is filled.
        assert_eq!(icon.rgba[3], 0);
        assert_eq!(icon.rgba[((12 * 24 + 2) * 4 + 3) as usize], 255);
    }
}
