// SPDX-License-Identifier: AGPL-3.0-only
//! The colours drawing takes from the desktop's theme, and the terminal
//! palette for indexed cell colours.
use crate::frame::CellColor;

/// The resolved colours of a theme. The desktop's `Theme` provides them;
/// the web player has a [`Colors`].
pub trait ThemeColors {
    fn foreground(&self) -> [u8; 3];
    fn canvas(&self) -> [u8; 3];
    fn chrome(&self) -> [u8; 4];
    /// The interface accent.
    fn ui_accent(&self) -> [u8; 3];
    fn warning(&self) -> [u8; 3];
    fn danger(&self) -> [u8; 3];
    /// A window's accent slot `slot`; slots past the last wrap to slot 0.
    fn accent_color(&self, slot: u8) -> [u8; 3];
    /// Indexed terminal colour `index`: xterm's palette unless the theme
    /// has the terminal's own.
    fn indexed(&self, index: u8) -> [u8; 3] {
        indexed_color(index)
    }
}

/// A theme's colours as plain values, with the terminal's 16 base colours.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Colors {
    pub foreground: [u8; 3],
    pub canvas: [u8; 3],
    pub chrome: [u8; 4],
    pub ui_accent: [u8; 3],
    pub warning: [u8; 3],
    pub danger: [u8; 3],
    pub accents: [[u8; 3]; 7],
    pub palette: [[u8; 3]; 16],
}

impl Colors {
    /// The desktop's default theme as a terminal that reports no colours of
    /// its own shows it (`themes/default.toml`, every role at its fallback),
    /// with xterm's palette. The web player draws recordings in it unless
    /// the page sets the recording terminal's colours; the backend checks
    /// it against the theme.
    pub const DEFAULT: Self = Self {
        foreground: [255, 255, 255],
        canvas: [0, 0, 0],
        chrome: [255, 255, 255, 255],
        ui_accent: [255, 255, 255],
        warning: [255, 255, 255],
        danger: [200, 98, 92],
        accents: [[189, 147, 249], [255, 121, 198], [255, 85, 85], [255, 184, 108], [241, 250, 140], [139, 233, 253], [139, 233, 253]],
        palette: XTERM_BASE,
    };

    /// The desktop's default theme as a terminal that reports `foreground`,
    /// `background` and every palette colour shows it: each role bound to a
    /// client colour in `themes/default.toml` takes that colour.
    pub fn from_terminal(foreground: [u8; 3], background: [u8; 3], palette: [[u8; 3]; 16]) -> Self {
        let [r, g, b] = palette[8];
        let p = |index: usize| palette[index];
        Self {
            foreground,
            canvas: background,
            chrome: [r, g, b, 255],
            ui_accent: p(4),
            warning: p(3),
            danger: Self::DEFAULT.danger,
            accents: [p(1), p(5), p(3), p(4), p(5), p(6), p(7)],
            palette,
        }
    }
}

impl ThemeColors for Colors {
    fn foreground(&self) -> [u8; 3] {
        self.foreground
    }
    fn canvas(&self) -> [u8; 3] {
        self.canvas
    }
    fn chrome(&self) -> [u8; 4] {
        self.chrome
    }
    fn ui_accent(&self) -> [u8; 3] {
        self.ui_accent
    }
    fn warning(&self) -> [u8; 3] {
        self.warning
    }
    fn danger(&self) -> [u8; 3] {
        self.danger
    }
    fn accent_color(&self, slot: u8) -> [u8; 3] {
        self.accents.get(usize::from(slot)).copied().unwrap_or(self.accents[0])
    }
    fn indexed(&self, index: u8) -> [u8; 3] {
        self.palette.get(usize::from(index)).copied().unwrap_or_else(|| indexed_color(index))
    }
}

/// xterm's 16 base colours.
const XTERM_BASE: [[u8; 3]; 16] = [
    [0, 0, 0],
    [205, 0, 0],
    [0, 205, 0],
    [205, 205, 0],
    [0, 0, 238],
    [205, 0, 205],
    [0, 205, 205],
    [229, 229, 229],
    [127, 127, 127],
    [255, 0, 0],
    [0, 255, 0],
    [255, 255, 0],
    [92, 92, 255],
    [255, 0, 255],
    [0, 255, 255],
    [255, 255, 255],
];

/// xterm's default 256-color palette.
pub fn indexed_color(index: u8) -> [u8; 3] {
    match index {
        0..=15 => XTERM_BASE[usize::from(index)],
        16..=231 => {
            let cube = index - 16;
            let level = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
            [level(cube / 36), level(cube / 6 % 6), level(cube % 6)]
        }
        _ => [8 + (index - 232) * 10; 3],
    }
}

/// Accent slots are interface colours, not the ANSI palette: indexed cell
/// colours other than black and bright black use the theme's palette.
pub fn terminal_cell_color(color: CellColor, default: [u8; 3], theme: &impl ThemeColors) -> [u8; 3] {
    match color {
        CellColor::Default => default,
        CellColor::Rgb(color) => color,
        CellColor::Indexed(0) => theme.canvas(),
        CellColor::Indexed(8) => theme.chrome()[..3].try_into().unwrap(),
        CellColor::Indexed(index) => theme.indexed(index),
    }
}

/// WCAG AA for body text: 4.5:1.
pub const LEGIBLE: f32 = 4.5;

/// `amount` of `top` over `base`, per sRGB channel.
pub fn mix(base: [u8; 3], top: [u8; 3], amount: f32) -> [u8; 3] {
    std::array::from_fn(|channel| {
        let (base, top) = (f32::from(base[channel]), f32::from(top[channel]));
        (base + (top - base) * amount).round() as u8
    })
}

/// WCAG 2 relative luminance.
pub fn luminance(colour: [u8; 3]) -> f32 {
    let [r, g, b] = colour.map(|channel| {
        let channel = f32::from(channel) / 255.0;
        if channel <= 0.040_45 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// WCAG 2 contrast ratio.
pub fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `colour` mixed toward `toward` in tenths until it reads on `bg` (4.5:1),
/// or `toward` itself when no mix does.
pub fn legible(colour: [u8; 3], toward: [u8; 3], bg: [u8; 3]) -> [u8; 3] {
    (0..=10)
        .map(|step| mix(colour, toward, step as f32 / 10.0))
        .find(|&text| contrast(text, bg) >= LEGIBLE)
        .unwrap_or(toward)
}

/// `text` as it reads on `fill`: itself when it does (4.5:1), else mixed
/// toward black or white, whichever reads better on the fill. One of them
/// always reaches 4.58:1, so the mix always reads.
pub fn text_on(fill: [u8; 3], text: [u8; 3]) -> [u8; 3] {
    let (white, black) = ([255; 3], [0; 3]);
    let toward = if contrast(white, fill) >= contrast(black, fill) { white } else { black };
    legible(text, toward, fill)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default theme draws every indexed colour in xterm's palette; a
    /// terminal's own palette replaces only the 16 base colours.
    #[test]
    fn the_default_palette_is_xterms_and_a_terminals_replaces_the_base_colours() {
        let own = Colors::from_terminal([1; 3], [2; 3], std::array::from_fn(|index| [index as u8, 7, 9]));
        for index in 0..=255 {
            assert_eq!(Colors::DEFAULT.indexed(index), indexed_color(index), "default {index}");
            let expected = if index < 16 { [index, 7, 9] } else { indexed_color(index) };
            assert_eq!(own.indexed(index), expected, "own {index}");
        }
        assert_eq!(terminal_cell_color(CellColor::Indexed(1), [0; 3], &own), [1, 7, 9]);
        assert_eq!(terminal_cell_color(CellColor::Indexed(0), [0; 3], &own), [2; 3], "black is the canvas");
    }
}
