// SPDX-License-Identifier: AGPL-3.0-only
//! A Cosmoja window's image: its soft shadow, the rounded body in the
//! terminal's background, the title bar (three round buttons at the left,
//! the app's icon and title centred) and the 1 px stroke. The image lies
//! under the cells that set a background, so it depends on the window's
//! size, title, icon, focus and hover only, never on where the window is.
//! Also the snap zone preview.
use super::{
    ASK_FROM_RIGHT, BUTTON_COLUMNS, Glass, Look, TitleButton,
    glass::{ANY_BACKDROP, Part, extremes, glass_base, legible_over, readable_tint, tint_over},
};
use crate::{
    canvas::{Canvas, IconFrame, PixelRect, cell_font},
    chrome::{ROUNDED_RADIUS, SourceRect, rounded_coverage},
    frame::PixelFrame,
    layout::CornerMask,
};
use anyhow::Result;

/// A window's corners: the tiler's radius, so both layouts look alike.
pub const RADIUS: u32 = ROUNDED_RADIUS;
/// Alpha steps a thickened see-through title bar is drawn past the least
/// tint its text reads on (`window_image`).
const TINT_SLACK: u8 = 2;

/// What a window's image is drawn from.
#[derive(Clone, Copy, Debug)]
pub struct WindowChrome<'a> {
    /// The window's outer size in pixels, its title bar included.
    pub size: (u32, u32),
    pub title_height: u32,
    /// The terminal's cell width: the title is set in the cell's font.
    pub cell_width: u32,
    pub title: &'a str,
    pub icon: Option<&'a IconFrame>,
    pub focused: bool,
    /// The pointer is over this button: the buttons show their glyphs and
    /// this one lights up.
    pub hovered: Option<TitleButton>,
    /// Drawn with its shadow (a maximised window has none).
    pub shadow: bool,
    /// The Ask button at the title bar's right (`Capability::ASK_BUTTON`).
    pub ask: bool,
}

/// A window's image and where the window's top-left pixel lies in it (the
/// shadow reaches past the window on every side).
#[derive(Clone, Debug, PartialEq)]
pub struct WindowImage {
    pub frame: PixelFrame,
    pub origin: (u32, u32),
}

impl WindowImage {
    /// Where this image goes for a window at `rect` on a `screen` sized
    /// terminal: the screen rectangle it covers and the part of the image
    /// shown there. None when nothing of it is on the screen.
    pub fn placement(&self, rect: PixelRect, screen: (u32, u32)) -> Option<(PixelRect, PixelRect)> {
        let left = i64::from(rect.x) - i64::from(self.origin.0);
        let top = i64::from(rect.y) - i64::from(self.origin.1);
        let right = (left + i64::from(self.frame.width())).min(i64::from(screen.0));
        let bottom = (top + i64::from(self.frame.height())).min(i64::from(screen.1));
        let (x, y) = (left.max(0), top.max(0));
        if x >= right || y >= bottom {
            return None;
        }
        let destination = PixelRect::new(x as u32, y as u32, (right - x) as u32, (bottom - y) as u32);
        let source = PixelRect::new((x - left) as u32, (y - top) as u32, destination.width, destination.height);
        Some((destination, source))
    }
}

/// How far a window's shadow reaches past its edges, and how far down it
/// is offset: from the title bar's height, so it scales with the cells.
pub fn shadow_reach(title_height: u32) -> (u32, u32) {
    let reach = (title_height * 6 / 5).clamp(8, 64);
    (reach, reach / 4)
}

/// A title bar button's diameter: three fifths of the bar's height, as
/// macOS draws 12 px buttons in a 20 px bar, and at most seven tenths of
/// the two cells between button centres.
fn button_diameter(title_height: u32, cell_width: u32) -> u32 {
    (title_height * 3 / 5).min(cell_width * 2 * 7 / 10).clamp(4, 28)
}

/// The buttons' boxes, relative to the window's top-left pixel, in the
/// order of [`TitleButton::ALL`]: each centred on its cell of
/// [`BUTTON_COLUMNS`], where the guest's hit test finds it.
pub fn button_rects(title_height: u32, cell_width: u32) -> [PixelRect; 3] {
    let diameter = button_diameter(title_height, cell_width);
    let top = title_height.saturating_sub(diameter) / 2;
    BUTTON_COLUMNS.map(|column| {
        let twice_centre = column * cell_width * 2 + cell_width;
        PixelRect::new(twice_centre.saturating_sub(diameter) / 2, top, diameter, diameter)
    })
}

/// The Ask button's box in a window `width` px wide, relative to its
/// top-left pixel: on the cell `metrics::ASK_FROM_RIGHT` in from the right
/// edge, as `cosmoja::hit_frame_with` finds it. None where that cell
/// would touch the other buttons.
pub fn ask_rect(width: u32, title_height: u32, cell_width: u32) -> Option<PixelRect> {
    let cell_width = cell_width.max(1);
    let column = (width / cell_width).checked_sub(ASK_FROM_RIGHT)?;
    if column <= BUTTON_COLUMNS[2] + 1 {
        return None;
    }
    let diameter = button_diameter(title_height, cell_width);
    let twice_centre = column * cell_width * 2 + cell_width;
    Some(PixelRect::new(twice_centre.saturating_sub(diameter) / 2, title_height.saturating_sub(diameter) / 2, diameter, diameter))
}

/// The Ask button: the prompt chevron (`❯`, the status bar's
/// `status::ASK_MARK`), quiet until the window has the focus or the
/// pointer, brightest under the pointer.
fn draw_ask(canvas: &mut Canvas, origin: (u32, u32), chrome: &WindowChrome<'_>, look: &Look) {
    let Some(rect) = ask_rect(chrome.size.0, chrome.title_height, chrome.cell_width) else { return };
    let rect = PixelRect::new(rect.x + origin.0, rect.y + origin.1, rect.width, rect.height);
    let alpha = match (chrome.hovered == Some(TitleButton::Ask), chrome.focused || chrome.hovered.is_some()) {
        (true, _) => 235,
        (false, true) => 160,
        (false, false) => 90,
    };
    let ink = if look.dark { [255, 255, 255, alpha] } else { [0, 0, 0, alpha] };
    let side = rect.width as f32;
    // Two strokes meeting at the middle of the right side.
    let (left, right) = (rect.x as f32 + side * 0.3, rect.x as f32 + side * 0.72);
    let (top, middle, bottom) = (rect.y as f32 + side * 0.2, rect.y as f32 + side * 0.5, rect.y as f32 + side * 0.8);
    let half = (side * 0.09).max(0.75);
    let near = |x: f32, y: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)| {
        let (dx, dy) = (bx - ax, by - ay);
        let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
        let (px, py) = (ax + t * dx - x, ay + t * dy - y);
        px * px + py * py <= half * half
    };
    supersample(canvas, rect, ink, |x, y| near(x, y, (left, top), (right, middle)) || near(x, y, (left, bottom), (right, middle)));
}

/// Where the title and its icon go in a title bar `width` px wide: the
/// icon's box (if any), the title's left edge, its font size and top, and
/// the title elided to fit. The pair is centred on the bar and kept clear
/// of the buttons.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TitleLayout {
    pub icon: Option<PixelRect>,
    pub text_x: u32,
    pub text_top: u32,
    pub size: u32,
    pub text: String,
}

pub fn title_layout(width: u32, title_height: u32, cell_width: u32, title: &str, icon: bool) -> TitleLayout {
    let (size, text_top) = cell_font(cell_width.max(1), title_height);
    let buttons = button_rects(title_height, cell_width);
    let clear = buttons[2].x + buttons[2].width + cell_width;
    let icon_side = if icon { (title_height * 7 / 10).max(4) } else { 0 };
    let icon_gap = if icon { (size / 2).max(2) } else { 0 };
    let room = width.saturating_sub(clear * 2).saturating_sub(icon_side + icon_gap);
    let text = Canvas::elide_text(title, room, size);
    let group = icon_side + icon_gap + Canvas::text_width(&text, size);
    let left = (width.saturating_sub(group) / 2).max(clear);
    TitleLayout {
        icon: icon.then(|| PixelRect::new(left, title_height.saturating_sub(icon_side) / 2, icon_side, icon_side)),
        text_x: left + icon_side + icon_gap,
        text_top,
        size,
        text,
    }
}

/// The signed distance from `(px, py)` to a rounded rectangle, negative
/// inside.
pub(crate) fn rounded_distance(px: f32, py: f32, [left, top, right, bottom]: [f32; 4], radius: f32) -> f32 {
    let (cx, cy) = ((left + right) / 2.0, (top + bottom) / 2.0);
    let (hx, hy) = ((right - left) / 2.0 - radius, (bottom - top) / 2.0 - radius);
    let (qx, qy) = ((px - cx).abs() - hx, (py - cy).abs() - hy);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - radius
}

/// Blends `color` into each pixel of `rect` by the share of its 4x4
/// samples `inside` reports.
fn supersample(canvas: &mut Canvas, rect: PixelRect, color: [u8; 4], inside: impl Fn(f32, f32) -> bool) {
    for y in rect.y..rect.y + rect.height {
        for x in rect.x..rect.x + rect.width {
            let mut hits = 0_u32;
            for sy in 0..4 {
                for sx in 0..4 {
                    hits += u32::from(inside(x as f32 + (sx as f32 + 0.5) / 4.0, y as f32 + (sy as f32 + 0.5) / 4.0));
                }
            }
            if hits != 0 {
                let alpha = (u32::from(color[3]) * hits / 16) as u8;
                canvas.blend(x as i32, y as i32, [color[0], color[1], color[2], alpha]);
            }
        }
    }
}

fn distance_to_segment(px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy).max(f32::EPSILON)).clamp(0.0, 1.0);
    ((px - ax - t * dx).powi(2) + (py - ay - t * dy).powi(2)).sqrt()
}

fn draw_buttons(canvas: &mut Canvas, origin: (u32, u32), chrome: &WindowChrome<'_>, look: &Look) {
    let hovering = chrome.hovered.is_some();
    for (rect, button) in button_rects(chrome.title_height, chrome.cell_width).into_iter().zip(TitleButton::ALL) {
        let rect = PixelRect::new(rect.x + origin.0, rect.y + origin.1, rect.width, rect.height);
        let color = match (chrome.focused || hovering, button) {
            (false, _) => look.button_idle,
            (true, TitleButton::Close) => look.close,
            (true, TitleButton::Minimise) => look.minimise,
            (true, TitleButton::Maximise | TitleButton::Ask) => look.maximise,
        };
        let radius = rect.width as f32 / 2.0;
        let (cx, cy) = (rect.x as f32 + radius, rect.y as f32 + radius);
        let rim = [0, 0, 0, if look.dark { 60 } else { 36 }];
        supersample(canvas, rect, [color[0], color[1], color[2], 255], |x, y| (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius);
        supersample(canvas, rect, rim, |x, y| {
            let distance = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
            distance <= radius && distance >= radius - 1.0
        });
        if !hovering {
            continue;
        }
        let ink = [0, 0, 0, if chrome.hovered == Some(button) { 190 } else { 120 }];
        let arm = radius * 0.5;
        let stroke = (radius / 6.0).max(0.6);
        let segments: &[((f32, f32), (f32, f32))] = match button {
            TitleButton::Close => &[((cx - arm, cy - arm), (cx + arm, cy + arm)), ((cx - arm, cy + arm), (cx + arm, cy - arm))],
            TitleButton::Minimise => &[((cx - arm * 1.2, cy), (cx + arm * 1.2, cy))],
            TitleButton::Maximise => &[((cx - arm * 1.2, cy), (cx + arm * 1.2, cy)), ((cx, cy - arm * 1.2), (cx, cy + arm * 1.2))],
            TitleButton::Ask => &[],
        };
        supersample(canvas, rect, ink, |x, y| segments.iter().any(|&(a, b)| distance_to_segment(x, y, a, b) <= stroke));
    }
}

/// The title bar's content over its background, at `origin` in `canvas`:
/// the lower edge's hairline, the buttons, the icon and the title, whose
/// colour moves toward the ink until it reads on both `backgrounds` (the
/// darkest and brightest the bar can be).
fn draw_title(canvas: &mut Canvas, origin: (u32, u32), width: u32, chrome: &WindowChrome<'_>, look: &Look, backgrounds: ([u8; 3], [u8; 3])) {
    canvas.blend_rect(PixelRect::new(origin.0 + 1, (origin.1 + chrome.title_height).saturating_sub(1), width.saturating_sub(2), 1), look.hairline);
    draw_buttons(canvas, origin, chrome, look);
    if chrome.ask {
        draw_ask(canvas, origin, chrome, look);
    }
    let layout = title_layout(width, chrome.title_height, chrome.cell_width, chrome.title, chrome.icon.is_some());
    if let (Some(icon), Some(rect)) = (chrome.icon, layout.icon) {
        canvas.icon(icon, PixelRect::new(rect.x + origin.0, rect.y + origin.1, rect.width, rect.height));
    }
    let text = legible_over(if chrome.focused { look.text } else { look.muted }, look.ink(), backgrounds);
    canvas.text_sized((origin.0 + layout.text_x) as i32, (origin.1 + layout.text_top) as i32, &layout.text, layout.size, [text[0], text[1], text[2], 255]);
}

/// A window's title bar under Frosted glass, for a window whose outer
/// rectangle is `frame` on the screen: the covered `wallpaper` under it
/// blurred, saturated and tinted ([`glass_base`]), its top corners rounded,
/// with the buttons, icon, title and the stroke along its top and sides.
/// It depends on where the window is, so the compositor draws it again only
/// when a drag ends. None when the bar lies off the screen.
pub fn title_strip(wallpaper: &PixelFrame, frame: PixelRect, chrome: &WindowChrome<'_>, look: &Look) -> Result<Option<PixelFrame>> {
    let width = frame.width.min(wallpaper.width().saturating_sub(frame.x));
    let height = chrome.title_height.min(wallpaper.height().saturating_sub(frame.y));
    if width < RADIUS * 2 + 2 || height == 0 || width != frame.width {
        // A bar cut by the screen's edge keeps the window image's own tint.
        return Ok(None);
    }
    let rect = PixelRect::new(frame.x, frame.y, width, height);
    let mut canvas = glass_base(wallpaper, rect, &look.with_glass(Glass::Frosted), Part::Title, chrome.title_height)?;
    // The tint thickens where the blur is too bright or dark for the ink.
    for _ in 0..8 {
        if super::glass::worst_contrast(look.ink(), extremes(&canvas.to_straight())) >= super::glass::TEXT_CONTRAST {
            break;
        }
        super::glass::tint(&mut canvas, look.paper(), 48);
    }
    let backgrounds = extremes(&canvas.to_straight());
    // The window's outline, taller than the bar so only its top corners
    // fall inside it.
    let outline = SourceRect { x: 0, y: 0, width, height: height + RADIUS * 2 + 2 };
    let inner = SourceRect { x: 1, y: 1, width: width - 2, height: outline.height - 2 };
    let mut straight = canvas.to_straight();
    for y in 0..height.min(RADIUS + 1) {
        for x in (0..RADIUS + 1).chain(width - RADIUS - 1..width) {
            let coverage = rounded_coverage(outline, RADIUS, CornerMask::ALL, x, y);
            let at = ((y * width + x) * 4 + 3) as usize;
            straight[at] = coverage;
        }
    }
    canvas = Canvas::from_rgba(width, height, straight)?;
    draw_title(&mut canvas, (0, 0), width, chrome, look, backgrounds);
    let border = if chrome.focused { look.border_focused } else { look.border };
    for y in 0..height {
        for x in 0..width {
            if y > RADIUS && x > 0 && x + 1 < width {
                continue;
            }
            let coverage = rounded_coverage(outline, RADIUS, CornerMask::ALL, x, y).saturating_sub(rounded_coverage(inner, RADIUS - 1, CornerMask::ALL, x, y));
            if coverage != 0 {
                canvas.blend(x as i32, y as i32, [border[0], border[1], border[2], coverage]);
            }
        }
    }
    Ok(Some(canvas.into_frame()))
}

/// A window's image (see the module).
pub fn window_image(chrome: &WindowChrome<'_>, look: &Look) -> Result<WindowImage> {
    // At least the corners and a pixel between them each way, however
    // small the frame (a zero-size frame still draws).
    let (width, height) = (chrome.size.0.max(RADIUS * 2 + 2), chrome.size.1.max(chrome.title_height + RADIUS * 2 + 2));
    let (reach, drop) = if chrome.shadow { shadow_reach(chrome.title_height) } else { (0, 0) };
    // The margin the shadow needs, in whole cells, so the image covers a
    // rectangle of cells and the compositor places it on the grid.
    let (cell_width, cell_height) = (chrome.cell_width.max(1), chrome.title_height.max(1));
    let origin = (reach.div_ceil(cell_width) * cell_width, (reach + drop).div_ceil(cell_height) * cell_height);
    let mut canvas = Canvas::new(width + origin.0 * 2, height + origin.1 * 2)?;
    let window = SourceRect { x: origin.0, y: origin.1, width, height };
    if reach != 0 {
        let darkest = f32::from(if chrome.focused { look.shadow.0 } else { look.shadow.1 });
        let bounds = [origin.0 as f32, (origin.1 + drop) as f32, (origin.0 + width) as f32, (origin.1 + drop + height) as f32];
        let inner_top = origin.1 + RADIUS;
        let inner_bottom = origin.1 + height - RADIUS;
        for y in 0..canvas.height() {
            for x in 0..canvas.width() {
                // The body covers the shadow except at its corners.
                let inside_x = x >= origin.0 && x < origin.0 + width;
                let inside_y = y >= origin.1 && y < origin.1 + height;
                if inside_x && inside_y && ((x >= origin.0 + RADIUS && x < origin.0 + width - RADIUS) || (y >= inner_top && y < inner_bottom)) {
                    continue;
                }
                let distance = rounded_distance(x as f32 + 0.5, y as f32 + 0.5, bounds, RADIUS as f32);
                let fade = (1.0 - (distance.max(0.0) / reach as f32)).clamp(0.0, 1.0);
                let alpha = darkest * fade * fade * fade;
                if alpha >= 0.5 {
                    canvas.blend(x as i32, y as i32, [0, 0, 0, alpha.round() as u8]);
                }
            }
        }
    }
    // Solid draws the title bar in the title colour; Clear and Frosted in
    // the paper at Clear's tint, so the wallpaper and the windows below
    // show through (Frosted puts its blurred strip, [`title_strip`], over
    // it, except while the window is dragged). The bar may stand on another
    // window's picture, which can be black or white, so the tint thickens
    // as far as the text needs over [`ANY_BACKDROP`], not the wallpaper's
    // range alone. A bar that had to thicken is drawn
    // [`TINT_SLACK`] steps past the least readable tint while its text is
    // picked against that least tint, so the drawn pixels' rounding cannot
    // take the title under 4.5.
    let solid = if chrome.focused { look.title_focused } else { look.title_unfocused };
    let (title_color, title_alpha, read_alpha) = match look.glass {
        Glass::Solid => (solid, u8::MAX, u8::MAX),
        Glass::Clear | Glass::Frosted => {
            let base = Glass::Clear.tint(Part::Title);
            let least = readable_tint(look.paper(), base, ANY_BACKDROP, look.ink());
            (look.paper(), if least > base { least.saturating_add(TINT_SLACK) } else { base }, least)
        }
    };
    let reach_corner = RADIUS + 1;
    for row in 0..height {
        let y = origin.1 + row;
        let (rgb, alpha) = if row < chrome.title_height { (title_color, title_alpha) } else { (look.canvas, u8::MAX) };
        let [r, g, b] = rgb;
        let color = [r, g, b, alpha];
        let in_corner_rows = row < reach_corner || row + reach_corner >= height;
        if !in_corner_rows {
            canvas.fill(PixelRect::new(origin.0, y, width, 1), color);
            continue;
        }
        canvas.fill(PixelRect::new(origin.0 + reach_corner, y, width - reach_corner * 2, 1), color);
        for x in (origin.0..origin.0 + reach_corner).chain(origin.0 + width - reach_corner..origin.0 + width) {
            let coverage = rounded_coverage(window, RADIUS, CornerMask::ALL, x, y);
            if coverage != 0 {
                canvas.blend(x as i32, y as i32, [r, g, b, (u32::from(coverage) * u32::from(alpha) / 255) as u8]);
            }
        }
    }
    let backgrounds = if title_alpha == u8::MAX { (title_color, title_color) } else { tint_over(title_color, read_alpha, ANY_BACKDROP) };
    draw_title(&mut canvas, origin, width, chrome, look, backgrounds);
    // The stroke: the ring between the window's outline and the outline
    // one pixel in.
    let border = if chrome.focused { look.border_focused } else { look.border };
    draw_stroke(&mut canvas, window, 0..height, 0, border);
    Ok(WindowImage { frame: canvas.into_frame(), origin })
}

/// The stroke of `window` (in `canvas`'s pixels) in its rows `rows`, each
/// drawn `lift` pixels higher: the ring between the window's outline and
/// the outline one pixel in.
fn draw_stroke(canvas: &mut Canvas, window: SourceRect, rows: std::ops::Range<u32>, lift: u32, border: [u8; 4]) {
    let (width, height) = (window.width, window.height);
    let reach_corner = RADIUS + 1;
    let inner = SourceRect { x: window.x + 1, y: window.y + 1, width: width - 2, height: height - 2 };
    let ring = |canvas: &mut Canvas, x: u32, y: u32| {
        let outer = rounded_coverage(window, RADIUS, CornerMask::ALL, x, y);
        let inside = rounded_coverage(inner, RADIUS - 1, CornerMask::ALL, x, y);
        let coverage = outer.saturating_sub(inside);
        if coverage != 0 {
            canvas.blend(x as i32, (y - lift) as i32, [border[0], border[1], border[2], coverage]);
        }
    };
    for row in rows {
        let y = window.y + row;
        if row < reach_corner || row + reach_corner >= height {
            for x in window.x..window.x + width {
                if row == 0 || row + 1 == height || x < window.x + reach_corner || x >= window.x + width - reach_corner {
                    ring(canvas, x, y);
                }
            }
        } else {
            ring(canvas, window.x, y);
            ring(canvas, window.x + width - 1, y);
        }
    }
}

/// The stroke along a window's body (below its title bar) alone, the
/// ring [`window_image`] draws there, in a picture the body's size: for a
/// compositor that lays it over the text, where a program's picture in the
/// body would cover the window image's.
pub fn body_stroke(chrome: &WindowChrome<'_>, look: &Look) -> Result<PixelFrame> {
    let (width, height) = (chrome.size.0.max(RADIUS * 2 + 2), chrome.size.1.max(chrome.title_height + RADIUS * 2 + 2));
    let mut canvas = Canvas::new(width, height - chrome.title_height)?;
    let border = if chrome.focused { look.border_focused } else { look.border };
    draw_stroke(&mut canvas, SourceRect { x: 0, y: 0, width, height }, chrome.title_height..height, chrome.title_height, border);
    Ok(canvas.into_frame())
}

/// The snap zone preview's inset from the zone's frame, as the web's.
pub const SNAP_INSET: u32 = 4;

/// The snap zone preview for a `width` x `height` zone, as the web draws
/// it: [`SNAP_INSET`] px in from the zone's frame, the accent faint across
/// it and solid along a 2 px rounded edge. Kitty blends it in linear light,
/// where alpha 40 of the accent reads clearly over dark windows without
/// hiding them. The preview floats over the windows and their text, but
/// the dragged window lies over it: `hole` is that window's frame in the
/// preview's pixels (it may reach past the preview), left clear with its
/// rounded corners.
pub fn snap_preview(width: u32, height: u32, hole: Option<SnapHole>, look: &Look) -> Result<PixelFrame> {
    let mut canvas = Canvas::new(width.max(1), height.max(1))?;
    let [r, g, b] = look.accent;
    let outer = SourceRect { x: SNAP_INSET, y: SNAP_INSET, width: width.saturating_sub(SNAP_INSET * 2), height: height.saturating_sub(SNAP_INSET * 2) };
    let inner = SourceRect { x: outer.x + 2, y: outer.y + 2, width: outer.width.saturating_sub(4), height: outer.height.saturating_sub(4) };
    let hole = hole.map(|hole| [hole.x as f32, hole.y as f32, (hole.x + i64::from(hole.width)) as f32, (hole.y + i64::from(hole.height)) as f32]);
    for y in 0..height {
        for x in 0..width {
            let all = rounded_coverage(outer, RADIUS, CornerMask::ALL, x, y);
            if all == 0 {
                continue;
            }
            let body = rounded_coverage(inner, RADIUS - 2, CornerMask::ALL, x, y);
            let edge = all.saturating_sub(body);
            let mut alpha = (u32::from(body) * 40 + u32::from(edge) * 220) / 255;
            if let Some(bounds) = hole {
                // The share of the pixel outside the window's rounded frame.
                let outside = (rounded_distance(x as f32 + 0.5, y as f32 + 0.5, bounds, RADIUS as f32) + 0.5).clamp(0.0, 1.0);
                alpha = (alpha as f32 * outside).round() as u32;
            }
            if alpha != 0 {
                canvas.blend(x as i32, y as i32, [r, g, b, alpha as u8]);
            }
        }
    }
    Ok(canvas.into_frame())
}

/// The dragged window's frame in a snap preview's pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SnapHole {
    pub x: i64,
    pub y: i64,
    pub width: u32,
    pub height: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::Colors;

    fn pixel(frame: &PixelFrame, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * frame.width() + x) * 4) as usize;
        frame.rgba()[at..at + 4].try_into().unwrap()
    }

    fn chrome(focused: bool) -> WindowChrome<'static> {
        WindowChrome { size: (400, 300), title_height: 20, cell_width: 9, title: "hermes chat", icon: None, focused, hovered: None, shadow: true, ask: false }
    }

    #[test]
    fn buttons_follow_macos_proportions() {
        // 20 px rows of 9 px cells: 12 px buttons centred on cells 1, 3, 5.
        let [close, minimise, maximise] = button_rects(20, 9);
        assert_eq!(close, PixelRect::new(7, 4, 12, 12));
        assert_eq!(minimise.x - close.x, 18);
        assert_eq!(maximise.x - minimise.x, 18);
        for (rect, column) in [close, minimise, maximise].into_iter().zip(BUTTON_COLUMNS) {
            assert_eq!((rect.x + rect.width / 2) / 9, column, "on the cell the guest's hit test reads");
        }
        // Wide cells keep a gap between buttons; narrow ones shrink them.
        let [close, minimise, _] = button_rects(36, 16);
        assert!(minimise.x > close.x + close.width + 6);
        assert!(button_rects(20, 6)[0].width < 12);
    }

    #[test]
    fn window_image_has_shadow_body_and_traffic_lights() {
        let look = Look::new(&Colors::DEFAULT).with_glass(Glass::Solid);
        let image = window_image(&chrome(true), &look).unwrap();
        let (ox, oy) = image.origin;
        let (reach, drop) = shadow_reach(20);
        // The margins are whole cells (9 x 20) that hold the shadow.
        assert_eq!((ox % 9, oy % 20), (0, 0));
        assert!(ox >= reach && oy >= reach + drop);
        assert_eq!((image.frame.width(), image.frame.height()), (400 + ox * 2, 300 + oy * 2));
        // The body is the terminal's background, opaque.
        assert_eq!(pixel(&image.frame, ox + 200, oy + 150), [0, 0, 0, 255]);
        // The title bar is lighter than the body on a dark theme.
        let title = pixel(&image.frame, ox + 100, oy + 10);
        assert_eq!(title[3], 255);
        assert!(title[0] > 10);
        // The close button's centre is the theme's danger colour.
        let [close, ..] = button_rects(20, 9);
        let centre = pixel(&image.frame, ox + close.x + 6, oy + close.y + 6);
        assert_eq!(&centre[..3], &look.close);
        // Below the window the shadow is translucent black, darker near it.
        let near = pixel(&image.frame, ox + 200, oy + 300 + 2);
        let far = pixel(&image.frame, ox + 200, oy + 300 + reach - 2 + drop);
        assert!(near[3] > far[3] && near[3] > 40, "{near:?} {far:?}");
        assert_eq!(&near[..3], &[0, 0, 0]);
        // Outside a rounded corner the shadow shows, not the body.
        let corner = pixel(&image.frame, ox, oy);
        assert!(corner[3] < 255);
    }

    #[test]
    fn unfocused_window_is_quieter() {
        let look = Look::new(&Colors::DEFAULT);
        let focused = window_image(&chrome(true), &look).unwrap();
        let unfocused = window_image(&chrome(false), &look).unwrap();
        let [close, ..] = button_rects(20, 9);
        let (ox, oy) = unfocused.origin;
        let centre = pixel(&unfocused.frame, ox + close.x + 6, oy + close.y + 6);
        assert_eq!(&centre[..3], &look.button_idle);
        let below = |image: &WindowImage| pixel(&image.frame, image.origin.0 + 200, image.origin.1 + 302)[3];
        assert!(below(&unfocused) < below(&focused));
    }

    #[test]
    fn hover_draws_button_glyphs() {
        let look = Look::new(&Colors::DEFAULT);
        let plain = window_image(&chrome(true), &look).unwrap();
        let hovered = window_image(&WindowChrome { hovered: Some(TitleButton::Close), ..chrome(true) }, &look).unwrap();
        let [close, ..] = button_rects(20, 9);
        let (ox, oy) = plain.origin;
        let at = |image: &WindowImage| pixel(&image.frame, ox + close.x + 6, oy + close.y + 6);
        assert!(at(&hovered)[0] < at(&plain)[0], "the cross darkens the button's middle");
    }

    /// The Ask chevron draws on the cell two in from the right edge only when
    /// asked for, brighter under the pointer, and not on a frame too
    /// narrow to keep it clear of the other buttons.
    #[test]
    fn the_ask_button_draws_where_its_hit_test_finds_it() {
        let look = Look::new(&Colors::DEFAULT);
        let plain = window_image(&chrome(true), &look).unwrap();
        let asking = window_image(&WindowChrome { ask: true, ..chrome(true) }, &look).unwrap();
        let hovered = window_image(&WindowChrome { ask: true, hovered: Some(TitleButton::Ask), ..chrome(true) }, &look).unwrap();
        let rect = ask_rect(400, 20, 9).expect("room for it");
        // 400 px of 9 px cells: 44 cells, the Ask cell is the 42nd.
        assert_eq!((rect.x + rect.width / 2) / 9, 44 - ASK_FROM_RIGHT);
        let (ox, oy) = plain.origin;
        let at = |image: &WindowImage| pixel(&image.frame, ox + rect.x + rect.width / 2, oy + rect.y + rect.height / 2);
        assert_ne!(at(&asking), at(&plain), "the chevron is drawn");
        assert_ne!(at(&hovered), at(&asking), "brighter under the pointer");
        assert_eq!(ask_rect(9 * 8, 20, 9), None, "an 8-cell frame has no room");
    }

    #[test]
    fn title_is_centred_and_clear_of_the_buttons() {
        let layout = title_layout(400, 20, 9, "hermes chat", true);
        let icon = layout.icon.unwrap();
        let right = layout.text_x + Canvas::text_width(&layout.text, layout.size);
        assert!((icon.x + right).abs_diff(400) <= 2, "the pair is centred");
        // The title keeps the buttons' width clear on both sides, so 200 px
        // leaves it about eight columns.
        let narrow = title_layout(200, 20, 9, "a very long window title indeed", false);
        let buttons = button_rects(20, 9);
        assert!(narrow.text_x >= buttons[2].x + buttons[2].width);
        assert!(narrow.text.ends_with('…'));
    }

    #[test]
    fn placement_crops_at_the_screen_edges() {
        let look = Look::new(&Colors::DEFAULT);
        let image = window_image(&chrome(true), &look).unwrap();
        let (destination, source) = image.placement(PixelRect::new(0, 20, 400, 300), (1440, 900)).unwrap();
        assert_eq!(destination.x, 0);
        assert_eq!(source.x, image.origin.0);
        assert_eq!(destination.width, image.frame.width() - image.origin.0);
        assert!(image.placement(PixelRect::new(2000, 20, 400, 300), (1440, 900)).is_none());
    }

    /// Clear shows the desktop through the title bar, the tint thickened
    /// only as far as the text needs over black and white: on a dark theme
    /// past Clear's 70 %, never opaque. Frosted's strip is opaque inside
    /// its rounded top corners.
    #[test]
    fn clear_title_bar_is_see_through_and_frosted_strip_is_drawn_from_the_wallpaper() {
        use crate::cosmoja::wallpaper::{builtin, cover};
        let look = Look::new(&Colors::DEFAULT);
        assert_eq!(look.glass, Glass::Clear);
        let image = window_image(&chrome(true), &look).unwrap();
        let (ox, oy) = image.origin;
        let thick = readable_tint(look.paper(), Glass::Clear.tint(Part::Title), ANY_BACKDROP, look.ink());
        assert!(thick > Glass::Clear.tint(Part::Title) && thick < u8::MAX, "{thick}");
        assert_eq!(pixel(&image.frame, ox + 100, oy + 10)[3], thick + TINT_SLACK);
        assert_eq!(pixel(&image.frame, ox + 200, oy + 150)[3], 255, "the body stays solid");
        let wallpaper = cover(&builtin(true), 800, 600).unwrap();
        let frosted = look.with_glass(Glass::Frosted);
        let strip = title_strip(&wallpaper, PixelRect::new(90, 40, 400, 300), &chrome(true), &frosted).unwrap().unwrap();
        assert_eq!((strip.width(), strip.height()), (400, 20));
        assert_eq!(pixel(&strip, 200, 10)[3], 255);
        assert!(pixel(&strip, 0, 0)[3] < 128, "rounded top corner");
        assert!(title_strip(&wallpaper, PixelRect::new(600, 40, 400, 300), &chrome(true), &frosted).unwrap().is_none(), "cut by the edge");
    }

    /// Over SSH a white picture in the window behind once
    /// showed through Terminal's dark title bar, where the title then read
    /// at about 2.7. Under Clear the title keeps 4.5 against every colour
    /// the bar can show over a busy backdrop (black, white, grey, the
    /// theme's own and pure colours), in a dark and a light theme, while the
    /// bar stays see-through and the body solid.
    #[test]
    fn clear_title_text_reads_over_a_busy_window_behind() {
        use crate::cosmoja::{
            glass::{TEXT_CONTRAST, over_linear, worst_contrast},
            preview::tests::{dark_colors, light_colors},
        };
        // 36 px rows of 16 px cells: the title's strokes are wide enough to
        // hold fully inked pixels, which are the title's own colour.
        let window = WindowChrome { size: (480, 300), title_height: 36, cell_width: 16, title: "Terminal", ..chrome(true) };
        let layout = title_layout(window.size.0, window.title_height, window.cell_width, window.title, false);
        let text = layout.text_x.saturating_sub(2)..layout.text_x + Canvas::text_width(&layout.text, layout.size) + 2;
        let buttons = button_rects(window.title_height, window.cell_width);
        let bar_left = buttons[2].x + buttons[2].width + 2;
        for (colors, dark) in [(dark_colors(), true), (light_colors(), false)] {
            // As the compositor builds it.
            let look = Look::new(&colors);
            assert_eq!((look.dark, look.glass), (dark, Glass::Clear));
            let busy = [[0; 3], [255; 3], [128; 3], look.canvas, look.text, [255, 0, 0], [0, 0, 255]];
            let image = window_image(&window, &look).unwrap();
            let (ox, oy) = image.origin;
            assert_eq!(pixel(&image.frame, ox + 240, oy + 150)[3], 255, "the body stays solid");
            let (mut shown, mut glyphs) = (Vec::new(), Vec::new());
            for y in 2..window.title_height - 2 {
                for x in bar_left..window.size.0 - RADIUS - 2 {
                    let [r, g, b, alpha] = pixel(&image.frame, ox + x, oy + y);
                    if text.contains(&x) {
                        if alpha == u8::MAX {
                            glyphs.push([r, g, b]);
                        }
                        continue;
                    }
                    assert!(alpha < u8::MAX, "the bar stays see-through at ({x}, {y})");
                    // What Kitty shows: the bar's pixel over each colour behind.
                    for under in busy {
                        let [r, g, b] = over_linear([r, g, b], alpha, under);
                        shown.extend([r, g, b, 255]);
                    }
                }
            }
            let bar = extremes(&shown);
            assert!(!glyphs.is_empty(), "the title has fully inked pixels");
            for glyph in glyphs {
                let worst = worst_contrast(glyph, bar);
                assert!(worst >= TEXT_CONTRAST, "dark {dark}: title {glyph:?} over {bar:?} reads at {worst:.2}");
            }
        }
    }

    #[test]
    fn snap_preview_is_faint_inside_and_solid_at_the_edge() {
        let look = Look::new(&Colors::DEFAULT);
        let frame = snap_preview(200, 100, None, &look).unwrap();
        assert_eq!(pixel(&frame, 100, 50)[3], 40);
        assert!(pixel(&frame, 100, SNAP_INSET)[3] > 200, "the edge, in from the zone's frame as on the web");
        assert_eq!(pixel(&frame, 100, SNAP_INSET - 1)[3], 0);
        assert_eq!(pixel(&frame, 0, 0)[3], 0);
    }

    /// Over real Kitty the preview covered the dragged window too, which
    /// then showed as a flat tint with no frame. The web puts the dragged
    /// window over the preview: its frame is left clear, corners rounded,
    /// even where the window reaches past the zone.
    #[test]
    fn snap_preview_leaves_the_dragged_window_clear() {
        let look = Look::new(&Colors::DEFAULT);
        let hole = SnapHole { x: -50, y: 30, width: 120, height: 200 };
        let frame = snap_preview(200, 100, Some(hole), &look).unwrap();
        assert_eq!(pixel(&frame, 20, 60)[3], 0, "under the window");
        assert_eq!(pixel(&frame, 60, 50)[3], 0, "under the window");
        assert_eq!(pixel(&frame, 100, 60)[3], 40, "beside it");
        assert_eq!(pixel(&frame, 50, 20)[3], 40, "above it");
        // The window's top right corner is rounded: the preview shows in it.
        assert!(pixel(&frame, 69, 30)[3] > 20, "{:?}", pixel(&frame, 69, 30));
        assert_eq!(pixel(&frame, 60, 40)[3], 0);
    }
}
