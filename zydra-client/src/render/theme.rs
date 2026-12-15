// SPDX-License-Identifier: AGPL-3.0-only
//! The theme as the renderer draws with it: the scene's colours resolved
//! to RGB (indexed 0 to 15 the theme's, 16 to 255 the xterm cube and grey
//! ramp), and the client's own shades for chrome made from them, so chrome
//! follows a light or a dark theme alike.

use zydra_proto::scene::{Theme, Tone};
use zydra_proto::{Color, Rgba};

use crate::frame::Rgb;

/// The colours one frame draws with.
#[derive(Clone, Debug)]
pub struct Colors {
    pub foreground: Rgb,
    pub background: Rgb,
    pub selection: Rgb,
    palette: [Rgb; 16],
    accents: Vec<Rgb>,
}

impl Colors {
    pub fn new(theme: &Theme) -> Self {
        Self {
            foreground: rgb(theme.foreground),
            background: rgb(theme.background),
            selection: rgb(theme.selection),
            palette: theme.palette.map(rgb),
            accents: theme.accents.iter().copied().map(rgb).collect(),
        }
    }

    /// A run colour; `Default` is `default`.
    pub fn resolve(&self, color: Color, default: Rgb) -> Rgb {
        match color {
            Color::Default => default,
            Color::Indexed(index) if index < 16 => self.palette[usize::from(index)],
            Color::Indexed(index) => xterm(index),
            Color::Rgb(color) => rgb(color),
        }
    }

    /// Workspace accent `index`, wrapping; the theme's blue (palette 4)
    /// when the theme has none.
    pub fn accent(&self, index: u8) -> Rgb {
        if self.accents.is_empty() {
            return self.palette[4];
        }
        self.accents[usize::from(index) % self.accents.len()]
    }

    /// Text that says less: halfway to the background.
    pub fn muted(&self) -> Rgb {
        mix(self.foreground, self.background, 1, 2)
    }

    /// A surface just off the background (bars, title bars, the dock).
    pub fn surface(&self) -> Rgb {
        mix(self.foreground, self.background, 1, 8)
    }

    /// A surface a step further off (a hovered item).
    pub fn raised(&self) -> Rgb {
        mix(self.foreground, self.background, 1, 4)
    }

    /// The wallpaper behind Cosmoja's windows when none is drawn: the
    /// background tinted with the first accent.
    pub fn wallpaper(&self) -> Rgb {
        mix(self.accent(0), self.background, 1, 6)
    }

    /// A highlight's colour by tone. The accent tone is the interface
    /// accent, which the desktop sends as the selection colour (the
    /// guest's `ui_accent`: the terminal's blue), not a window's accent.
    pub fn tone(&self, tone: Tone) -> Rgb {
        match tone {
            Tone::ACCENT => self.selection,
            Tone::DANGER => self.palette[1],
            _ => self.raised(),
        }
    }

    /// The text colour readable on `background`: the theme's foreground
    /// or background, whichever is further.
    pub fn on(&self, background: Rgb) -> Rgb {
        if distance(self.foreground, background) >= distance(self.background, background) { self.foreground } else { self.background }
    }
}

/// `color` with straight alpha over `under`.
pub fn over(color: Rgba, under: Rgb) -> Rgb {
    let [r, g, b, alpha] = color;
    let blend = |top: u8, bottom: u8| ((u32::from(top) * u32::from(alpha) + u32::from(bottom) * (255 - u32::from(alpha)) + 127) / 255) as u8;
    Rgb { r: blend(r, under.r), g: blend(g, under.g), b: blend(b, under.b) }
}

/// `part` of `whole` of the way from `to` to `from`: `mix(a, b, 1, 4)` is
/// a quarter `a`, three quarters `b`.
pub fn mix(from: Rgb, to: Rgb, part: u32, whole: u32) -> Rgb {
    let blend = |a: u8, b: u8| ((u32::from(a) * part + u32::from(b) * (whole - part) + whole / 2) / whole) as u8;
    Rgb { r: blend(from.r, to.r), g: blend(from.g, to.g), b: blend(from.b, to.b) }
}

fn distance(a: Rgb, b: Rgb) -> u32 {
    let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).unsigned_abs();
    d(a.r, b.r) * 3 + d(a.g, b.g) * 6 + d(a.b, b.b)
}

pub fn rgb([r, g, b]: zydra_proto::Rgb) -> Rgb {
    Rgb { r, g, b }
}

/// The xterm colour `index`, 16 to 255.
pub fn xterm(index: u8) -> Rgb {
    const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    if index >= 232 {
        let grey = 8 + 10 * (index - 232);
        return Rgb { r: grey, g: grey, b: grey };
    }
    let cube = index.saturating_sub(16);
    Rgb { r: LEVELS[usize::from(cube / 36)], g: LEVELS[usize::from(cube / 6 % 6)], b: LEVELS[usize::from(cube % 6)] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xterm_colours() {
        assert_eq!(xterm(16), Rgb { r: 0, g: 0, b: 0 });
        assert_eq!(xterm(231), Rgb { r: 255, g: 255, b: 255 });
        assert_eq!(xterm(232), Rgb { r: 8, g: 8, b: 8 });
        assert_eq!(xterm(255), Rgb { r: 238, g: 238, b: 238 });
    }

    #[test]
    fn colours_resolve_through_the_theme() {
        let mut palette = [[0; 3]; 16];
        palette[1] = [200, 0, 0];
        let colors = Colors::new(&Theme { foreground: [220, 220, 220], background: [10, 10, 10], palette, ..Theme::default() });
        assert_eq!(colors.resolve(Color::Indexed(1), colors.foreground), Rgb { r: 200, g: 0, b: 0 });
        assert_eq!(colors.resolve(Color::Indexed(196), colors.foreground), Rgb { r: 255, g: 0, b: 0 });
        assert_eq!(colors.resolve(Color::Default, colors.background), Rgb { r: 10, g: 10, b: 10 });
        assert_eq!(colors.on(Rgb { r: 250, g: 250, b: 250 }), colors.background);
        assert_eq!(colors.on(Rgb { r: 0, g: 0, b: 30 }), colors.foreground);
        assert_eq!(over([255, 255, 255, 0], colors.background), colors.background);
        assert_eq!(over([255, 255, 255, 255], colors.background), Rgb { r: 255, g: 255, b: 255 });
    }
}
