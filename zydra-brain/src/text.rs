// SPDX-License-Identifier: AGPL-3.0-only
//! Text on the picture: glyphs from the desktop's font, kept once per size,
//! drawn over the RGB rows with a soft dark edge so labels read over glows.

use std::collections::HashMap;

use fontdue::{Font, FontSettings, Metrics};

use crate::render::Canvas;

pub struct Glyph {
    metrics: Metrics,
    coverage: Vec<u8>,
}

pub struct Text {
    font: Font,
    glyphs: HashMap<(char, u32), Glyph>,
}

impl Text {
    pub fn new(bytes: &[u8]) -> Result<Self, String> {
        let font = Font::from_bytes(bytes, FontSettings { load_substitutions: false, ..FontSettings::default() }).map_err(|error| format!("the font doesn't load: {error}"))?;
        Ok(Self { font, glyphs: HashMap::new() })
    }

    fn glyph(&mut self, char: char, px: u32) -> &Glyph {
        self.glyphs.entry((char, px)).or_insert_with(|| {
            let (metrics, coverage) = self.font.rasterize(char, px as f32);
            Glyph { metrics, coverage }
        })
    }

    /// The width of `text` at `px`.
    pub fn width(&mut self, text: &str, px: u32) -> i32 {
        text.chars().map(|char| self.glyph(char, px).metrics.advance_width).sum::<f32>().round() as i32
    }

    /// `text` cut to `width` pixels, with an ellipsis when cut.
    pub fn fit(&mut self, text: &str, px: u32, width: i32) -> String {
        if self.width(text, px) <= width {
            return text.to_owned();
        }
        let ellipsis = self.width("\u{2026}", px);
        let mut out = String::new();
        let mut used = 0.0;
        for char in text.chars() {
            let advance = self.glyph(char, px).metrics.advance_width;
            if (used + advance).round() as i32 + ellipsis > width {
                break;
            }
            used += advance;
            out.push(char);
        }
        out.truncate(out.trim_end().len());
        out + "\u{2026}"
    }

    /// Draws `text` with its baseline at `y`, starting at `x`, in `color`
    /// at `opacity`; `halo` draws a dark edge round it first. Returns the
    /// x after it.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, canvas: &mut Canvas, x: i32, y: i32, text: &str, px: u32, color: [u8; 3], opacity: f32, halo: Option<[u8; 3]>) -> i32 {
        if let Some(halo) = halo {
            for (dx, dy, strength) in [(-1, 0, 0.55), (1, 0, 0.55), (0, -1, 0.55), (0, 1, 0.55), (-1, -1, 0.3), (1, 1, 0.3), (-1, 1, 0.3), (1, -1, 0.3), (0, 2, 0.25)] {
                self.run(canvas, x + dx, y + dy, text, px, halo, opacity * strength);
            }
        }
        self.run(canvas, x, y, text, px, color, opacity)
    }

    fn run(&mut self, canvas: &mut Canvas, x: i32, y: i32, text: &str, px: u32, color: [u8; 3], opacity: f32) -> i32 {
        let mut pen = x as f32;
        let alpha = (opacity.clamp(0.0, 1.0) * 256.0) as u32;
        for char in text.chars() {
            let glyph = self.glyph(char, px);
            let m = glyph.metrics;
            let left = pen.round() as i32 + m.xmin;
            let top = y - m.height as i32 - m.ymin;
            for row in 0..m.height {
                let py = top + row as i32;
                if py < 0 || py >= canvas.height as i32 {
                    continue;
                }
                for column in 0..m.width {
                    let px = left + column as i32;
                    if px < 0 || px >= canvas.width as i32 {
                        continue;
                    }
                    let a = u32::from(glyph.coverage[row * m.width + column]) * alpha >> 8;
                    if a == 0 {
                        continue;
                    }
                    let at = (py as usize * canvas.width + px as usize) * 3;
                    for (channel, value) in canvas.rgb[at..at + 3].iter_mut().zip(color) {
                        *channel = ((u32::from(*channel) * (255 - a) + u32::from(value) * a) / 255) as u8;
                    }
                }
            }
            pen += m.advance_width;
        }
        pen.round() as i32
    }
}
