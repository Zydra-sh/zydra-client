// SPDX-License-Identifier: AGPL-3.0-only
//! The native window's GUI widgets: proportional text for prose and labels
//! ([`text`], Source Sans 3), JetBrains Mono for code, diffs and commands,
//! laid out in device pixels with real padding, line heights and paragraph
//! spacing, and drawn as shapes: square fills, 1 px hairlines, elevation
//! steps, disclosure triangles, keycaps, focus rings, scrollbars, hover and
//! pressed states. Nothing here is a cell grid.
//!
//! Widgets build a [`List`]: draw ops, each with the box it must stay in,
//! and click targets. The painter replays the list into the frame (moved by
//! a scroll, clipped to its region); the tests read the same list.
//!
//! The names follow `zydra-ui`'s parts (`tab`, `button`, `keycap`, `tool`,
//! `diff_view`, `output`, `message`, `working`, `Composer`, `hints`,
//! `menu`), so a shared pixel backend can take them over.

pub mod chat;
pub mod chrome;
pub mod input;
pub mod text;
#[cfg(test)]
mod tests;

use std::sync::Arc;

use super::fb::{Fb, PxRect, mix};
use super::paint::Palette;
use text::{Request, Shaped, Style, Text};

/// The selection's tint and the caret, over any ground.
pub const SELECTION: u32 = super::paint::DARK.purple;
pub const CARET: u32 = super::paint::DARK.purple_lit;

/// Sizes at scale 1, in logical px; [`Sizes::at`] gives device px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sizes {
    pub s: f32,
    /// Prose.
    pub body: f32,
    /// Labels, tabs, menus, buttons.
    pub label: f32,
    /// Captions, meta, line numbers.
    pub caption: f32,
    /// Code, diffs, commands.
    pub code: f32,
}

impl Sizes {
    pub fn at(scale: f64) -> Self {
        let s = scale as f32;
        Self { s, body: 14.0 * s, label: 13.0 * s, caption: 12.0 * s, code: 12.5 * s }
    }

    /// `logical` px in device px, whole.
    pub fn px(&self, logical: f32) -> i32 {
        (logical * self.s).round() as i32
    }

    /// A hairline: 1 device px per whole scale step.
    pub fn hair(&self) -> u32 {
        self.s.floor().max(1.0) as u32
    }
}

/// What a click on a target does.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Action {
    /// The desktop's action id, as `CardAction` with the model's panel.
    Card(u32),
    /// The chat's composer: the keys go to the chat.
    Composer,
    /// The dock closes.
    CloseDock,
    /// A menu of the menu bar opens (its index).
    Menu(usize),
    /// A menu's entry (its index in the open menu).
    Entry(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Fill(PxRect, u32),
    /// A colour at an alpha over what is there.
    Tint(PxRect, u32, u8),
    /// A 1 px (`hair`) outline just inside the rect.
    Outline(PxRect, u32, u32),
    Text { x: i32, y: i32, shaped: Arc<Shaped> },
    /// A filled triangle in its rect pointing right (closed) or down (open).
    Triangle { rect: PxRect, down: bool, color: u32 },
    /// An antialiased disc or ring (width > 0) at a centre.
    Disc { cx: f32, cy: f32, r: f32, ring: f32, color: u32 },
    /// An antialiased stroke.
    Line { from: (f32, f32), to: (f32, f32), width: f32, color: u32 },
    /// A filled square turned 45 degrees (the logo's tip), half-diagonal `r`.
    Diamond { cx: f32, cy: f32, r: f32, color: u32 },
    /// Opaque RGBA at the rect's own size (a chat picture, scaled once).
    Image { rect: PxRect, rgba: Arc<[u8]> },
}

/// One op and the box it has to stay inside.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub op: Op,
    pub bounds: PxRect,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct List {
    pub items: Vec<Item>,
    pub hits: Vec<(PxRect, Action)>,
    /// The items whose text the pointer marks (prose, code, output), in
    /// reading order; labels, line numbers and buttons are not among them.
    pub words: Vec<usize>,
}

impl List {
    pub fn push(&mut self, op: Op, bounds: PxRect) {
        self.items.push(Item { op, bounds });
    }

    pub fn fill(&mut self, rect: PxRect, color: u32) {
        self.push(Op::Fill(rect, color), rect);
    }

    pub fn tint(&mut self, rect: PxRect, color: u32, alpha: u8) {
        self.push(Op::Tint(rect, color, alpha), rect);
    }

    pub fn outline(&mut self, rect: PxRect, hair: u32, color: u32) {
        self.push(Op::Outline(rect, hair, color), rect);
    }

    /// Text at `x`, `y` that must stay in `bounds`.
    pub fn text(&mut self, x: i32, y: i32, shaped: Arc<Shaped>, bounds: PxRect) {
        self.push(Op::Text { x, y, shaped }, bounds);
    }

    /// [`List::text`] the pointer can mark.
    pub fn words(&mut self, x: i32, y: i32, shaped: Arc<Shaped>, bounds: PxRect) {
        self.words.push(self.items.len());
        self.text(x, y, shaped, bounds);
    }

    pub fn hit(&mut self, rect: PxRect, action: Action) {
        self.hits.push((rect, action));
    }

    /// The last target under `x`, `y` (the topmost).
    pub fn hit_at(&self, x: i32, y: i32) -> Option<(PxRect, Action)> {
        self.hits.iter().rev().find(|(rect, _)| rect.contains(x, y)).copied()
    }

    /// Replays the list moved down by `dy`, inside `clip`.
    pub fn paint(&self, fb: &mut Fb, text: &mut Text, dy: i32, clip: PxRect) {
        let moved = |rect: PxRect| PxRect { y: rect.y + dy, ..rect };
        for item in &self.items {
            let clip = moved(item.bounds).intersect(clip);
            if clip.is_empty() {
                continue;
            }
            match &item.op {
                Op::Fill(rect, color) => fb.fill(moved(*rect), *color, clip),
                Op::Tint(rect, color, alpha) => fb.blend_fill(moved(*rect), *color, *alpha, clip),
                Op::Outline(rect, hair, color) => fb.outline(moved(*rect), *hair, *color, clip),
                Op::Text { x, y, shaped } => text.draw(fb, shaped, *x, y + dy, clip),
                Op::Triangle { rect, down, color } => triangle(fb, moved(*rect), *down, *color, clip),
                Op::Disc { cx, cy, r, ring, color } => disc(fb, *cx, cy + dy as f32, *r, *ring, *color, clip),
                Op::Line { from, to, width, color } => line(fb, (from.0, from.1 + dy as f32), (to.0, to.1 + dy as f32), *width, *color, clip),
                Op::Diamond { cx, cy, r, color } => diamond(fb, *cx, cy + dy as f32, *r, *color, clip),
                Op::Image { rect, rgba } => fb.rgba(rect.x, rect.y + dy, rect.w, rect.h, rect.w, rgba, clip),
            }
        }
    }
}

/// Coverage of a pixel by a shape given as a signed distance (negative
/// inside), antialiased over one pixel.
fn coverage(distance: f32) -> u8 {
    ((0.5 - distance).clamp(0.0, 1.0) * 255.0) as u8
}

fn plot(fb: &mut Fb, x: i32, y: i32, color: u32, alpha: u8, clip: PxRect) {
    if alpha > 0 {
        fb.blend_fill(PxRect::new(x, y, 1, 1), color, alpha, clip);
    }
}

/// A filled triangle: pointing right in `rect` or, `down`, pointing down.
pub fn triangle(fb: &mut Fb, rect: PxRect, down: bool, color: u32, clip: PxRect) {
    let (w, h) = (rect.w as f32, rect.h as f32);
    for py in 0..rect.h {
        for px in 0..rect.w {
            let (x, y) = (px as f32 + 0.5, py as f32 + 0.5);
            // Distance inside each edge, the nearest one counting.
            let inside = if down {
                let half = w / 2.0;
                let edge = (h - y) * half / h - (x - half).abs();
                edge.min(y)
            } else {
                let half = h / 2.0;
                let edge = (w - x) * half / w - (y - half).abs();
                edge.min(x)
            };
            plot(fb, rect.x + px as i32, rect.y + py as i32, color, coverage(-inside), clip);
        }
    }
}

/// A disc of radius `r`, or a ring `ring` px wide, centred at `cx`, `cy`.
pub fn disc(fb: &mut Fb, cx: f32, cy: f32, r: f32, ring: f32, color: u32, clip: PxRect) {
    let (left, top) = ((cx - r - 1.0).floor() as i32, (cy - r - 1.0).floor() as i32);
    let side = (2.0 * r + 3.0).ceil() as i32;
    for y in top..top + side {
        for x in left..left + side {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt() - r;
            let distance = if ring > 0.0 { (d + ring / 2.0).abs() - ring / 2.0 } else { d };
            plot(fb, x, y, color, coverage(distance), clip);
        }
    }
}

/// A diamond of half-diagonal `r` centred at `cx`, `cy`.
pub fn diamond(fb: &mut Fb, cx: f32, cy: f32, r: f32, color: u32, clip: PxRect) {
    let (left, top) = ((cx - r - 1.0).floor() as i32, (cy - r - 1.0).floor() as i32);
    let side = (2.0 * r + 3.0).ceil() as i32;
    for y in top..top + side {
        for x in left..left + side {
            let d = ((x as f32 + 0.5 - cx).abs() + (y as f32 + 0.5 - cy).abs() - r) * std::f32::consts::FRAC_1_SQRT_2;
            plot(fb, x, y, color, coverage(d), clip);
        }
    }
}

/// A stroke `width` px wide from `from` to `to`, round-ended.
pub fn line(fb: &mut Fb, from: (f32, f32), to: (f32, f32), width: f32, color: u32, clip: PxRect) {
    let pad = width + 1.0;
    let (left, right) = ((from.0.min(to.0) - pad).floor() as i32, (from.0.max(to.0) + pad).ceil() as i32);
    let (top, bottom) = ((from.1.min(to.1) - pad).floor() as i32, (from.1.max(to.1) + pad).ceil() as i32);
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let length = (dx * dx + dy * dy).max(1e-6);
    for y in top..bottom {
        for x in left..right {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let t = (((px - from.0) * dx + (py - from.1) * dy) / length).clamp(0.0, 1.0);
            let (nx, ny) = (from.0 + t * dx - px, from.1 + t * dy - py);
            plot(fb, x, y, color, coverage((nx * nx + ny * ny).sqrt() - width / 2.0), clip);
        }
    }
}

/// The context widgets build in.
pub struct Cx<'a> {
    pub text: &'a mut Text,
    pub z: Sizes,
    pub p: &'a Palette,
    /// The target under the pointer, and the one pressed.
    pub hover: Option<Action>,
    pub pressed: Option<Action>,
    /// The provider scene's images (a chat picture's pixels), by id.
    pub images: &'a [zydra_proto::scene::Image],
}

impl Cx<'_> {
    pub fn shape(&mut self, runs: &[(&str, Style)], wrap: Option<f32>, line_height: f32) -> Arc<Shaped> {
        let request = Request { runs, wrap, line_height, caret: None, selection: None };
        self.text.shape(&request)
    }

    pub fn line(&mut self, text: &str, style: Style) -> Arc<Shaped> {
        self.text.line(text, style)
    }

    pub fn sans(&self, size: f32, color: u32) -> Style {
        Style::sans(size, color)
    }

    /// A one-line label vertically centred in `rect` from `x`, cut at the
    /// rect's right edge; returns its right end.
    pub fn label(&mut self, list: &mut List, rect: PxRect, x: i32, text: &str, style: Style) -> i32 {
        let shaped = self.line(text, style);
        let y = rect.y + ((rect.h as f32 - shaped.height) / 2.0).round() as i32;
        let right = x + shaped.width.ceil() as i32;
        list.text(x, y, shaped, rect);
        right
    }

    /// `text` in `style` cut to `width` px with an ellipsis, whole words
    /// kept where they fit.
    pub fn fit(&mut self, text: &str, style: Style, width: f32) -> String {
        if self.text.width(text, style) <= width {
            return text.to_owned();
        }
        let mut chars: Vec<char> = text.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let cut: String = chars.iter().collect::<String>().trim_end().to_owned() + "\u{2026}";
            if self.text.width(&cut, style) <= width {
                return cut;
            }
        }
        "\u{2026}".to_owned()
    }

    /// The ground a target shows: hovered, pressed, or `base`.
    pub fn state_fill(&self, action: Action, base: Option<u32>) -> Option<u32> {
        if self.pressed == Some(action) {
            Some(mix(self.p.lift, self.p.ground, 90))
        } else if self.hover == Some(action) {
            Some(self.p.lift)
        } else {
            base
        }
    }

    /// A keycap: the legend in a square chip one step up, as the status
    /// bar's keycaps; returns its rect.
    pub fn keycap(&mut self, list: &mut List, x: i32, middle: i32, legend: &str, clip: PxRect) -> PxRect {
        let style = self.sans(self.z.caption * 0.92, self.p.ink).bold();
        let shaped = self.line(legend, style);
        let h = self.z.px(16.0);
        let pad = self.z.px(5.0);
        let rect = PxRect::new(x, middle - h / 2, (shaped.width.ceil() as i32 + 2 * pad).max(h) as u32, h as u32);
        let shown = rect.intersect(clip);
        list.fill(shown, self.p.lift);
        list.outline(shown, self.z.hair(), mix(self.p.lift, self.p.ink, 46));
        let tx = rect.x + (rect.w as i32 - shaped.width.ceil() as i32) / 2;
        let ty = rect.y + ((rect.h as f32 - shaped.height) / 2.0).round() as i32;
        list.text(tx, ty, shaped, shown);
        rect
    }

    /// Key hints: keycaps then what they do, left to right in `rect`; a
    /// hint that does not fit whole is left out with all after it.
    pub fn hints(&mut self, list: &mut List, rect: PxRect, hints: &[(String, String)]) {
        let mut x = rect.x;
        let middle = rect.y + rect.h as i32 / 2;
        let gap = self.z.px(12.0);
        for (keys, label) in hints {
            let caps: Vec<&str> = keys.split('+').collect();
            let words = self.sans(self.z.caption, self.p.muted);
            let label_w = self.text.width(label, words).ceil() as i32;
            let caps_w: i32 = caps.iter().map(|cap| self.text.width(cap, self.sans(self.z.caption * 0.92, self.p.ink).bold()).ceil() as i32 + 2 * self.z.px(5.0) + self.z.px(3.0)).sum();
            if x + caps_w + self.z.px(4.0) + label_w > rect.right() {
                break;
            }
            for cap in caps {
                x = self.keycap(list, x, middle, cap, rect).right() + self.z.px(3.0);
            }
            x = self.label(list, rect, x + self.z.px(2.0), label, words) + gap;
        }
    }

    /// A square button: an optional keycap, the label, a hairline round
    /// it (the purple focus ring when `chosen`), hover and pressed fills.
    #[allow(clippy::too_many_arguments)]
    pub fn button(&mut self, list: &mut List, x: i32, y: i32, keycap: Option<&str>, label: &str, color: u32, chosen: bool, action: Action, clip: PxRect) -> PxRect {
        let style = self.sans(self.z.label, color).bold();
        let shaped = self.line(label, style);
        let pad = self.z.px(10.0);
        let h = self.z.px(28.0);
        let cap_w = keycap.map_or(0, |cap| self.text.width(cap, self.sans(self.z.caption * 0.92, self.p.ink).bold()).ceil() as i32 + 2 * self.z.px(5.0) + self.z.px(6.0));
        let rect = PxRect::new(x, y, (2 * pad + cap_w + shaped.width.ceil() as i32) as u32, h as u32);
        let shown = rect.intersect(clip);
        // One step above the card it sits on; lighter under the pointer,
        // sunk while pressed.
        let base = if chosen { mix(self.p.dock, self.p.purple, 34) } else { mix(self.p.dock, self.p.ink, 28) };
        let fill = if self.pressed == Some(action) {
            mix(self.p.dock, self.p.ground, 140)
        } else if self.hover == Some(action) {
            mix(base, self.p.ink, 26)
        } else {
            base
        };
        list.fill(shown, fill);
        list.outline(shown, self.z.hair(), if chosen { self.p.purple } else { mix(self.p.lift, self.p.ink, 40) });
        let mut tx = rect.x + pad;
        if let Some(cap) = keycap {
            tx = self.keycap(list, tx, rect.y + h / 2, cap, shown).right() + self.z.px(6.0);
        }
        let ty = rect.y + ((h as f32 - shaped.height) / 2.0).round() as i32;
        list.text(tx, ty, shaped, shown);
        list.hit(shown, action);
        rect
    }

    /// A close cross: two strokes in a square, hover lit.
    pub fn close(&mut self, list: &mut List, rect: PxRect, action: Action) {
        if let Some(fill) = self.state_fill(action, None) {
            list.fill(rect, fill);
        }
        let color = if self.hover == Some(action) { self.p.ink } else { self.p.muted };
        let (cx, cy) = (rect.x as f32 + rect.w as f32 / 2.0, rect.y as f32 + rect.h as f32 / 2.0);
        let arm = 3.5 * self.z.s;
        let width = 1.2 * self.z.s;
        list.push(Op::Line { from: (cx - arm, cy - arm), to: (cx + arm, cy + arm), width, color }, rect);
        list.push(Op::Line { from: (cx - arm, cy + arm), to: (cx + arm, cy - arm), width, color }, rect);
        list.hit(rect, action);
    }

    /// A vertical scrollbar in `track`: a thumb for `shown` of `total` px
    /// at `offset` from the top.
    pub fn scrollbar(&mut self, list: &mut List, track: PxRect, shown: i32, total: i32, offset: i32) {
        if total <= shown || shown <= 0 {
            return;
        }
        let h = ((i64::from(shown) * i64::from(track.h) / i64::from(total)) as i32).max(self.z.px(24.0)).min(track.h as i32);
        let room = track.h as i32 - h;
        let y = track.y + (i64::from(room) * i64::from(offset.clamp(0, total - shown)) / i64::from((total - shown).max(1))) as i32;
        list.fill(track, mix(self.p.dock, self.p.ground, 120));
        list.fill(PxRect::new(track.x + self.z.px(1.0), y, track.w.saturating_sub(2 * self.z.px(1.0) as u32).max(1), h as u32), self.p.lift);
    }
}

/// The GUI's state between frames: the text engine, the chat dock, the
/// menu bar, the pane tab under the pointer (and whether over its ×).
#[derive(Default)]
pub struct Gui {
    pub text: Text,
    pub chat: chat::ChatView,
    pub chrome: chrome::Chrome,
    pub tab_hover: Option<(u32, bool)>,
    /// A press the GUI took is still down: its release is the GUI's too,
    /// wherever it comes.
    pub held: bool,
}

impl Gui {
    pub fn cx<'a>(&'a mut self, scale: f64, p: &'a Palette) -> (Cx<'a>, &'a mut chat::ChatView, &'a mut chrome::Chrome) {
        (Cx { text: &mut self.text, z: Sizes::at(scale), p, hover: None, pressed: None, images: &[] }, &mut self.chat, &mut self.chrome)
    }
}
