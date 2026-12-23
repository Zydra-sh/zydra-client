// SPDX-License-Identifier: AGPL-3.0-only
//! The window's picture: opaque pixels as `0xAARRGGBB` words, which are
//! the bytes `wl_shm`'s ARGB8888 and an X11 24-bit ZPixmap take on a
//! little-endian machine, so presenting is a copy of rows. Everything is
//! drawn through a clip rect: nothing a pane draws lands outside it.

/// A rect in device pixels; `w` or `h` 0 is empty.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct PxRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl PxRect {
    pub const fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    /// From its edges; an inverted one is empty.
    pub fn from_edges(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { x: left, y: top, w: (right - left).max(0) as u32, h: (bottom - top).max(0) as u32 }
    }

    pub fn right(self) -> i32 {
        self.x + self.w as i32
    }

    pub fn bottom(self) -> i32 {
        self.y + self.h as i32
    }

    pub fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }

    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    pub fn intersect(self, other: Self) -> Self {
        Self::from_edges(self.x.max(other.x), self.y.max(other.y), self.right().min(other.right()), self.bottom().min(other.bottom()))
    }

    pub fn overlaps(self, other: Self) -> bool {
        !self.intersect(other).is_empty()
    }

    pub fn area(self) -> u64 {
        u64::from(self.w) * u64::from(self.h)
    }
}

/// `0xRRGGBB` as an opaque pixel.
pub const fn rgb(value: u32) -> u32 {
    0xFF00_0000 | value
}

pub fn from_rgb(color: [u8; 3]) -> u32 {
    rgb(u32::from(color[0]) << 16 | u32::from(color[1]) << 8 | u32::from(color[2]))
}

/// `over` over `under` at `alpha` of 255, both opaque.
pub fn mix(under: u32, over: u32, alpha: u8) -> u32 {
    let a = u32::from(alpha);
    let channel = |shift: u32| {
        let (u, o) = ((under >> shift) & 0xFF, (over >> shift) & 0xFF);
        ((o * a + u * (255 - a) + 127) / 255) << shift
    };
    0xFF00_0000 | channel(16) | channel(8) | channel(0)
}

pub struct Fb {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl Fb {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height, pixels: vec![rgb(0); width as usize * height as usize] }
    }

    pub fn bounds(&self) -> PxRect {
        PxRect::new(0, 0, self.width, self.height)
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if (width, height) != (self.width, self.height) {
            *self = Self::new(width, height);
        }
    }

    pub fn get(&self, x: u32, y: u32) -> u32 {
        self.pixels[(y * self.width + x) as usize]
    }

    /// `rect` within `clip` and the picture.
    fn clipped(&self, rect: PxRect, clip: PxRect) -> PxRect {
        rect.intersect(clip).intersect(self.bounds())
    }

    pub fn fill(&mut self, rect: PxRect, color: u32, clip: PxRect) {
        let rect = self.clipped(rect, clip);
        if rect.is_empty() {
            return;
        }
        let width = self.width as usize;
        for y in rect.y as usize..rect.bottom() as usize {
            self.pixels[y * width + rect.x as usize..y * width + rect.right() as usize].fill(color);
        }
    }

    /// `color` at `alpha` over what is there.
    pub fn blend_fill(&mut self, rect: PxRect, color: u32, alpha: u8, clip: PxRect) {
        if alpha == 255 {
            return self.fill(rect, color, clip);
        }
        let rect = self.clipped(rect, clip);
        let width = self.width as usize;
        for y in rect.y as usize..rect.bottom() as usize {
            for pixel in &mut self.pixels[y * width + rect.x as usize..y * width + rect.right() as usize] {
                *pixel = mix(*pixel, color, alpha);
            }
        }
    }

    /// A 1 px (`thickness`) outline just inside `rect`.
    pub fn outline(&mut self, rect: PxRect, thickness: u32, color: u32, clip: PxRect) {
        let t = thickness.min(rect.w).min(rect.h);
        self.fill(PxRect::new(rect.x, rect.y, rect.w, t), color, clip);
        self.fill(PxRect::new(rect.x, rect.bottom() - t as i32, rect.w, t), color, clip);
        self.fill(PxRect::new(rect.x, rect.y, t, rect.h), color, clip);
        self.fill(PxRect::new(rect.right() - t as i32, rect.y, t, rect.h), color, clip);
    }

    /// An 8-bit coverage mask `w` x `h` with its top-left at `x`, `y`, in
    /// `color`.
    pub fn mask(&mut self, x: i32, y: i32, w: u32, h: u32, coverage: &[u8], color: u32, clip: PxRect) {
        let area = self.clipped(PxRect::new(x, y, w, h), clip);
        if area.is_empty() {
            return;
        }
        let width = self.width as usize;
        for row in area.y..area.bottom() {
            let source = ((row - y) as u32 * w) as usize;
            for col in area.x..area.right() {
                let alpha = coverage[source + (col - x) as usize];
                if alpha == 0 {
                    continue;
                }
                let at = row as usize * width + col as usize;
                self.pixels[at] = if alpha == 255 { color } else { mix(self.pixels[at], color, alpha) };
            }
        }
    }

    /// Straight RGBA rows (`stride` pixels apart) with their top-left at
    /// `x`, `y`; alpha is not read (a window's picture is opaque).
    pub fn rgba(&mut self, x: i32, y: i32, w: u32, h: u32, stride: u32, rgba: &[u8], clip: PxRect) {
        let area = self.clipped(PxRect::new(x, y, w, h), clip);
        if area.is_empty() {
            return;
        }
        let width = self.width as usize;
        for row in area.y..area.bottom() {
            let source = (((row - y) as u32 * stride) as usize + (area.x - x) as usize) * 4;
            let Some(bytes) = rgba.get(source..source + area.w as usize * 4) else { return };
            let start = row as usize * width + area.x as usize;
            for (pixel, rgba) in self.pixels[start..start + area.w as usize].iter_mut().zip(bytes.chunks_exact(4)) {
                *pixel = 0xFF00_0000 | u32::from(rgba[0]) << 16 | u32::from(rgba[1]) << 8 | u32::from(rgba[2]);
            }
        }
    }

    /// Straight RGBA (`w` x `h`, its own stride) blended at `x`, `y`.
    pub fn blend_rgba(&mut self, x: i32, y: i32, w: u32, h: u32, rgba: &[u8], clip: PxRect) {
        let area = self.clipped(PxRect::new(x, y, w, h), clip);
        let width = self.width as usize;
        for row in area.y..area.bottom() {
            for col in area.x..area.right() {
                let at = (((row - y) as u32 * w + (col - x) as u32) * 4) as usize;
                let Some(pixel) = rgba.get(at..at + 4) else { return };
                if pixel[3] == 0 {
                    continue;
                }
                let color = 0xFF00_0000 | u32::from(pixel[0]) << 16 | u32::from(pixel[1]) << 8 | u32::from(pixel[2]);
                let index = row as usize * width + col as usize;
                self.pixels[index] = mix(self.pixels[index], color, pixel[3]);
            }
        }
    }

    /// `rect`'s rows as bytes, for a present.
    pub fn row_bytes(&self, y: u32, x: u32, w: u32) -> &[u8] {
        let start = (y * self.width + x) as usize;
        let words = &self.pixels[start..start + w as usize];
        // SAFETY: u32 has no padding and any byte pattern is a valid u8.
        unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), words.len() * 4) }
    }
}
