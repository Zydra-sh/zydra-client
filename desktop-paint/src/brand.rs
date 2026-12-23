// SPDX-License-Identifier: AGPL-3.0-only
//! Zydra's own colours: the press kit's palette (`brand/README.md`), the
//! site's `--pal-*` tokens in `frontend/src/site-tokens.css`. ZPKM's local
//! desktop in a terminal and the native window both draw their chrome in
//! these and report [`Brand::terminal`] to their programs, so the two look
//! like one product: a roast-brown ground, coffee faces, cream ink and the
//! purple accent. Change a value here and in the tokens together; nothing
//! else holds these hexes.
//!
//! Chrome takes no blue and no green (owner, 2026-12-21), window accents
//! included; the terminal palette keeps the tokens' muted olive and sage for
//! programs' own colours.

use crate::palette::{self, Colors};

pub type Rgb = [u8; 3];

/// One scheme of the palette, ground to accents, with the terminal colours
/// that go with it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Brand {
    pub dark: bool,
    /// The ground: the window's paper, the desktop's canvas, the top bar.
    pub paper: Rgb,
    /// One step off the paper: tab strips.
    pub strip: Rgb,
    /// Two steps: a pane's own ground round its content, a shown tab.
    pub raised: Rgb,
    /// Three steps: docks and cards.
    pub dock: Rgb,
    /// Foam (`--pal-foam`): quiet fills, hovered and selected rows.
    pub foam: Rgb,
    /// The 1 px line between panes.
    pub hairline: Rgb,
    pub ink: Rgb,
    /// Secondary text: 4.5:1 on `raised`.
    pub muted: Rgb,
    /// The accent as text: active tab, focus, links (`--pal-purple`).
    pub purple: Rgb,
    /// The accent as a fill (`--pal-purple-fill`), its hover and press.
    pub purple_fill: Rgb,
    pub purple_lit: Rgb,
    pub purple_pressed: Rgb,
    /// Crema (`--pal-crema`): the powerline segment, prompts.
    pub crema: Rgb,
    /// Roast (`--pal-roast-*`): the powerline's blocks.
    pub roast: Rgb,
    /// Highlights (`--pal-aura-orange`).
    pub orange: Rgb,
    /// The mark's tip (`--pal-logo-tip`).
    pub tip: Rgb,
    pub danger: Rgb,
    /// Window accents (title tags, a window's dot), brand colours only.
    pub accents: [Rgb; 7],
    /// The brand's terminal (`--pal-term-<scheme>-*`): what programs are
    /// told and what their default cells draw in.
    pub terminal: Terminal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Terminal {
    pub foreground: Rgb,
    pub background: Rgb,
    pub palette: [Rgb; 16],
}

const fn hex(value: u32) -> Rgb {
    [(value >> 16) as u8, (value >> 8) as u8, value as u8]
}

const fn hexes<const N: usize>(values: [u32; N]) -> [Rgb; N] {
    let mut out = [[0; 3]; N];
    let mut i = 0;
    while i < N {
        out[i] = hex(values[i]);
        i += 1;
    }
    out
}

/// The dark scheme: the site's dark values and the home page's coffee
/// terminal (cream on the roast-brown paper).
pub const DARK: Brand = Brand {
    dark: true,
    paper: hex(0x1a1310),
    strip: hex(0x1e1612),
    raised: hex(0x221a15),
    dock: hex(0x2a201a),
    foam: hex(0x3d2c20),
    hairline: hex(0x3a2b20),
    ink: hex(0xecdbc4),
    muted: hex(0x9c8a76),
    purple: hex(0xa9a1e1),
    purple_fill: hex(0xa9a1e1),
    purple_lit: hex(0xc0b9e9),
    purple_pressed: hex(0x8e83d8),
    crema: hex(0xb0793f),
    roast: hex(0x6d4423),
    orange: hex(0xe08a3c),
    tip: hex(0x7b3f98),
    danger: hex(0xf0958a),
    accents: hexes([0xa9a1e1, 0xb0793f, 0xe08a3c, 0xd6a2c8, 0xe8806f, 0xc0b9e9, 0xd9b996]),
    terminal: Terminal {
        foreground: hex(0xecdbc4),
        background: hex(0x1a1310),
        palette: hexes([
            0x3d2c20, 0xe8806f, 0xb5b55e, 0xe3b968, 0xa9a1e1, 0xd6a2c8, 0x8ab8a8, 0xd9b996, 0x8a7262, 0xf29a7c, 0xc8c87e, 0xf0cf8a, 0xc0b9e9,
            0xeaa6d6, 0xa6cfc1, 0xecdbc4,
        ]),
    },
};

/// The light scheme: the site's light values, its steps going darker.
pub const LIGHT: Brand = Brand {
    dark: false,
    paper: hex(0xf4ebdd),
    strip: hex(0xefe5d6),
    raised: hex(0xebe0cf),
    dock: hex(0xe6d9c6),
    foam: hex(0xe2cdad),
    hairline: hex(0xd6c4a8),
    ink: hex(0x3b2a1d),
    muted: hex(0x6b5644),
    purple: hex(0x392c8c),
    purple_fill: hex(0xa9a1e1),
    purple_lit: hex(0xc0b9e9),
    purple_pressed: hex(0x9c92dd),
    crema: hex(0x83582d),
    roast: hex(0x5c3a1c),
    orange: hex(0xa9581a),
    tip: hex(0x7b3f98),
    danger: hex(0xa3271f),
    accents: hexes([0x392c8c, 0x83582d, 0xa9581a, 0x8d4479, 0xa3271f, 0x4b3fa8, 0x76604c]),
    terminal: Terminal {
        foreground: hex(0x3b2a1d),
        background: hex(0xf4ebdd),
        palette: hexes([
            0x3b2a1d, 0xa3271f, 0x5c6b12, 0x7d5400, 0x392c8c, 0x8d4479, 0x2f6b5e, 0xe2cdad, 0x76604c, 0x9a3412, 0x4a5c0c, 0x6e5200, 0x4b3fa8,
            0x7f2a68, 0x245e52, 0xfdf8f0,
        ]),
    },
};

impl Brand {
    /// The scheme for a ground: dark unless `background` is light, so a
    /// light terminal gets the light scheme.
    pub fn for_background(background: Rgb) -> &'static Brand {
        if palette::luminance(background) < 0.4 { &DARK } else { &LIGHT }
    }

    /// The desktop's theme in the brand's colours with `terminal` (the
    /// brand's own, or with a user's `[theme]` over it) as the terminal:
    /// its foreground, ground and palette (warning is its yellow, as
    /// `Colors::from_terminal` takes it, so a client rebuilding the theme
    /// from the wire gets the same), the brand's accent, danger and window
    /// accents. The chrome derives from these
    /// (`zydra_ui::theme::Theme::new`, the status bar's `FooterColors`).
    pub fn colors(&self, terminal: &Terminal) -> Colors {
        let [r, g, b] = self.terminal.palette[8];
        Colors {
            foreground: terminal.foreground,
            canvas: terminal.background,
            chrome: [r, g, b, 255],
            ui_accent: self.purple_fill_or_text(),
            warning: terminal.palette[3],
            danger: self.danger,
            accents: self.accents,
            palette: terminal.palette,
        }
    }

    /// The accent the chrome tints and fills with: the purple that reads
    /// on this scheme's paper (the fill is too pale on light paper).
    fn purple_fill_or_text(&self) -> Rgb {
        if self.dark { self.purple_fill } else { self.purple }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::{LEGIBLE, ThemeColors, contrast};

    /// Every text colour reads (4.5:1) on every ground it sits on, in both
    /// schemes.
    #[test]
    fn the_brands_text_reads_on_its_grounds() {
        for brand in [DARK, LIGHT] {
            for ground in [brand.paper, brand.strip, brand.raised, brand.dock] {
                for (name, text) in [("ink", brand.ink), ("muted", brand.muted), ("purple", brand.purple), ("danger", brand.danger)] {
                    let ratio = contrast(text, ground);
                    assert!(ratio >= LEGIBLE, "{} {name} {text:?} on {ground:?}: {ratio:.2}", if brand.dark { "dark" } else { "light" });
                }
            }
            assert!(contrast(brand.terminal.foreground, brand.terminal.background) >= 7.0);
        }
    }

    /// The press kit's values, as `brand/README.md` lists them.
    #[test]
    fn the_dark_scheme_is_the_press_kits() {
        assert_eq!(DARK.paper, [0x1a, 0x13, 0x10]);
        assert_eq!(DARK.ink, [0xec, 0xdb, 0xc4]);
        assert_eq!(DARK.purple, [0xa9, 0xa1, 0xe1]);
        assert_eq!(DARK.purple_lit, [0xc0, 0xb9, 0xe9]);
        assert_eq!(DARK.crema, [0xb0, 0x79, 0x3f]);
        assert_eq!(DARK.roast, [0x6d, 0x44, 0x23]);
        assert_eq!(DARK.foam, [0x3d, 0x2c, 0x20]);
        assert_eq!(DARK.orange, [0xe0, 0x8a, 0x3c]);
        assert_eq!(DARK.danger, [0xf0, 0x95, 0x8a]);
        assert_eq!(LIGHT.paper, [0xf4, 0xeb, 0xdd]);
        assert_eq!(LIGHT.ink, [0x3b, 0x2a, 0x1d]);
    }

    /// No blue and no green in the chrome: the accent and every window
    /// accent have a hue outside 75..=225 degrees (yellow-green through
    /// sky blue), or almost no saturation.
    #[test]
    fn the_chrome_has_no_blue_or_green() {
        fn hue(rgb: Rgb) -> Option<f32> {
            let [r, g, b] = rgb.map(|c| f32::from(c) / 255.0);
            let (max, min) = (r.max(g).max(b), r.min(g).min(b));
            if max - min < 0.08 {
                return None;
            }
            let d = max - min;
            let h = if max == r { ((g - b) / d).rem_euclid(6.0) } else if max == g { (b - r) / d + 2.0 } else { (r - g) / d + 4.0 };
            Some(h * 60.0)
        }
        for brand in [DARK, LIGHT] {
            let colors = brand.colors(&brand.terminal);
            let mut chrome = brand.accents.to_vec();
            chrome.extend([colors.ui_accent(), colors.warning(), colors.danger(), brand.crema, brand.roast, brand.orange]);
            for color in chrome {
                if let Some(h) = hue(color) {
                    assert!(!(75.0..=225.0).contains(&h), "{color:?} has hue {h}");
                }
            }
        }
    }

    /// The brand theme keeps a user's terminal colours where given and
    /// brings its own accent; the scheme follows the ground.
    #[test]
    fn the_brands_theme_takes_the_terminal_it_is_given() {
        let mut terminal = DARK.terminal;
        terminal.palette[1] = [1, 2, 3];
        let colors = DARK.colors(&terminal);
        assert_eq!(colors.canvas(), DARK.paper);
        assert_eq!(colors.foreground(), DARK.ink);
        assert_eq!(colors.indexed(1), [1, 2, 3]);
        assert_eq!(colors.ui_accent(), DARK.purple);
        assert_eq!(colors.accent_color(1), DARK.crema);
        assert_eq!(Brand::for_background([0; 3]), &DARK);
        assert_eq!(Brand::for_background([0xf4, 0xf1, 0xea]), &LIGHT);
    }
}
