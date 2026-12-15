// SPDX-License-Identifier: AGPL-3.0-only
//! A tile's chrome: its rounded 1 px border, the inverse mask outside its
//! corners, the separator of a stacked tile, and the mask that clears a
//! pixel app's content under them.
use crate::{
    canvas::{Canvas, IconFrame, PixelRect, TagIcon, draw_icon, draw_title_tag_icon},
    cells::over,
    frame::{AppSize, PixelFrame},
    inline::rect_pixel_geometry,
    layout::{CornerMask, Rect},
    palette::ThemeColors,
};
use anyhow::Result;

pub const ROUNDED_RADIUS: u32 = 10;
const ROUNDED_STROKE: u32 = 1;
const SAMPLE_SCALE: i128 = 8;
const SAMPLE_OFFSETS: [i128; 4] = [1, 3, 5, 7];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// The byte length of a `width` x `height` RGBA buffer, if it is addressable.
pub fn rgba_byte_len(width: u32, height: u32) -> Option<usize> {
    let bytes = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    (bytes <= isize::MAX as usize).then_some(bytes)
}

/// Returns 4x4 supersampled alpha coverage for a selectively rounded rectangle.
///
/// The rectangle and pixel coordinates share one global coordinate space. The radius is
/// clamped to half of the shorter rectangle dimension.
pub fn rounded_coverage(rect: SourceRect, radius: u32, corners: CornerMask, x: u32, y: u32) -> u8 {
    if rect.width == 0 || rect.height == 0 {
        return 0;
    }

    let left = i128::from(rect.x) * SAMPLE_SCALE;
    let top = i128::from(rect.y) * SAMPLE_SCALE;
    let right = (i128::from(rect.x) + i128::from(rect.width)) * SAMPLE_SCALE;
    let bottom = (i128::from(rect.y) + i128::from(rect.height)) * SAMPLE_SCALE;
    let pixel_left = i128::from(x) * SAMPLE_SCALE;
    let pixel_top = i128::from(y) * SAMPLE_SCALE;
    if pixel_left >= right
        || pixel_left + SAMPLE_SCALE <= left
        || pixel_top >= bottom
        || pixel_top + SAMPLE_SCALE <= top
    {
        return 0;
    }

    let radius = (i128::from(radius) * SAMPLE_SCALE)
        .min(i128::from(rect.width) * SAMPLE_SCALE / 2)
        .min(i128::from(rect.height) * SAMPLE_SCALE / 2);
    if radius == 0 {
        return 255;
    }
    if (pixel_left >= left + radius && pixel_left + SAMPLE_SCALE <= right - radius)
        || (pixel_top >= top + radius && pixel_top + SAMPLE_SCALE <= bottom - radius)
    {
        return 255;
    }

    // `max` then `min`, not `clamp`: the radius is at most half of each
    // side, so the bounds are in order, and `clamp`'s check of that links
    // i128 formatting into the web player.
    let mut covered = 0;
    for dy in SAMPLE_OFFSETS {
        let sample_y = pixel_top + dy;
        let nearest_y = sample_y.max(top + radius).min(bottom - radius);
        for dx in SAMPLE_OFFSETS {
            let sample_x = pixel_left + dx;
            if sample_x < left || sample_x >= right || sample_y < top || sample_y >= bottom {
                continue;
            }
            let rounded = if sample_x < left + radius && sample_y < top + radius {
                corners.top_left
            } else if sample_x >= right - radius && sample_y < top + radius {
                corners.top_right
            } else if sample_x >= right - radius && sample_y >= bottom - radius {
                corners.bottom_right
            } else if sample_x < left + radius && sample_y >= bottom - radius {
                corners.bottom_left
            } else {
                false
            };
            if !rounded {
                covered += 1;
                continue;
            }
            let nearest_x = sample_x.max(left + radius).min(right - radius);
            let distance_x = sample_x - nearest_x;
            let distance_y = sample_y - nearest_y;
            covered +=
                u32::from(distance_x * distance_x + distance_y * distance_y <= radius * radius);
        }
    }
    ((covered * 255 + 8) / 16) as u8
}

pub fn rounded_border_rgba(
    width: u32,
    height: u32,
    radius: u32,
    stroke: u32,
    color: [u8; 4],
    corners: CornerMask,
) -> Vec<u8> {
    rounded_border_rgba_inner(
        width, height, radius, stroke, color, [0; 3], corners, None, false,
    )
}

/// Generates above-text chrome with an inverse-background outer mask, a 10 px radius,
/// a one-physical-pixel stroke, and an optional muted top separator.
pub fn rounded_chrome_rgba(
    width: u32,
    height: u32,
    color: [u8; 4],
    background: [u8; 3],
    corners: CornerMask,
    separator: Option<[u8; 4]>,
) -> Vec<u8> {
    rounded_border_rgba_inner(
        width,
        height,
        ROUNDED_RADIUS,
        ROUNDED_STROKE,
        color,
        background,
        corners,
        separator,
        true,
    )
}
#[allow(clippy::too_many_arguments)]
fn rounded_border_rgba_inner(
    width: u32,
    height: u32,
    radius: u32,
    stroke: u32,
    color: [u8; 4],
    background: [u8; 3],
    corners: CornerMask,
    separator: Option<[u8; 4]>,
    mask_outside: bool,
) -> Vec<u8> {
    let byte_len =
        rgba_byte_len(width, height).expect("rounded RGBA dimensions exceed addressable memory");
    let mut rgba = vec![0; byte_len];
    if width == 0 || height == 0 || stroke == 0 {
        return rgba;
    }

    // Away from the edges both the outer and the inner rounded rectangle
    // cover a pixel fully, so it stays clear: only the bands within the
    // radius plus the stroke of an edge are computed.
    let band = radius.saturating_add(stroke);
    let interior_rows = band..height.saturating_sub(band);
    let interior_columns = band.min(width)..width.saturating_sub(band).max(band.min(width));
    let row_bytes = width as usize * 4;
    for (y, row) in rgba.chunks_exact_mut(row_bytes).enumerate() {
        let y = y as u32;
        let skipped = if interior_rows.contains(&y) { interior_columns.clone() } else { 0..0 };
        for x in (0..skipped.start).chain(skipped.end..width) {
            let at = x as usize * 4;
            row[at..at + 4].copy_from_slice(&rounded_border_pixel(
                width,
                height,
                radius,
                stroke,
                color,
                background,
                corners,
                separator,
                mask_outside,
                x,
                y,
            ));
        }
    }
    rgba
}

#[allow(clippy::too_many_arguments)]
fn rounded_border_pixel(
    width: u32,
    height: u32,
    radius: u32,
    stroke: u32,
    color: [u8; 4],
    background: [u8; 3],
    corners: CornerMask,
    separator: Option<[u8; 4]>,
    mask_outside: bool,
    x: u32,
    y: u32,
) -> [u8; 4] {
    let mut pixel = [0; 4];
    let outer = SourceRect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let inset = stroke.saturating_mul(2);
    let inner = SourceRect {
        x: stroke,
        y: stroke,
        width: width.saturating_sub(inset),
        height: height.saturating_sub(inset),
    };
    let suppress_connected_top = mask_outside && separator.is_some();
    let suppress_connected_bottom = mask_outside && !corners.bottom_left && !corners.bottom_right;
    let outer_coverage = rounded_coverage(outer, radius, corners, x, y);
    let inner_coverage = rounded_coverage(inner, radius.saturating_sub(stroke), corners, x, y);
    let interior_x = x >= stroke && x < width.saturating_sub(stroke);
    let connected_top = suppress_connected_top && y < stroke && interior_x;
    let connected_bottom =
        suppress_connected_bottom && y >= height.saturating_sub(stroke) && interior_x;
    let border_alpha = if connected_top || connected_bottom {
        0
    } else {
        scale_alpha(color[3], outer_coverage.saturating_sub(inner_coverage))
    };
    if mask_outside {
        let outside_alpha = 255_u8.saturating_sub(outer_coverage);
        let alpha = outside_alpha.saturating_add(border_alpha);
        if alpha != 0 {
            for channel in 0..3 {
                pixel[channel] = ((u16::from(background[channel]) * u16::from(outside_alpha)
                    + u16::from(color[channel]) * u16::from(border_alpha)
                    + u16::from(alpha) / 2)
                    / u16::from(alpha)) as u8;
            }
            pixel[3] = alpha;
        }
    } else if border_alpha != 0 {
        pixel[..3].copy_from_slice(&color[..3]);
        pixel[3] = border_alpha;
    }

    if y == 0
        && interior_x
        && let Some(separator) = separator
    {
        let separator_alpha = scale_alpha(separator[3], outer_coverage);
        if separator_alpha != 0 {
            pixel[..3].copy_from_slice(&separator[..3]);
            pixel[3] = separator_alpha;
        }
    }
    pixel
}

/// Visits only the one-pixel edges and corner squares that chrome can occupy.
#[allow(clippy::too_many_arguments)]
pub fn visit_chrome_pixels(
    width: u32,
    height: u32,
    rows: std::ops::Range<u32>,
    color: [u8; 4],
    background: [u8; 3],
    corners: CornerMask,
    separator: Option<[u8; 4]>,
    mut visit: impl FnMut(u32, u32, [u8; 4]),
) {
    for y in rows.start..rows.end.min(height) {
        let edge = if y < ROUNDED_STROKE || y >= height.saturating_sub(ROUNDED_STROKE) {
            width
        } else if y < ROUNDED_RADIUS || y >= height.saturating_sub(ROUNDED_RADIUS) {
            ROUNDED_RADIUS.min(width)
        } else {
            ROUNDED_STROKE.min(width)
        };
        for x in (0..edge).chain(edge.max(width.saturating_sub(edge))..width) {
            visit(
                x,
                y,
                rounded_border_pixel(
                    width,
                    height,
                    ROUNDED_RADIUS,
                    ROUNDED_STROKE,
                    color,
                    background,
                    corners,
                    separator,
                    true,
                    x,
                    y,
                ),
            );
        }
    }
}

/// Applies the fixed selective outer rounded mask to an RGBA patch in place.
///
/// `patch.x` and `patch.y` locate the patch in full-frame coordinates.
pub fn apply_rounded_mask(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    patch: SourceRect,
    corners: CornerMask,
) -> anyhow::Result<()> {
    apply_selective_rounded_mask(
        rgba,
        patch,
        SourceRect {
            x: 0,
            y: 0,
            width,
            height,
        },
        ROUNDED_RADIUS,
        corners,
        None,
    )
}

/// Clears content from the fixed one-pixel chrome stroke and selectively rounded corners.
pub fn apply_inner_rounded_mask(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    corners: CornerMask,
) -> anyhow::Result<()> {
    apply_inner_rounded_mask_patch(
        rgba,
        width,
        height,
        SourceRect {
            x: 0,
            y: 0,
            width,
            height,
        },
        corners,
    )
}

/// Applies the inner rounded mask to an RGBA patch in full-frame coordinates.
pub fn apply_inner_rounded_mask_patch(
    rgba: &mut [u8],
    width: u32,
    height: u32,
    patch: SourceRect,
    corners: CornerMask,
) -> anyhow::Result<()> {
    let inset = ROUNDED_STROKE.saturating_mul(2);
    let unmasked_bottom = if !corners.bottom_left && !corners.bottom_right && height != 0 {
        Some(height - 1)
    } else {
        None
    };
    apply_selective_rounded_mask(
        rgba,
        patch,
        SourceRect {
            x: ROUNDED_STROKE,
            y: ROUNDED_STROKE,
            width: width.saturating_sub(inset),
            height: height.saturating_sub(inset),
        },
        ROUNDED_RADIUS.saturating_sub(ROUNDED_STROKE),
        corners,
        unmasked_bottom,
    )
}

/// How much of the pixel at `x`, `y` of a `width` x `height` picture
/// [`apply_inner_rounded_mask`] keeps, 0 to 255: for a client that scales
/// a picture to its place and masks it there, pixel by pixel.
pub fn inner_rounded_coverage(width: u32, height: u32, corners: CornerMask, x: u32, y: u32) -> u8 {
    let mask = SourceRect { x: ROUNDED_STROKE, y: ROUNDED_STROKE, width: width.saturating_sub(ROUNDED_STROKE * 2), height: height.saturating_sub(ROUNDED_STROKE * 2) };
    let radius = ROUNDED_RADIUS.saturating_sub(ROUNDED_STROKE);
    let (right, bottom) = (mask.x + mask.width, mask.y + mask.height);
    let across = x >= mask.x && x < right;
    if !corners.bottom_left && !corners.bottom_right && height != 0 && y == height - 1 && across {
        return 255;
    }
    let reach = radius.min(mask.width.div_ceil(2)).min(mask.height.div_ceil(2));
    let down = y >= mask.y && y < bottom;
    if across && down && ((x >= mask.x + reach && x + reach < right) || (y >= mask.y + reach && y + reach < bottom)) {
        return 255;
    }
    rounded_coverage(mask, radius, corners, x, y)
}

fn apply_selective_rounded_mask(
    rgba: &mut [u8],
    patch: SourceRect,
    mask: SourceRect,
    radius: u32,
    corners: CornerMask,
    unmasked_bottom: Option<u32>,
) -> anyhow::Result<()> {
    let expected_len = rgba_byte_len(patch.width, patch.height);
    anyhow::ensure!(
        expected_len == Some(rgba.len()),
        "rounded-mask RGBA length does not match patch dimensions"
    );
    if rgba.is_empty() {
        return Ok(());
    }

    let patch_width = usize::try_from(patch.width).expect("validated rounded-mask patch width");
    let mask_right = u64::from(mask.x) + u64::from(mask.width);
    let mask_bottom = u64::from(mask.y) + u64::from(mask.height);
    // Only the edge bands can change alpha. Do not sample the fully covered
    // interior of a full-resolution browser frame for every presentation.
    let inset = u64::from(
        radius
            .min(mask.width.div_ceil(2))
            .min(mask.height.div_ceil(2)),
    );
    let row_bytes = patch_width * 4;
    for (row_index, row) in rgba.chunks_exact_mut(row_bytes).enumerate() {
        let global_y = u64::from(patch.y) + row_index as u64;
        let opaque = if global_y <= u64::from(u32::MAX)
            && (unmasked_bottom == Some(global_y as u32)
                || (global_y >= u64::from(mask.y) + inset
                    && global_y + 1 <= mask_bottom.saturating_sub(inset)))
        {
            (u64::from(mask.x), mask_right)
        } else if global_y <= u64::from(u32::MAX)
            && global_y >= u64::from(mask.y)
            && global_y < mask_bottom
        {
            (u64::from(mask.x) + inset, mask_right.saturating_sub(inset))
        } else {
            (0, 0)
        };
        let local_edge = |edge: u64| {
            edge.min(u64::from(u32::MAX) + 1)
                .saturating_sub(u64::from(patch.x))
                .min(u64::from(patch.width)) as usize
        };
        let start = local_edge(opaque.0);
        let end = local_edge(opaque.1).max(start);
        let (before, rest) = row.split_at_mut(start * 4);
        let after = &mut rest[(end - start) * 4..];
        for (span, offset) in [(before, 0), (after, end)] {
            for (column, pixel) in span.chunks_exact_mut(4).enumerate() {
                let global_x = u64::from(patch.x) + (offset + column) as u64;
                let coverage = match (u32::try_from(global_x), u32::try_from(global_y)) {
                    (Ok(x), Ok(y)) => {
                        if unmasked_bottom == Some(y) && x >= mask.x && u64::from(x) < mask_right {
                            255
                        } else {
                            rounded_coverage(mask, radius, corners, x, y)
                        }
                    }
                    _ => 0,
                };
                if coverage != 255 {
                    pixel[3] = scale_alpha(pixel[3], coverage);
                }
            }
        }
    }
    Ok(())
}

fn scale_alpha(alpha: u8, coverage: u8) -> u8 {
    ((u16::from(alpha) * u16::from(coverage) + 127) / 255) as u8
}

/// How a tile's border stands out: the focused tile most, a hovered one
/// (a click would focus it) in between.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Emphasis {
    Plain,
    Hovered,
    Focused,
}

/// A tile's 1 px border: the foreground at 150/255 for the focused tile,
/// 104/255 for the hovered one and 48/255 for the others, precomposed over
/// the canvas so the terminal does not blend it a second time.
pub fn chrome_border(theme: &impl ThemeColors, emphasis: Emphasis) -> [u8; 4] {
    let foreground = theme.foreground();
    let alpha = match emphasis {
        Emphasis::Focused => 150,
        Emphasis::Hovered => 104,
        Emphasis::Plain => 48,
    };
    let [r, g, b] = over(
        [foreground[0], foreground[1], foreground[2], alpha],
        theme.canvas(),
    );
    [r, g, b, 255]
}

/// White at this alpha over a hovered tile. Kitty composites in linear
/// light, so it lifts near-black content by about 9% (sRGB 7 to 31) and
/// mid-grey by about 1%; alpha 20 turned dark windows grey (7 to 80).
pub const HOVER_LIFT_ALPHA: u8 = 3;

/// The translucent veil over a hovered tile's card: one flat colour with the
/// card's rounded corners cut out. With `inner`, the card is that part of
/// the `width` x `height` image (an overview card in its window's shape) and
/// the rest is clear. It compresses to a few hundred bytes and stays on the
/// terminal, so moving the hover re-places it.
pub fn hover_veil(width: u32, height: u32, corners: CornerMask, inner: Option<PixelRect>) -> Result<PixelFrame> {
    let inner = inner.unwrap_or(PixelRect::new(0, 0, width, height));
    let (card_width, card_height) = (inner.width.min(width.saturating_sub(inner.x)), inner.height.min(height.saturating_sub(inner.y)));
    let mut card = [255, 255, 255, HOVER_LIFT_ALPHA].repeat(card_width as usize * card_height as usize);
    apply_inner_rounded_mask(&mut card, card_width, card_height, corners)?;
    let mut rgba = vec![0; width as usize * height as usize * 4];
    if card_width != 0 {
        for (y, line) in card.chunks_exact(card_width as usize * 4).enumerate() {
            let at = ((inner.y as usize + y) * width as usize + inner.x as usize) * 4;
            rgba[at..at + line.len()].copy_from_slice(line);
        }
    }
    PixelFrame::new(width, height, rgba.into())
}

/// The border of a tile a phone controls: the interface accent, at 230/255
/// focused, 200 hovered and 170 otherwise, precomposed over the canvas.
pub fn chrome_phone_border(theme: &impl ThemeColors, emphasis: Emphasis) -> [u8; 4] {
    let accent = theme.ui_accent();
    let alpha = match emphasis {
        Emphasis::Focused => 230,
        Emphasis::Hovered => 200,
        Emphasis::Plain => 170,
    };
    let [r, g, b] = over([accent[0], accent[1], accent[2], alpha], theme.canvas());
    [r, g, b, 255]
}

/// Where a tile's chrome image lies and what its title tag is fitted to:
/// the tile `rect` grown one row up for the tag, the image's pixel size,
/// the card's (the tile's) pixel size and its top in the image, and the
/// tile's cell size.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChromeGeometry {
    pub rect: Rect,
    pub width: u32,
    pub height: u32,
    pub card_width: u32,
    pub card_height: u32,
    pub border_y: u32,
    pub cell: (u32, u32),
}

pub fn chrome_geometry(rect: Rect, area: AppSize) -> ChromeGeometry {
    let chrome = Rect::new(rect.left, rect.top.saturating_sub(1), rect.width, rect.height.saturating_add(1));
    let (width, height) = rect_pixel_size(chrome, area);
    let (card_width, card_height) = rect_pixel_size(rect, area);
    ChromeGeometry {
        rect: chrome,
        width,
        height,
        card_width,
        card_height,
        border_y: height.saturating_sub(card_height),
        cell: effective_cell_metrics(rect, card_width, card_height),
    }
}

/// The separator's alpha over a stacked tile's border colour.
const CONNECTED_SEPARATOR_ALPHA: u8 = 96;

/// The muted line a tile stacked under another draws on its top edge, in
/// its border's colour.
pub fn chrome_separator(border: [u8; 4], connected: bool) -> Option<[u8; 4]> {
    connected.then_some([border[0], border[1], border[2], CONNECTED_SEPARATOR_ALPHA])
}

/// The colours of a tile's chrome image: its border, a stacked tile's
/// separator, the canvas under it and its title tag's accent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChromeLook {
    pub border: [u8; 4],
    pub separator: Option<[u8; 4]>,
    pub canvas: [u8; 3],
    pub accent: [u8; 3],
}

/// The phone's screen inside a tile a phone controls: where its content
/// draws, in the card's pixels, and its outline's colour.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhoneScreen {
    pub rect: PixelRect,
    pub outline: [u8; 4],
}

/// A tile's chrome image as the compositor places it over
/// `geometry.rect` (above the text): the card's rounded border
/// `geometry.border_y` px down, the title tag on its top edge. With
/// `phone`, the tag shows a phone and the phone's screen inside the card
/// gets a rounded outline of its own, under the card's border where they
/// meet. Also the tag's lowest inked row.
pub fn chrome_image(geometry: &ChromeGeometry, look: ChromeLook, corners: CornerMask, title: &str, phone: Option<PhoneScreen>) -> Result<(PixelFrame, u32)> {
    let mut canvas = Canvas::new(geometry.width, geometry.height)?;
    if let Some(PhoneScreen { rect, outline }) = phone {
        let rgba = rounded_border_rgba(rect.width, rect.height, ROUNDED_RADIUS, ROUNDED_STROKE, outline, CornerMask::ALL);
        let screen = IconFrame::new(rect.width, rect.height, rgba)?;
        draw_icon(&mut canvas, &screen, PixelRect::new(rect.x, geometry.border_y + rect.y, rect.width, rect.height));
    }
    let rgba = rounded_chrome_rgba(geometry.card_width, geometry.card_height, look.border, look.canvas, corners, look.separator);
    let chrome = IconFrame::new(geometry.card_width, geometry.card_height, rgba)?;
    draw_icon(&mut canvas, &chrome, PixelRect::new(0, geometry.border_y, geometry.card_width, geometry.card_height));
    let icon = if phone.is_some() { TagIcon::Phone } else { TagIcon::None };
    let title_bottom = draw_title_tag_icon(&mut canvas, title, icon, look.accent, look.canvas, geometry.border_y, geometry.cell.0, geometry.cell.1);
    Ok((canvas.into_frame(), title_bottom))
}

/// The part of [`chrome_image`] inside `part`, a rectangle of its pixels,
/// as that image shows it there: a client that sends a tile's chrome as
/// its strips (the top with the title tag, the bottom, the two sides)
/// draws again only the strips a resize changes, a fraction of the whole
/// image. The title tag is drawn when `part` starts at the image's
/// top-left corner and is as wide as the image.
pub fn chrome_part(geometry: &ChromeGeometry, look: ChromeLook, corners: CornerMask, title: &str, part: PixelRect) -> Result<PixelFrame> {
    let mut canvas = Canvas::new(part.width.max(1), part.height.max(1))?;
    let (right, bottom) = (part.x.saturating_add(part.width), part.y.saturating_add(part.height));
    let rows = part.y.saturating_sub(geometry.border_y)..bottom.saturating_sub(geometry.border_y);
    let rgba = (geometry.card_width, geometry.card_height);
    visit_chrome_pixels(rgba.0, rgba.1, rows, look.border, look.canvas, corners, look.separator, |x, y, pixel| {
        let y = y + geometry.border_y;
        if (part.x..right).contains(&x) && (part.y..bottom).contains(&y) {
            canvas.blend_row(x - part.x, y - part.y, &pixel);
        }
    });
    if (part.x, part.y, part.width) == (0, 0, geometry.width) {
        draw_title_tag_icon(&mut canvas, title, TagIcon::None, look.accent, look.canvas, geometry.border_y, geometry.cell.0, geometry.cell.1);
    }
    Ok(canvas.into_frame())
}

pub fn rect_pixel_size(rect: Rect, size: AppSize) -> (u32, u32) {
    let (_, _, width, height) = rect_pixel_geometry(rect, size);
    (width, height)
}

pub fn effective_cell_metrics(rect: Rect, width: u32, height: u32) -> (u32, u32) {
    let axis = |pixels: u32, cells: u16, fallback: u32| {
        if pixels == 0 || cells == 0 {
            fallback
        } else {
            (pixels / u32::from(cells)).max(1)
        }
    };
    (axis(width, rect.width, 8), axis(height, rect.height, 16))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tile's chrome drawn as its four strips is its whole image.
    #[test]
    fn chrome_parts_make_up_the_chrome_image() {
        let size = AppSize { cols: 192, rows: 49, pixel_width: 1920, pixel_height: 1078 };
        let look = ChromeLook { border: [118, 118, 118, 255], separator: None, canvas: [0, 0, 0], accent: [204, 4, 3] };
        let stacked = ChromeLook { separator: Some([118, 118, 118, 96]), ..look };
        let bottomless = CornerMask { top_left: true, top_right: true, bottom_right: false, bottom_left: false };
        for (rect, look, corners, title) in [
            (Rect::new(2, 1, 90, 46), look, CornerMask::ALL, "bash"),
            (Rect::new(95, 20, 40, 3), stacked, bottomless, "a much longer title than the tag has room for, cut"),
            (Rect::new(0, 1, 4, 9), look, CornerMask::ALL, ""),
        ] {
            let geometry = chrome_geometry(rect, size);
            let (whole, _) = chrome_image(&geometry, look, corners, title, None).unwrap();
            let (cell_width, cell_height) = geometry.cell;
            let (width, height) = (geometry.width, geometry.height);
            let top = (2 * cell_height).min(height);
            let side = cell_width.min(width / 2);
            let parts = [
                PixelRect::new(0, 0, width, top),
                PixelRect::new(0, height - cell_height.min(height - top), width, cell_height.min(height - top)),
                PixelRect::new(0, top, side, height - top - cell_height.min(height - top)),
                PixelRect::new(width - side, top, side, height - top - cell_height.min(height - top)),
            ];
            let mut covered = vec![false; (width * height) as usize];
            for part in parts.into_iter().filter(|part| part.width > 0 && part.height > 0) {
                let frame = chrome_part(&geometry, look, corners, title, part).unwrap();
                for y in 0..part.height {
                    for x in 0..part.width {
                        let at = ((part.y + y) * width + part.x + x) as usize;
                        covered[at] = true;
                        let ours = &frame.rgba()[((y * part.width + x) * 4) as usize..][..4];
                        assert_eq!(ours, &whole.rgba()[at * 4..at * 4 + 4], "{rect:?} {title:?} at {},{}", part.x + x, part.y + y);
                    }
                }
            }
            // What no strip covers is clear in the whole image.
            for (at, _) in covered.iter().enumerate().filter(|(_, covered)| !**covered) {
                assert_eq!(whole.rgba()[at * 4 + 3], 0, "{rect:?} pixel {at} inside the card");
            }
        }
    }

    /// A client masking pixel by pixel keeps what the guest's mask keeps.
    #[test]
    fn inner_rounded_coverage_matches_the_inner_mask() {
        let bottomless = CornerMask { top_left: true, top_right: true, bottom_right: false, bottom_left: false };
        let left = CornerMask { top_left: true, top_right: false, bottom_right: false, bottom_left: true };
        for corners in [CornerMask::ALL, bottomless, left] {
            for (width, height) in [(64, 40), (21, 9), (3, 3), (1, 30), (200, 2)] {
                let mut rgba = vec![255; width as usize * height as usize * 4];
                apply_inner_rounded_mask(&mut rgba, width, height, corners).unwrap();
                for y in 0..height {
                    for x in 0..width {
                        let kept = rgba[((y * width + x) * 4 + 3) as usize];
                        assert_eq!(inner_rounded_coverage(width, height, corners, x, y), kept, "{width}x{height} {corners:?} at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn selective_mask_edge_bands_match_scalar_coverage() {
        for (width, height) in [(0, 0), (1, 3), (3, 1), (17, 19), (49, 37)] {
            for bits in 0..16 {
                let corners = CornerMask {
                    top_left: bits & 1 != 0,
                    top_right: bits & 2 != 0,
                    bottom_right: bits & 4 != 0,
                    bottom_left: bits & 8 != 0,
                };
                for origin in [0, 7, u32::MAX - 8] {
                    let mask = SourceRect {
                        x: origin,
                        y: origin,
                        width,
                        height,
                    };
                    let patch = SourceRect {
                        x: origin.saturating_sub(2),
                        y: origin.saturating_sub(2),
                        width: width + 4,
                        height: height + 4,
                    };
                    let original: Vec<u8> = (0..patch.width * patch.height * 4)
                        .map(|index| index.wrapping_mul(73) as u8)
                        .collect();
                    for unmasked_bottom in [None, Some(origin.saturating_add(height))] {
                        let mut expected = original.clone();
                        for (index, pixel) in expected.chunks_exact_mut(4).enumerate() {
                            let x = u64::from(patch.x) + index as u64 % u64::from(patch.width);
                            let y = u64::from(patch.y) + index as u64 / u64::from(patch.width);
                            let coverage = match (u32::try_from(x), u32::try_from(y)) {
                                (Ok(x), Ok(y))
                                    if unmasked_bottom == Some(y)
                                        && x >= mask.x
                                        && u64::from(x)
                                            < u64::from(mask.x) + u64::from(mask.width) =>
                                {
                                    255
                                }
                                (Ok(x), Ok(y)) => rounded_coverage(mask, 17, corners, x, y),
                                _ => 0,
                            };
                            pixel[3] = scale_alpha(pixel[3], coverage);
                        }
                        let mut actual = original.clone();
                        apply_selective_rounded_mask(
                            &mut actual,
                            patch,
                            mask,
                            17,
                            corners,
                            unmasked_bottom,
                        )
                        .unwrap();
                        assert_eq!(actual, expected, "{mask:?} {corners:?} {unmasked_bottom:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn rounded_borders_leave_the_interior_clear_as_every_pixel_computed_does() {
        for (width, height) in [(1, 1), (5, 40), (22, 22), (23, 30), (120, 61)] {
            for bits in 0..16 {
                let corners = CornerMask { top_left: bits & 1 != 0, top_right: bits & 2 != 0, bottom_right: bits & 4 != 0, bottom_left: bits & 8 != 0 };
                for (radius, stroke) in [(0, 1), (10, 1), (10, 3), (4, 2)] {
                    for separator in [None, Some([9, 8, 7, 96])] {
                        for mask_outside in [false, true] {
                            let actual = rounded_border_rgba_inner(width, height, radius, stroke, [200, 180, 160, 150], [10, 20, 30], corners, separator, mask_outside);
                            let expected: Vec<u8> = (0..height)
                                .flat_map(|y| (0..width).map(move |x| (x, y)))
                                .flat_map(|(x, y)| rounded_border_pixel(width, height, radius, stroke, [200, 180, 160, 150], [10, 20, 30], corners, separator, mask_outside, x, y))
                                .collect();
                            assert_eq!(actual, expected, "{width}x{height} {corners:?} r{radius} s{stroke} {separator:?} {mask_outside}");
                        }
                    }
                }
            }
        }
    }
}
