// SPDX-License-Identifier: AGPL-3.0-only
//! Cosmoja's three glass looks for the top bar, the dock and the title
//! bars, as on the web:
//!
//! - Clear, the default: the wallpaper shows through a paper tint with no
//!   blur, 60 % on the top bar, 70 % on the title bars and 66 % on the
//!   dock (which also gets a light rim, a soft shadow and a paper halo
//!   round its icons so it reads over a busy picture).
//! - Frosted: the wallpaper blurred as CSS `blur(32px)` at the web's 22 px
//!   row, saturated x1.8, under a 52 % paper tint (56 % on the dock). The
//!   desktop's panel glass halves the saturation instead
//!   ([`crate::canvas::prepare_blurred_panel`]), so Frosted has its own
//!   path ([`frosted_region`]).
//! - Solid: the paper alone.
//!
//! The dock's paper thickens past its tint only as far as its text needs
//! to read over the darkest and brightest of what lies under it
//! ([`readable_glass`]). The timeline's sheet over the dock is the dock's
//! paper the same way ([`dock_sheet_glass`]); the native menus and cards
//! take the top bar's paper at 90 % (Clear) and 80 % (Frosted).
//!
//! Window bodies are always solid. Text reaches a contrast of 4.5 in every
//! look by moving toward the ink ([`legible_over`]), measured against the
//! darkest and brightest pixel it can stand on. A see-through title bar
//! may stand on any window ([`ANY_BACKDROP`]), so on dark paper its tint
//! thickens past 70 % until white reads over a white picture behind it
//! ([`readable_tint`]).
use super::{Look, preview::blend_linear};
use crate::{
    canvas::{Canvas, PanelSpec, PixelRect, frosted_region},
    chrome::{SourceRect, rounded_coverage, rounded_full_span},
    frame::PixelFrame,
    layout::CornerMask,
    palette::contrast,
};
use anyhow::Result;

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Glass {
    Solid,
    #[default]
    Clear,
    Frosted,
}

/// Which chrome a tint is for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Part {
    TopBar,
    Title,
    Dock,
    Sheet,
}

/// The paper's alpha over the wallpaper under Clear, by part: 60 % on the
/// top bar, 70 % on the title bars, 66 % on the dock and 90 % on the native
/// menus' sheet ([`super::ChromePalette`]; light papers a little more,
/// [`Look::tint`]).
const CLEAR_TOP_BAR: u8 = 153;
const CLEAR_TITLE: u8 = 179;
const CLEAR_DOCK: u8 = 168;
const CLEAR_SHEET: u8 = 230;
/// The paper's alpha over the blurred wallpaper under Frosted: 52 %, 56 %
/// on the dock, 80 % on the native menus' sheet.
const FROSTED_TINT: u8 = 133;
const FROSTED_DOCK: u8 = 143;
const FROSTED_SHEET: u8 = 204;
/// CSS `saturate(1.8)`.
pub const FROSTED_SATURATION_PERCENT: i32 = 180;
/// Text against what it stands on (WCAG AA).
pub const TEXT_CONTRAST: f32 = 4.5;
/// What a see-through title bar may stand on: the wallpaper, or another
/// window whose picture can run from black to white (a dark terminal, a
/// white web page). Read over the wallpaper's range alone, a dark title
/// fell to 2.7 over a white picture in the window behind.
pub const ANY_BACKDROP: ([u8; 3], [u8; 3]) = ([0; 3], [255; 3]);

impl Glass {
    /// The paper's alpha over the wallpaper for `part`: opaque under Solid.
    pub fn tint(self, part: Part) -> u8 {
        match (self, part) {
            (Self::Solid, _) => u8::MAX,
            (Self::Frosted, Part::Dock) => FROSTED_DOCK,
            (Self::Frosted, Part::Sheet) => FROSTED_SHEET,
            (Self::Frosted, _) => FROSTED_TINT,
            (Self::Clear, Part::TopBar) => CLEAR_TOP_BAR,
            (Self::Clear, Part::Title) => CLEAR_TITLE,
            (Self::Clear, Part::Dock) => CLEAR_DOCK,
            (Self::Clear, Part::Sheet) => CLEAR_SHEET,
        }
    }

    /// The glass shows the wallpaper (Clear and Frosted).
    pub fn see_through(self) -> bool {
        self != Self::Solid
    }
}

/// The 1 px line round the dock and the sheet: the text at 24 %.
pub fn edge(look: &Look) -> [u8; 4] {
    [look.text[0], look.text[1], look.text[2], 61]
}

/// The rim just inside see-through glass ([`super::ChromePalette`]): white
/// at 16 % on dark paper, black at 10 % on light.
pub fn rim(look: &Look) -> [u8; 4] {
    super::ChromePalette::new(look.dark).rim
}

/// The darkest alpha of the soft shadow under the dock (30 % on dark
/// paper, 20 % on light).
pub fn shadow_alpha(look: &Look) -> u8 {
    super::ChromePalette::new(look.dark).shadow_alpha
}

/// The frosted blur's box radius for rows `cell_height` px tall: the web's
/// 32 px blur at its 22 px row, scaled. Three box passes of radius r make a
/// Gaussian of sigma about r.
pub fn frosted_radius(cell_height: u32) -> u32 {
    ((32 * cell_height + 11) / 22).max(1)
}

/// The glass under `rect` of the screen's covered `wallpaper`, opaque: the
/// wallpaper (Clear) or the wallpaper blurred and saturated (Frosted), with
/// the paper at the part's tint over it, or the paper alone (Solid).
pub fn glass_base(wallpaper: &PixelFrame, rect: PixelRect, look: &Look, part: Part, cell_height: u32) -> Result<Canvas> {
    let mut canvas = glass_backdrop(wallpaper, rect, look, cell_height)?;
    tint(&mut canvas, look.paper_for(part), look.tint(part));
    Ok(canvas)
}

/// What the glass under `rect` tints: the wallpaper (Clear and Solid) or
/// the wallpaper blurred and saturated (Frosted).
fn glass_backdrop(wallpaper: &PixelFrame, rect: PixelRect, look: &Look, cell_height: u32) -> Result<Canvas> {
    match (look.glass, on_frame(wallpaper, rect)) {
        // Frosted blurs the part on the picture; any part past its edge
        // repeats the edge (a screen smaller than its chrome).
        (Glass::Frosted, Some(on)) => extend(frosted_region(wallpaper, on, frosted_radius(cell_height), FROSTED_SATURATION_PERCENT)?, on, rect),
        _ => crop(wallpaper, rect),
    }
}

/// [`glass_base`] with the paper thickened past the part's tint to the
/// least alpha at which the text reads at [`TEXT_CONTRAST`] over the
/// darkest and the brightest pixel under `rect` ([`readable_tint`], the
/// web's `readableAlpha`), and that alpha.
pub fn readable_glass(wallpaper: &PixelFrame, rect: PixelRect, look: &Look, part: Part, cell_height: u32) -> Result<(Canvas, u8)> {
    let mut canvas = glass_backdrop(wallpaper, rect, look, cell_height)?;
    let paper = look.paper_for(part);
    let alpha = readable_tint(paper, look.tint(part), extremes(&canvas.to_straight()), look.text);
    tint(&mut canvas, paper, alpha);
    Ok((canvas, alpha))
}

/// The part of `rect` that lies on `frame`, None when none of it does.
fn on_frame(frame: &PixelFrame, rect: PixelRect) -> Option<PixelRect> {
    let right = rect.x.saturating_add(rect.width).min(frame.width());
    let bottom = rect.y.saturating_add(rect.height).min(frame.height());
    (rect.x < right && rect.y < bottom).then(|| PixelRect::new(rect.x, rect.y, right - rect.x, bottom - rect.y))
}

/// `part`, drawn for `on` (the part of `rect` on the picture, which shares
/// its top-left corner), as the canvas of all of `rect`: the right and
/// bottom edges repeat where `rect` runs past `on`.
fn extend(part: Canvas, on: PixelRect, rect: PixelRect) -> Result<Canvas> {
    if on == rect {
        return Ok(part);
    }
    let drawn = PixelFrame::new(part.width(), part.height(), part.to_straight().into())?;
    crop(&drawn, PixelRect::new(0, 0, rect.width, rect.height))
}

/// The timeline sheet's corner radius over the dock: 14 px at the web's
/// 22 px row.
pub fn sheet_radius(cell_height: u32) -> u32 {
    ((14 * cell_height + 11) / 22).max(2)
}

/// The native menus' and cards' glass in the look: its spec (rounded all
/// round, the 1 px edge) and its base under `rect` of `backdrop`, the
/// desktop under it with the wallpaper behind it. The caller draws the
/// rows and finishes it with [`crate::canvas::finalize_blurred_panel`] or
/// [`finish_sheet`].
pub fn sheet_glass(backdrop: &PixelFrame, rect: PixelRect, look: &Look, cell_height: u32) -> Result<(PanelSpec, Canvas)> {
    let [r, g, b] = look.paper();
    // The tint the base carries; the panel is finished without it, but a
    // new look must not reuse a base kept for the old one.
    let spec = surface_spec(rect, look, cell_height, [r, g, b, look.glass.tint(Part::Sheet)]);
    Ok((spec, glass_base(backdrop, rect, look, Part::Sheet, cell_height)?))
}

/// The timeline sheet's glass over the dock: [`sheet_glass`] in the dock's
/// paper at the dock's tint, thickened as far as its text needs over the
/// desktop under it ([`readable_glass`]). The sheet and the dock share one
/// paper, so the sheet reads as part of the dock.
pub fn dock_sheet_glass(backdrop: &PixelFrame, rect: PixelRect, look: &Look, cell_height: u32) -> Result<(PanelSpec, Canvas)> {
    let (base, alpha) = readable_glass(backdrop, rect, look, Part::Dock, cell_height)?;
    let [r, g, b] = look.paper_for(Part::Dock);
    Ok((surface_spec(rect, look, cell_height, [r, g, b, alpha]), base))
}

fn surface_spec(rect: PixelRect, look: &Look, cell_height: u32, damping: [u8; 4]) -> PanelSpec {
    PanelSpec {
        rect,
        corners: CornerMask::ALL,
        radius: sheet_radius(cell_height),
        blur_radius: frosted_radius(cell_height),
        damping,
        border: edge(look),
        ground: look.canvas,
    }
}

/// The native menus' surface as a full pill over `rect` of `canvas`, for
/// chrome that cannot blur what lies under it (the past's pill over the
/// recorded desktop): the top bar's paper (opaque under Solid, at the
/// sheet's tint under Clear, a little thicker under Frosted for want of
/// the blur), a 1 px edge of the text at 16 % and the rim just inside it.
pub fn menu_pill(canvas: &mut Canvas, rect: PixelRect, look: &Look) {
    let alpha = match look.glass {
        Glass::Frosted => look.tint(Part::Sheet).max(240),
        _ => look.tint(Part::Sheet),
    };
    let [r, g, b] = look.paper();
    let radius = rect.height / 2;
    super::rounded_fill(canvas, rect, radius, [r, g, b, alpha]);
    let [tr, tg, tb] = look.text;
    super::ring(canvas, rect, radius, 1, [tr, tg, tb, 41]);
    if rect.width > 2 && rect.height > 2 {
        super::ring(canvas, PixelRect::new(rect.x + 1, rect.y + 1, rect.width - 2, rect.height - 2), radius.saturating_sub(1), 1, rim(look));
    }
}

/// How far the sheet's surface sits inside its cells, left and right, top
/// and bottom, for rows `cell` px: room for the pop shadow. The sheet's
/// text starts three columns in and its first and last rows are blank, so
/// nothing it draws lies in the margin.
pub fn sheet_inset(cell: (u32, u32)) -> (u32, u32, u32) {
    ((cell.0 * 2 / 3).max(2), (cell.1 / 4).max(1), (cell.1 * 2 / 5).max(1))
}

/// The pop shadow's darkest alpha (the web's `--cj-pop-shadow`, its two
/// layers together): 30 % on dark paper, 18 % on light.
fn pop_shadow_alpha(look: &Look) -> f32 {
    if look.dark { 77.0 } else { 46.0 }
}

/// Finishes Cosmoja's timeline sheet as the 1.4 native menus are drawn:
/// `base` (from [`sheet_glass`]) with `content` drawn on it is the surface,
/// rounded to `spec.radius` and inset from the panel's cells
/// ([`sheet_inset`]) so its pop shadow falls inside them; a 1 px rim lies
/// just inside its edge and a 1 px edge (the text at 16 %) round it. Round
/// the surface the `backdrop` under `spec.rect` shows, shaded, so the image
/// covers the panel's cells whole.
pub fn finish_sheet(base: Canvas, spec: &PanelSpec, backdrop: &PixelFrame, look: &Look, cell: (u32, u32), content: impl FnOnce(&mut Canvas)) -> Result<PixelFrame> {
    let rect = spec.rect;
    anyhow::ensure!(
        (base.width(), base.height()) == (rect.width, rect.height)
            && rect.x.checked_add(rect.width).is_some_and(|right| right <= backdrop.width())
            && rect.y.checked_add(rect.height).is_some_and(|bottom| bottom <= backdrop.height()),
        "prepared sheet does not lie inside its backdrop"
    );
    let mut surface = base;
    content(&mut surface);
    let surface = surface.to_straight();
    let mut out = crop(backdrop, rect)?;
    let (side, top, bottom) = sheet_inset(cell);
    let inner = PixelRect::new(side.min(rect.width / 4), top.min(rect.height / 4), 0, 0);
    let inner = PixelRect::new(
        inner.x,
        inner.y,
        rect.width.saturating_sub(inner.x * 2).max(1),
        rect.height.saturating_sub(inner.y).saturating_sub(bottom.min(rect.height / 4)).max(1),
    );
    let radius = spec.radius.min(inner.width / 2).min(inner.height / 2);
    let outline = SourceRect { x: inner.x, y: inner.y, width: inner.width, height: inner.height };
    // The pop shadow, dropped a third of its reach, in the margin.
    let reach = (bottom.max(top).max(side) as f32).max(2.0);
    let drop = reach / 3.0;
    let darkest = pop_shadow_alpha(look);
    let bounds = [inner.x as f32, inner.y as f32 + drop, (inner.x + inner.width) as f32, (inner.y + inner.height) as f32 + drop];
    for y in 0..rect.height {
        // The sheet's inside, covered whole: its pixels as they are (the
        // blend of an opaque pixel), no shadow under them.
        let full = rounded_full_span(outline, radius, y);
        if !full.is_empty() {
            let at = ((y * rect.width + full.start) * 4) as usize;
            out.put_opaque_row(full.start, y, &surface[at..at + full.len() * 4]);
        }
        for x in (0..rect.width).filter(|x| !full.contains(x)) {
            let coverage = rounded_coverage(outline, radius, CornerMask::ALL, x, y);
            if coverage != 255 {
                let distance = super::chrome::rounded_distance(x as f32 + 0.5, y as f32 + 0.5, bounds, radius as f32);
                let fade = (1.0 - distance.max(0.0) / reach).clamp(0.0, 1.0);
                let alpha = darkest * fade * fade;
                if alpha >= 0.5 {
                    out.blend(x as i32, y as i32, [0, 0, 0, alpha.round() as u8]);
                }
            }
            if coverage != 0 {
                let at = ((y * rect.width + x) * 4) as usize;
                out.blend(x as i32, y as i32, [surface[at], surface[at + 1], surface[at + 2], coverage]);
            }
        }
    }
    let [r, g, b] = look.text;
    super::ring(&mut out, inner, radius, 1, [r, g, b, 41]);
    if inner.width > 2 && inner.height > 2 {
        super::ring(&mut out, PixelRect::new(inner.x + 1, inner.y + 1, inner.width - 2, inner.height - 2), radius.saturating_sub(1), 1, rim(look));
    }
    Ok(out.into_frame())
}

/// The part `rect` of `frame` as a canvas of `rect`'s size. Where `rect`
/// runs past the frame's right or bottom edge (a screen smaller than its
/// chrome) the edge pixel repeats: no rectangle reads outside the picture.
/// A dock shelf whose left edge underflowed once crashed the guest here.
pub fn crop(frame: &PixelFrame, rect: PixelRect) -> Result<Canvas> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let source = frame.rgba();
    let (x, wanted) = (rect.x as usize, rect.width as usize);
    let inside = wanted.min(width.saturating_sub(x));
    let mut rgba = Vec::with_capacity(wanted * rect.height as usize * 4);
    for y in 0..rect.height as usize {
        let row = (rect.y as usize + y).min(height - 1) * width;
        if inside != 0 {
            rgba.extend_from_slice(&source[(row + x) * 4..(row + x + inside) * 4]);
        }
        let edge = (row + width - 1) * 4;
        let pixel: [u8; 4] = source[edge..edge + 4].try_into().expect("an RGBA pixel");
        for _ in inside..wanted {
            rgba.extend_from_slice(&pixel);
        }
    }
    Canvas::from_rgba(rect.width, rect.height, rgba)
}

/// `paper` at `alpha` over every pixel of the opaque `canvas`, in linear
/// light as Kitty blends.
pub fn tint(canvas: &mut Canvas, paper: [u8; 3], alpha: u8) {
    let width = canvas.width();
    let mut rgba = canvas.to_straight();
    let pixel = [paper[0], paper[1], paper[2], alpha];
    for under in rgba.chunks_exact_mut(4) {
        blend_linear(under, &pixel);
    }
    *canvas = Canvas::from_rgba(width, rgba.len() as u32 / 4 / width, rgba).expect("same size");
}

/// `paper` at `alpha` over opaque `under`, in linear light.
pub fn over_linear(paper: [u8; 3], alpha: u8, under: [u8; 3]) -> [u8; 3] {
    let mut pixel = [under[0], under[1], under[2], 255];
    blend_linear(&mut pixel, &[paper[0], paper[1], paper[2], alpha]);
    [pixel[0], pixel[1], pixel[2]]
}

/// The darkest and the brightest a translucent `paper` at `alpha` looks
/// over a backdrop that runs from `behind.0` to `behind.1`.
pub fn tint_over(paper: [u8; 3], alpha: u8, behind: ([u8; 3], [u8; 3])) -> ([u8; 3], [u8; 3]) {
    (over_linear(paper, alpha, behind.0), over_linear(paper, alpha, behind.1))
}

/// `alpha`, or the least alpha above it at which `ink` reaches
/// [`TEXT_CONTRAST`] on `paper` over the backdrop `behind`: a see-through
/// bar thickens only as far as its text needs.
pub fn readable_tint(paper: [u8; 3], alpha: u8, behind: ([u8; 3], [u8; 3]), ink: [u8; 3]) -> u8 {
    (alpha..=u8::MAX).find(|&alpha| worst_contrast(ink, tint_over(paper, alpha, behind)) >= TEXT_CONTRAST).unwrap_or(u8::MAX)
}

/// The darkest and the brightest pixel of straight RGBA `pixels` by
/// luminance.
pub fn extremes(pixels: &[u8]) -> ([u8; 3], [u8; 3]) {
    let mut darkest = ([255; 3], f32::MAX);
    let mut brightest = ([0; 3], f32::MIN);
    for pixel in pixels.chunks_exact(4) {
        let colour = [pixel[0], pixel[1], pixel[2]];
        let luminance = crate::palette::luminance(colour);
        if luminance < darkest.1 {
            darkest = (colour, luminance);
        }
        if luminance > brightest.1 {
            brightest = (colour, luminance);
        }
    }
    (darkest.0, brightest.0)
}

/// The lower of `colour`'s contrasts with the two backgrounds.
pub fn worst_contrast(colour: [u8; 3], (darkest, brightest): ([u8; 3], [u8; 3])) -> f32 {
    contrast(colour, darkest).min(contrast(colour, brightest))
}

/// `text` moved toward `ink` in twentieths until it reaches
/// [`TEXT_CONTRAST`] against both backgrounds; `ink` when no mix does.
pub fn legible_over(text: [u8; 3], ink: [u8; 3], backgrounds: ([u8; 3], [u8; 3])) -> [u8; 3] {
    (0..=20)
        .map(|step| {
            let share = step as f32 / 20.0;
            [0, 1, 2].map(|channel| (f32::from(text[channel]) + (f32::from(ink[channel]) - f32::from(text[channel])) * share).round() as u8)
        })
        .find(|&colour| worst_contrast(colour, backgrounds) >= TEXT_CONTRAST)
        .unwrap_or(ink)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cosmoja::preview::tests::{dark_colors, light_colors};

    #[test]
    fn clear_is_the_default_and_each_look_tints_as_approved() {
        assert_eq!(Glass::default(), Glass::Clear);
        assert_eq!(Glass::Clear.tint(Part::Dock), 168);
        assert_eq!(Glass::Clear.tint(Part::TopBar), 153);
        assert_eq!(Glass::Clear.tint(Part::Title), 179);
        assert_eq!(Glass::Frosted.tint(Part::TopBar), 133);
        assert_eq!(Glass::Frosted.tint(Part::Dock), 143);
        assert_eq!(Glass::Solid.tint(Part::Title), 255);
        assert_eq!(frosted_radius(22), 32);
        assert_eq!(frosted_radius(40), 58);
        // The dark dock: #4a413a at 66 % and 56 %, a 16 % white
        // rim, a 30 % black edge; the light dock keeps 78 % and 70 %.
        let (dark, light) = (Look::new(&dark_colors()), Look::new(&light_colors()));
        assert_eq!(dark.paper_for(Part::Dock), [0x4a, 0x41, 0x3a]);
        assert_eq!((dark.tint(Part::Dock), dark.with_glass(Glass::Frosted).tint(Part::Dock)), (168, 143));
        assert_eq!((light.tint(Part::Dock), light.with_glass(Glass::Frosted).tint(Part::Dock)), (199, 179));
        let palette = super::super::ChromePalette::new(true);
        assert_eq!((palette.rim, palette.dock_edge, palette.shadow_alpha), ([255, 255, 255, 41], [0, 0, 0, 77], 77));
    }

    /// The timeline's sheet over the dock is the dock's paper at the dock's
    /// tint over a backdrop its text reads on, and thickens only as far as
    /// its text needs over a white window behind it.
    #[test]
    fn the_dock_sheet_is_the_docks_paper_thickened_only_as_far_as_its_text_needs() {
        let look = Look::new(&dark_colors());
        let rect = PixelRect::new(10, 10, 120, 60);
        let flat = |rgb: [u8; 3]| PixelFrame::new(160, 100, [rgb[0], rgb[1], rgb[2], 255].repeat(160 * 100).into()).unwrap();
        let (spec, base) = dock_sheet_glass(&flat([40, 30, 50]), rect, &look, 20).unwrap();
        assert_eq!(spec.damping, [0x4a, 0x41, 0x3a, look.tint(Part::Dock)], "over a dark picture: the dock's own tint");
        assert_eq!((base.width(), base.height()), (rect.width, rect.height));
        let (spec, base) = dock_sheet_glass(&flat([255; 3]), rect, &look, 20).unwrap();
        let alpha = spec.damping[3];
        assert!(alpha > look.tint(Part::Dock) && alpha < u8::MAX, "{alpha}");
        assert!(worst_contrast(look.text, extremes(&base.to_straight())) >= TEXT_CONTRAST - 0.05);
        assert!(worst_contrast(look.text, tint_over(look.paper_for(Part::Dock), alpha - 1, ([255; 3], [255; 3]))) < TEXT_CONTRAST, "the least alpha that reads");
    }

    /// Frosted blurs the picture and keeps its colour: x1.8 saturation,
    /// where the panel glass halves it.
    #[test]
    fn frosted_glass_is_blurred_and_saturated() {
        // A speckled picture of muted colours.
        let rgba: Vec<u8> = (0..400 * 200_u32)
            .flat_map(|index| {
                let noise = (index.wrapping_mul(2_654_435_761) >> 24) as u8;
                [100 + noise / 4, 90 + noise / 8, 120 + noise / 5, 255]
            })
            .collect();
        let wallpaper = PixelFrame::new(400, 200, rgba.into()).unwrap();
        let rect = PixelRect::new(100, 50, 200, 40);
        let look = Look::new(&dark_colors()).with_glass(Glass::Frosted);
        let frost = frosted_region(&wallpaper, rect, frosted_radius(20), FROSTED_SATURATION_PERCENT).unwrap().to_straight();
        let plain = crop(&wallpaper, rect).unwrap().to_straight();
        let neighbours = |rgba: &[u8]| rgba.chunks_exact(4).zip(rgba.chunks_exact(4).skip(1)).map(|(a, b)| u32::from(a[1].abs_diff(b[1]))).sum::<u32>();
        assert!(neighbours(&frost) * 4 < neighbours(&plain), "blurred");
        // Saturation: the spread between channels of the mean colour grows.
        let mean = |rgba: &[u8]| [0, 1, 2].map(|channel| rgba.chunks_exact(4).map(|p| u32::from(p[channel])).sum::<u32>() / (rgba.len() as u32 / 4));
        let spread = |[r, g, b]: [u32; 3]| r.max(g).max(b) - r.min(g).min(b);
        assert!(spread(mean(&frost)) > spread(mean(&plain)), "saturated");
        let base = glass_base(&wallpaper, rect, &look, Part::TopBar, 20).unwrap().to_straight();
        assert!(base.chunks_exact(4).all(|p| p[3] == 255));
    }

    /// Title bars read over any backdrop, another window's picture too: at
    /// Clear's and Frosted's tints the bar thickens until
    /// the title text reads over black and over white.
    #[test]
    fn text_moves_toward_the_ink_until_it_reads_over_any_backdrop() {
        for colors in [dark_colors(), light_colors()] {
            let look = Look::new(&colors);
            for glass in [Glass::Clear, Glass::Frosted] {
                let alpha = readable_tint(look.paper(), glass.tint(Part::Title), ANY_BACKDROP, look.ink());
                let range = tint_over(look.paper(), alpha, ANY_BACKDROP);
                assert!(worst_contrast(look.ink(), range) >= TEXT_CONTRAST, "{glass:?}");
                for text in [look.text, look.muted] {
                    let fixed = legible_over(text, look.ink(), range);
                    assert!(worst_contrast(fixed, range) >= TEXT_CONTRAST, "{glass:?} {text:?} -> {fixed:?}");
                }
            }
        }
    }

    /// No glass rectangle reads outside the picture: past its right or
    /// bottom edge the edge pixel repeats, in every look, and a rectangle
    /// wholly off the picture takes its corner.
    #[test]
    fn glass_past_the_picture_repeats_its_edge() {
        let rgba: Vec<u8> = (0..4 * 3_u8).flat_map(|index| [index * 10, 0, 0, 255]).collect();
        let picture = PixelFrame::new(4, 3, rgba.into()).unwrap();
        let reds = |canvas: Canvas| canvas.to_straight().chunks_exact(4).map(|pixel| pixel[0]).collect::<Vec<_>>();
        assert_eq!(reds(crop(&picture, PixelRect::new(2, 1, 4, 3)).unwrap()), [60, 70, 70, 70, 100, 110, 110, 110, 100, 110, 110, 110]);
        assert_eq!(reds(crop(&picture, PixelRect::new(9, 9, 2, 1)).unwrap()), [110, 110]);
        assert!(crop(&picture, PixelRect::new(0, 0, 0, 2)).is_err(), "no canvas of no size, and no panic");
        let look = Look::new(&dark_colors());
        for glass in [Glass::Solid, Glass::Clear, Glass::Frosted] {
            for rect in [PixelRect::new(3, 2, 5, 5), PixelRect::new(40, 30, 3, 2), PixelRect::new(0, 0, 4, 3)] {
                let base = glass_base(&picture, rect, &look.with_glass(glass), Part::Dock, 20).unwrap();
                assert_eq!((base.width(), base.height()), (rect.width, rect.height), "{glass:?} {rect:?}");
            }
        }
    }

    /// The Cosmoja sheet is the menus' surface: the image covers its cells
    /// whole, the surface is inset from them with the backdrop shaded in
    /// the margin below it, the painter's content shows inside, and a tiny
    /// or one-cell sheet still finishes.
    #[test]
    fn the_sheet_is_an_inset_rounded_surface_with_a_shadow() {
        let look = Look::new(&dark_colors()).with_glass(Glass::Solid);
        let backdrop = PixelFrame::new(400, 200, [200_u8, 200, 200, 255].repeat(400 * 200).into()).unwrap();
        let cell = (9, 20);
        let rect = PixelRect::new(20, 30, 96 * 3, 120);
        let (spec, base) = sheet_glass(&backdrop, rect, &look, cell.1).unwrap();
        let frame = finish_sheet(base, &spec, &backdrop, &look, cell, |canvas| canvas.fill(PixelRect::new(100, 60, 4, 4), [255, 0, 0, 255])).unwrap();
        assert_eq!((frame.width(), frame.height()), (rect.width, rect.height));
        let at = |x: u32, y: u32| frame.rgba()[((y * frame.width() + x) * 4) as usize..][..4].to_vec();
        let (side, top, bottom) = sheet_inset(cell);
        assert_eq!(at(0, 0), vec![200, 200, 200, 255], "the backdrop round the surface");
        assert_eq!(at(rect.width / 2, rect.height / 2)[..3], look.paper(), "the paper inside");
        assert_eq!(at(101, 61), vec![255, 0, 0, 255], "the content");
        assert!(at(rect.width / 2, rect.height - bottom / 2)[0] < 200, "the shadow under it");
        assert!(side > 0 && top > 0 && bottom > top, "the shadow has room below");
        for tiny in [PixelRect::new(0, 0, 1, 1), PixelRect::new(5, 5, 9, 20), PixelRect::new(0, 0, 400, 200)] {
            let (spec, base) = sheet_glass(&backdrop, tiny, &look, cell.1).unwrap();
            finish_sheet(base, &spec, &backdrop, &look, cell, |_| {}).unwrap();
        }
    }

    /// The sheet drawn pixel by pixel, as it was before its inside went
    /// in whole rows (2026-12-19): the oracle for the faster one.
    fn sheet_pixel_by_pixel(base: Canvas, spec: &PanelSpec, backdrop: &PixelFrame, look: &Look, cell: (u32, u32)) -> PixelFrame {
        let ring = |canvas: &mut Canvas, rect: PixelRect, radius: u32, color: [u8; 4]| {
            let radius = super::super::pill_radius(rect, radius);
            let outer = SourceRect { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
            let inner = SourceRect { x: rect.x + 1, y: rect.y + 1, width: rect.width.saturating_sub(2), height: rect.height.saturating_sub(2) };
            for y in rect.y..rect.y + rect.height {
                for x in rect.x..rect.x + rect.width {
                    let coverage = rounded_coverage(outer, radius, CornerMask::ALL, x, y).saturating_sub(rounded_coverage(inner, radius.saturating_sub(1), CornerMask::ALL, x, y));
                    if coverage != 0 {
                        canvas.blend(x as i32, y as i32, [color[0], color[1], color[2], (u32::from(color[3]) * u32::from(coverage) / 255) as u8]);
                    }
                }
            }
        };
        let rect = spec.rect;
        let surface = base.to_straight();
        let mut out = crop(backdrop, rect).unwrap();
        let (side, top, bottom) = sheet_inset(cell);
        let inner = PixelRect::new(side.min(rect.width / 4), top.min(rect.height / 4), 0, 0);
        let inner = PixelRect::new(inner.x, inner.y, rect.width.saturating_sub(inner.x * 2).max(1), rect.height.saturating_sub(inner.y).saturating_sub(bottom.min(rect.height / 4)).max(1));
        let radius = spec.radius.min(inner.width / 2).min(inner.height / 2);
        let outline = SourceRect { x: inner.x, y: inner.y, width: inner.width, height: inner.height };
        let reach = (bottom.max(top).max(side) as f32).max(2.0);
        let drop = reach / 3.0;
        let darkest = pop_shadow_alpha(look);
        let bounds = [inner.x as f32, inner.y as f32 + drop, (inner.x + inner.width) as f32, (inner.y + inner.height) as f32 + drop];
        for y in 0..rect.height {
            for x in 0..rect.width {
                let coverage = rounded_coverage(outline, radius, CornerMask::ALL, x, y);
                if coverage != 255 {
                    let distance = super::super::chrome::rounded_distance(x as f32 + 0.5, y as f32 + 0.5, bounds, radius as f32);
                    let fade = (1.0 - distance.max(0.0) / reach).clamp(0.0, 1.0);
                    let alpha = darkest * fade * fade;
                    if alpha >= 0.5 {
                        out.blend(x as i32, y as i32, [0, 0, 0, alpha.round() as u8]);
                    }
                }
                if coverage != 0 {
                    let at = ((y * rect.width + x) * 4) as usize;
                    out.blend(x as i32, y as i32, [surface[at], surface[at + 1], surface[at + 2], coverage]);
                }
            }
        }
        let [r, g, b] = look.text;
        ring(&mut out, inner, radius, [r, g, b, 41]);
        if inner.width > 2 && inner.height > 2 {
            ring(&mut out, PixelRect::new(inner.x + 1, inner.y + 1, inner.width - 2, inner.height - 2), radius.saturating_sub(1), rim(look));
        }
        out.into_frame()
    }

    /// The sheet with its inside in whole rows is the same picture, pixel
    /// for pixel, in every glass, over a backdrop that changes everywhere,
    /// for menus' sizes and the odd and tiny ones.
    #[test]
    fn the_sheet_in_rows_is_the_sheet_pixel_by_pixel() {
        let (width, height) = (420_u32, 260_u32);
        let rgba: Vec<u8> = (0..width * height).flat_map(|at| [(at % 251) as u8, (at / 7 % 241) as u8, (at / 13 % 239) as u8, 255]).collect();
        let backdrop = PixelFrame::new(width, height, rgba.into()).unwrap();
        for cell in [(9, 20), (13, 29)] {
            for glass in [Glass::Solid, Glass::Clear, Glass::Frosted] {
                let look = Look::new(&dark_colors()).with_glass(glass);
                for rect in [PixelRect::new(0, 0, 1, 1), PixelRect::new(5, 5, 9, 20), PixelRect::new(3, 7, 37, 41), PixelRect::new(20, 30, 96 * 3, 120), PixelRect::new(0, 0, 413, 247)] {
                    let (spec, base) = sheet_glass(&backdrop, rect, &look, cell.1).unwrap();
                    let expected = sheet_pixel_by_pixel(base.clone(), &spec, &backdrop, &look, cell);
                    let drawn = finish_sheet(base, &spec, &backdrop, &look, cell, |_| {}).unwrap();
                    assert!(drawn.rgba() == expected.rgba(), "{glass:?} {rect:?} cell {cell:?}");
                }
            }
        }
    }
}
