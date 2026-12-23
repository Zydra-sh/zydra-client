// SPDX-License-Identifier: AGPL-3.0-only
//! Colour roles derived from the desktop's palette the way the bar does
//! it: the panel's glass over the canvas, the accent's segment tint, text
//! kept at 4.5:1 on its ground. Light is not a second palette; it falls
//! out of a light canvas. Nothing here is a fixed colour but the danger
//! and the soft green the bar already uses.

use zydra_desktop_paint::cells::over;
use zydra_desktop_paint::palette::{self, ThemeColors, legible, mix};
use zydra_desktop_paint::status::{panel_base, panel_hairline};

use crate::surface::Rgb;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub dark: bool,
    pub canvas: Rgb,
    /// The panel's ground (`panel_base`).
    pub base: Rgb,
    /// A block raised off the panel: a message, a card, the composer.
    pub raised: Rgb,
    /// Raised further: a selected row, a control's face.
    pub lifted: Rgb,
    /// Sunk into the panel: code and output.
    pub sunken: Rgb,
    pub text: Rgb,
    pub muted: Rgb,
    pub faint: Rgb,
    pub hairline: Rgb,
    /// The accent as text.
    pub accent: Rgb,
    /// The bar's segment: the accent at 56/255 over the base, and its text.
    pub segment: Rgb,
    pub segment_text: Rgb,
    /// The accent as a fill (a primary button), and text on it.
    pub accent_fill: Rgb,
    pub on_accent: Rgb,
    pub danger: Rgb,
    pub warning: Rgb,
    pub ok: Rgb,
    pub add_bg: Rgb,
    pub del_bg: Rgb,
    pub add_word: Rgb,
    pub del_word: Rgb,
    pub add_fg: Rgb,
    pub del_fg: Rgb,
    pub keyword: Rgb,
    pub string: Rgb,
    pub number: Rgb,
    pub kind: Rgb,
    pub func: Rgb,
    pub comment: Rgb,
}

const SOFT_GREEN: Rgb = [120, 200, 130];

impl Theme {
    pub fn new(theme: &impl ThemeColors) -> Self {
        let canvas = theme.canvas();
        let dark = palette::luminance(canvas) < 0.4;
        let toward: Rgb = if dark { [255; 3] } else { [0; 3] };
        let base = panel_base(canvas);
        let ink = theme.foreground();
        let raised = mix(base, ink, 0.07);
        let lifted = mix(base, ink, 0.13);
        let sunken = if dark { mix(base, canvas, 0.55) } else { mix(base, ink, 0.035) };
        let green = theme.indexed(2);
        let red = theme.indexed(1);
        let add_word = mix(sunken, green, if dark { 0.34 } else { 0.26 });
        let del_word = mix(sunken, red, if dark { 0.34 } else { 0.20 });
        // The terminal's own foreground, pushed to 4.5:1 on every ground
        // text sits on (a low-contrast palette such as Solarized's).
        let fg = [raised, lifted, add_word, del_word].iter().fold(ink, |fg, ground| legible(fg, toward, *ground));
        let [r, g, b] = fg;
        let muted = legible(over([r, g, b, 150], base), toward, raised);
        let faint = mix(base, fg, 0.32);
        let hairline = over(panel_hairline(canvas), base);
        let ui = theme.ui_accent();
        let accent = legible(ui, toward, raised);
        let segment = over([ui[0], ui[1], ui[2], 56], base);
        let segment_text = palette::text_on(segment, accent);
        let on_accent = palette::text_on(ui, fg);
        let soft = |c: Rgb| mix(c, fg, 0.18);
        let on_code = |c: Rgb| legible(soft(c), toward, sunken);
        Self {
            dark,
            canvas,
            base,
            raised,
            lifted,
            sunken,
            text: fg,
            muted,
            faint,
            hairline,
            accent,
            segment,
            segment_text,
            accent_fill: ui,
            on_accent,
            danger: legible(theme.danger(), toward, raised),
            warning: legible(theme.indexed(3), toward, raised),
            ok: legible(if dark { SOFT_GREEN } else { [40, 140, 60] }, toward, raised),
            add_bg: mix(sunken, green, if dark { 0.16 } else { 0.12 }),
            del_bg: mix(sunken, red, if dark { 0.16 } else { 0.09 }),
            add_word,
            del_word,
            add_fg: legible(soft(green), toward, mix(sunken, green, 0.16)),
            del_fg: legible(soft(red), toward, mix(sunken, red, 0.16)),
            keyword: on_code(theme.indexed(5)),
            string: on_code(green),
            number: on_code(theme.indexed(3)),
            kind: on_code(theme.indexed(6)),
            func: on_code(theme.indexed(12)),
            comment: legible(mix(sunken, fg, 0.45), toward, sunken),
        }
    }

    /// Every text role on the ground it is drawn on, by name.
    pub fn text_pairs(&self) -> Vec<(&'static str, Rgb, Rgb)> {
        vec![
            ("text on base", self.text, self.base),
            ("text on raised", self.text, self.raised),
            ("muted on base", self.muted, self.base),
            ("muted on raised", self.muted, self.raised),
            ("accent on raised", self.accent, self.raised),
            ("segment text", self.segment_text, self.segment),
            ("on accent", self.on_accent, self.accent_fill),
            ("danger on raised", self.danger, self.raised),
            ("ok on raised", self.ok, self.raised),
            ("keyword", self.keyword, self.sunken),
            ("string", self.string, self.sunken),
            ("number", self.number, self.sunken),
            ("kind", self.kind, self.sunken),
            ("func", self.func, self.sunken),
            ("comment", self.comment, self.sunken),
            ("added", self.add_fg, self.add_bg),
            ("removed", self.del_fg, self.del_bg),
            ("text on added word", self.text, self.add_word),
            ("text on removed word", self.text, self.del_word),
        ]
    }
}

/// Kitty's default palette, what the owner's dark Kitty reports.
pub const KITTY: [[u8; 3]; 16] = [
    [0x00, 0x00, 0x00],
    [0xcc, 0x04, 0x03],
    [0x19, 0xcb, 0x00],
    [0xce, 0xcb, 0x00],
    [0x0d, 0x73, 0xcc],
    [0xcb, 0x1e, 0xd1],
    [0x0d, 0xcd, 0xcd],
    [0xdd, 0xdd, 0xdd],
    [0x76, 0x76, 0x76],
    [0xf2, 0x20, 0x1f],
    [0x23, 0xfd, 0x00],
    [0xff, 0xfd, 0x00],
    [0x1a, 0x8f, 0xff],
    [0xfd, 0x28, 0xff],
    [0x14, 0xff, 0xff],
    [0xff, 0xff, 0xff],
];

/// The owner's Kitty: dark is Kitty's defaults, light the light shots'
/// `kitty-light.conf`.
pub fn kitty(dark: bool) -> palette::Colors {
    if dark { palette::Colors::from_terminal([0xdd; 3], [0; 3], KITTY) } else { palette::Colors::from_terminal([0x2b; 3], [0xf4, 0xf1, 0xea], KITTY) }
}
