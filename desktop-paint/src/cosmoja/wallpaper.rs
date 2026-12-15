// SPDX-License-Identifier: AGPL-3.0-only
//! The wallpaper: a picture scaled to cover the screen (cropped to the
//! screen's shape around its centre), kept until the picture or the screen
//! size changes, and a built-in gradient for when no picture loads.
use crate::frame::PixelFrame;
use anyhow::Result;

/// `source` scaled to cover `width` x `height`: cropped to that shape
/// around its centre, averaged where it shrinks and interpolated where it
/// grows. The result is opaque.
pub fn cover(source: &PixelFrame, width: u32, height: u32) -> Result<PixelFrame> {
    let (width, height) = (width.max(1), height.max(1));
    let (sw, sh) = (u64::from(source.width()), u64::from(source.height()));
    let (w, h) = (u64::from(width), u64::from(height));
    // The crop, in source pixels, with the screen's shape.
    let (crop_w, crop_h) = if sw * h > w * sh { ((sh * w / h).max(1), sh) } else { (sw, (sw * h / w).max(1)) };
    let (crop_x, crop_y) = ((sw - crop_w) / 2, (sh - crop_h) / 2);
    let scale_x = crop_w as f32 / width as f32;
    let scale_y = crop_h as f32 / height as f32;
    let stride = source.width() as usize * 4;
    let rgba = source.rgba();
    let mut out = vec![0_u8; width as usize * height as usize * 4];
    let span = |index: u32, scale: f32, origin: u64, limit: u64| {
        let start = origin as f32 + index as f32 * scale;
        let first = start.floor() as u64;
        let last = ((start + scale).ceil() as u64).max(first + 1).min(origin + limit);
        (first.min(origin + limit - 1) as usize, last as usize)
    };
    if scale_x >= 1.0 && scale_y >= 1.0 {
        let columns: Vec<(usize, usize)> = (0..width).map(|x| span(x, scale_x, crop_x, crop_w)).collect();
        for (y, row) in out.chunks_exact_mut(width as usize * 4).enumerate() {
            let (top, bottom) = span(y as u32, scale_y, crop_y, crop_h);
            for (pixel, &(left, right)) in row.chunks_exact_mut(4).zip(&columns) {
                let mut sum = [0_u32; 3];
                for source_row in top..bottom {
                    let start = source_row * stride + left * 4;
                    for value in rgba[start..start + (right - left) * 4].chunks_exact(4) {
                        sum[0] += u32::from(value[0]);
                        sum[1] += u32::from(value[1]);
                        sum[2] += u32::from(value[2]);
                    }
                }
                let count = ((bottom - top) * (right - left)).max(1) as u32;
                pixel[..3].copy_from_slice(&sum.map(|total| ((total + count / 2) / count) as u8));
                pixel[3] = 255;
            }
        }
    } else {
        let sample = |coordinate: f32, origin: u64, limit: u64| {
            let position = (coordinate - 0.5).clamp(0.0, (limit - 1) as f32);
            let low = position.floor();
            let index = origin as usize + low as usize;
            let next = (index + 1).min((origin + limit - 1) as usize);
            (index, next, position - low)
        };
        let columns: Vec<(usize, usize, f32)> = (0..width).map(|x| sample((x as f32 + 0.5) * scale_x, crop_x, crop_w)).collect();
        for (y, row) in out.chunks_exact_mut(width as usize * 4).enumerate() {
            let (top, bottom, fy) = sample((y as f32 + 0.5) * scale_y, crop_y, crop_h);
            for (pixel, &(left, right, fx)) in row.chunks_exact_mut(4).zip(&columns) {
                for channel in 0..3 {
                    let at = |row: usize, column: usize| f32::from(rgba[row * stride + column * 4 + channel]);
                    let upper = at(top, left) + (at(top, right) - at(top, left)) * fx;
                    let lower = at(bottom, left) + (at(bottom, right) - at(bottom, left)) * fx;
                    pixel[channel] = (upper + (lower - upper) * fy).round().clamp(0.0, 255.0) as u8;
                }
                pixel[3] = 255;
            }
        }
    }
    PixelFrame::new(width, height, out.into())
}

/// The covered wallpaper of the last picture and screen size asked for.
/// The picture is named by an id the caller chooses (its file and
/// modification time), so a frame that asks again reuses the pixels.
#[derive(Debug, Default)]
pub struct WallpaperCache {
    kept: Option<(String, (u32, u32), PixelFrame)>,
}

impl WallpaperCache {
    /// The wallpaper `id` covering `size`; `source` loads the picture when
    /// the cache does not hold it.
    pub fn covered(&mut self, id: &str, size: (u32, u32), source: impl FnOnce() -> Result<PixelFrame>) -> Result<&PixelFrame> {
        let hit = self.kept.as_ref().is_some_and(|(kept, kept_size, _)| kept == id && *kept_size == size);
        if !hit {
            let frame = cover(&source()?, size.0, size.1)?;
            self.kept = Some((id.to_owned(), size, frame));
        }
        Ok(&self.kept.as_ref().expect("wallpaper kept").2)
    }

    /// Whether the next [`Self::covered`] for `id` and `size` reuses the
    /// pixels: nothing new needs sending.
    pub fn holds(&self, id: &str, size: (u32, u32)) -> bool {
        self.kept.as_ref().is_some_and(|(kept, kept_size, _)| kept == id && *kept_size == size)
    }

    /// The covered wallpaper held, whatever it is.
    pub fn kept(&self) -> Option<&PixelFrame> {
        self.kept.as_ref().map(|(_, _, frame)| frame)
    }
}

/// The built-in wallpaper: a dusk gradient in jacaranda violet (dark) or
/// its morning version (light), with a soft glow up and to the left. It is
/// drawn small and covered up, so any size costs about the same.
pub fn builtin(dark: bool) -> PixelFrame {
    const W: u32 = 160;
    const H: u32 = 100;
    let (from, to, glow): ([u8; 3], [u8; 3], [u8; 3]) = if dark {
        ([58, 40, 96], [12, 16, 34], [150, 96, 190])
    } else {
        ([226, 212, 246], [196, 214, 244], [255, 244, 252])
    };
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            let (u, v) = (x as f32 / (W - 1) as f32, y as f32 / (H - 1) as f32);
            let t = (u * 0.45 + v * 0.55).clamp(0.0, 1.0);
            let (gx, gy) = (u - 0.28, (v - 0.22) * 1.6);
            let g = (1.0 - (gx * gx + gy * gy).sqrt() / 0.55).clamp(0.0, 1.0);
            let g = g * g * if dark { 0.45 } else { 0.6 };
            for channel in 0..3 {
                let base = f32::from(from[channel]) + (f32::from(to[channel]) - f32::from(from[channel])) * t;
                rgba.push((base + (f32::from(glow[channel]) - base) * g).round() as u8);
            }
            rgba.push(255);
        }
    }
    PixelFrame::new(W, H, rgba.into()).expect("a nonempty gradient")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(width: u32, height: u32, at: impl Fn(u32, u32) -> [u8; 4]) -> PixelFrame {
        let mut rgba = Vec::new();
        for y in 0..height {
            for x in 0..width {
                rgba.extend(at(x, y));
            }
        }
        PixelFrame::new(width, height, rgba.into()).unwrap()
    }

    fn pixel(frame: &PixelFrame, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * frame.width() + x) * 4) as usize;
        frame.rgba()[at..at + 4].try_into().unwrap()
    }

    #[test]
    fn cover_crops_the_long_side_around_the_centre() {
        // A wide picture: red left third, green middle, blue right third.
        let source = frame(300, 100, |x, _| match x / 100 {
            0 => [255, 0, 0, 255],
            1 => [0, 255, 0, 255],
            _ => [0, 0, 255, 255],
        });
        let square = cover(&source, 50, 50).unwrap();
        assert_eq!((square.width(), square.height()), (50, 50));
        // The square shows the middle third only.
        assert_eq!(pixel(&square, 0, 0), [0, 255, 0, 255]);
        assert_eq!(pixel(&square, 49, 49), [0, 255, 0, 255]);
    }

    #[test]
    fn cover_grows_smoothly() {
        let source = frame(2, 1, |x, _| if x == 0 { [0, 0, 0, 255] } else { [200, 200, 200, 255] });
        let wide = cover(&source, 100, 50).unwrap();
        let middle = pixel(&wide, 50, 25)[0];
        assert!(middle > 60 && middle < 140, "{middle}");
        assert_eq!(pixel(&wide, 0, 0)[0], 0);
        assert_eq!(pixel(&wide, 99, 0)[0], 200);
    }

    #[test]
    fn cache_reuses_the_covered_picture() {
        let mut cache = WallpaperCache::default();
        let mut loads = 0;
        for _ in 0..3 {
            cache
                .covered("jacaranda", (64, 40), || {
                    loads += 1;
                    Ok(builtin(true))
                })
                .unwrap();
        }
        assert_eq!(loads, 1);
        assert!(cache.holds("jacaranda", (64, 40)));
        assert!(!cache.holds("jacaranda", (65, 40)));
    }

    #[test]
    fn builtin_light_is_lighter_than_dark() {
        let mean = |frame: &PixelFrame| frame.rgba().iter().map(|&v| u64::from(v)).sum::<u64>() / frame.rgba().len() as u64;
        assert!(mean(&builtin(false)) > mean(&builtin(true)) + 80);
    }
}
