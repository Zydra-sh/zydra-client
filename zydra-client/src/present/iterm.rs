// SPDX-License-Identifier: AGPL-3.0-only
//! iTerm2 inline images (`OSC 1337 ; File=`), ported from the guest
//! (`compositor/output.rs`, `iterm_image`). The tier itself is
//! [`super::sixel::CanvasPresenter`] with [`super::sixel::Format::Iterm`]:
//! it composes and tiles the cells, this module turns a tile into an
//! image.

use std::io::Write as _;

/// Tile size in pixels: PNG is several times smaller than Sixel for the
/// same area, so tiles are larger (the guest's size).
pub(super) const TILE: (usize, usize) = (768, 192);

/// Appends one inline image of `rgb` (opaque, `width * height * 3` bytes,
/// row by row) sized to `cols` by `rows` cells, so it covers them exactly
/// whatever the terminal's pixel density. `doNotMoveCursor` is WezTerm's;
/// the presenter places the cursor again anyway.
/// iterm2.com/documentation-images.html, wezterm.org/imgcat.html.
pub(super) fn image(out: &mut Vec<u8>, rgb: &[u8], width: usize, height: usize, cols: usize, rows: usize) {
    let Some(png) = encode_png(rgb, width, height) else { return };
    let _ = write!(out, "\x1b]1337;File=inline=1;size={};width={cols};height={rows};preserveAspectRatio=0;doNotMoveCursor=1:", png.len());
    base64(&png, out);
    out.push(0x07);
}

fn encode_png(rgb: &[u8], width: usize, height: usize) -> Option<Vec<u8>> {
    let mut png = Vec::with_capacity(rgb.len() / 4);
    let mut encoder = png::Encoder::new(&mut png, u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    // Balanced (zlib 6, adaptive filters) sends 30-40% fewer bytes than
    // Fast on desktop pictures (the guest's measurement); on a local
    // terminal the bytes go through its parser, which is the slow part.
    encoder.set_compression(png::Compression::Balanced);
    encoder.write_header().ok()?.write_image_data(rgb).ok()?;
    Some(png)
}

/// Standard base64 with padding.
fn base64(bytes: &[u8], out: &mut Vec<u8>) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    out.reserve(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for position in 0..4 {
            if position <= chunk.len() {
                out.push(ALPHABET[(word >> (18 - 6 * position)) as usize & 63]);
            } else {
                out.push(b'=');
            }
        }
    }
}
