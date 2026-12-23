// SPDX-License-Identifier: AGPL-3.0-only
//! The picture, on the CPU. Light adds up: links go into a 16-bit light
//! buffer and the glow round each note into one of half the size (glows are
//! soft; a quarter of the pixels), and a soft curve lays both over the dark
//! backdrop (overlapping glows brighten towards white instead of clipping).
//! Only the rows light reached are cleared and composed. Then the notes'
//! cores, far to near, the labels of the notes with the most links and of
//! the keyword clouds, and the cards.

use crate::scene::{Scene, mix, unit};
use crate::text::Text;
use zydra_agentd::graph::Kind;

/// Light is 8.8 fixed point per channel: 256 is a full colour.
const ONE: f32 = 256.0;

pub struct Canvas {
    pub width: usize,
    pub height: usize,
    /// The picture, RGB rows.
    pub rgb: Vec<u8>,
    light: Vec<u16>,
    /// The glows' light at half the size each way (they are soft, so a
    /// quarter of the pixels), filtered up when composed.
    glows: Vec<u16>,
    /// Its width in pixels, with a spare column for filtering.
    glows_width: usize,
    backdrop: Vec<u8>,
    /// A glow's strength by squared distance from its middle (256ths of
    /// its radius squared).
    falloff: Vec<f32>,
    /// The first and last rows any light reached this frame.
    lit_rows: (usize, usize),
    /// Each note where it was last drawn.
    pub projected: Vec<Projected>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Projected {
    pub x: f32,
    pub y: f32,
    /// Core radius in pixels.
    pub r: f32,
    /// 0 at the back of the graph, 1 at the front.
    pub near: f32,
    /// 1, or less for notes so close to the eye that they would blot out
    /// the view (zoomed in on a focused note).
    pub fade: f32,
    pub visible: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub yaw: f32,
    pub pitch: f32,
    /// From the target, in world units.
    pub distance: f32,
    pub target: [f32; 3],
}

/// A focused note's card.
pub struct Panel {
    pub title: String,
    pub tags: Vec<(String, [u8; 3])>,
    pub date: String,
    pub links: Vec<(String, [u8; 3])>,
    pub lines: Vec<String>,
    pub open_hint: String,
}

/// What the view shows besides the graph.
pub struct Look<'a> {
    pub hover: Option<u32>,
    pub focus: Option<u32>,
    /// Seconds, for the agent's pulse.
    pub time: f32,
    pub panel: Option<&'a Panel>,
    /// The header's second line.
    pub summary: &'a str,
    /// A passing message (bottom left), else the controls.
    pub status: Option<&'a str>,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub accent: [u8; 3],
    /// How many notes the agent touched recently.
    pub fresh: usize,
}

/// Light (256 a full colour) to the brightness it adds: close to
/// 255 (1 - e^(-0.95 x / 256)), soft towards white and never clipping
/// hard, as four lines whose least wins (integer arithmetic the compiler
/// runs many at a time).
#[inline]
fn tone(x: u32) -> u8 {
    (x * 215 >> 8).min((x * 135 >> 8) + 20).min((x * 42 >> 8) + 113).min(255) as u8
}

fn byte(c: f32) -> u8 {
    (c.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn bytes(c: [f32; 3]) -> [u8; 3] {
    c.map(byte)
}

impl Canvas {
    pub fn new(width: usize, height: usize, bg: [u8; 3]) -> Self {
        // A tight bright part and a long soft tail, both reaching zero at
        // the edge.
        let falloff = (0..=256)
            .map(|i| {
                let u = i as f32 / 256.0;
                (1.0 - u) * (1.0 - u) * (0.25 + 0.75 * (-7.0 * u).exp())
            })
            .collect();
        let mut canvas = Self { width: 0, height: 0, rgb: Vec::new(), light: Vec::new(), glows: Vec::new(), glows_width: 0, backdrop: Vec::new(), falloff, lit_rows: (usize::MAX, 0), projected: Vec::new() };
        canvas.resize(width, height, bg);
        canvas
    }

    pub fn resize(&mut self, width: usize, height: usize, bg: [u8; 3]) {
        self.width = width;
        self.height = height;
        self.rgb = vec![0; width * height * 3];
        self.light = vec![0; width * height * 3];
        self.glows_width = width / 2 + 2;
        self.glows = vec![0; self.glows_width * (height / 2 + 2) * 3];
        self.lit_rows = (usize::MAX, 0);
        // The backdrop: the desktop's canvas at the edges, so the picture
        // meets the window's own background without a seam, a touch lighter
        // in the middle.
        let centre = mix(unit(bg), [1.0; 3], 0.035);
        let edge = unit(bg);
        let (cx, cy) = (width as f32 / 2.0, height as f32 * 0.45);
        let reach = (width.max(height) as f32 * 0.75).powi(2);
        self.backdrop = vec![0; width * height * 3];
        for y in 0..height {
            for x in 0..width {
                let t = (((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)) / reach).min(1.0).powf(0.8);
                let at = (y * width + x) * 3;
                self.backdrop[at..at + 3].copy_from_slice(&bytes(mix(centre, edge, t)));
            }
        }
    }

    /// Adds `color` times `amount` (1 = full) to the light at (x, y).
    #[inline]
    fn add(&mut self, x: i32, y: i32, color: [f32; 3], amount: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 {
            return;
        }
        let at = (y as usize * self.width + x as usize) * 3;
        for (light, c) in self.light[at..at + 3].iter_mut().zip(color) {
            *light = light.saturating_add((c * amount * ONE) as u16);
        }
        self.lit(y as usize, y as usize);
    }

    /// Rows `top` to `bottom` got light.
    #[inline]
    fn lit(&mut self, top: usize, bottom: usize) {
        self.lit_rows = (self.lit_rows.0.min(top), self.lit_rows.1.max(bottom));
    }

    /// Clears the light of the last frame (only the rows it reached).
    fn clear(&mut self) {
        let (top, bottom) = self.lit_rows;
        if top <= bottom {
            let bottom = bottom.min(self.height - 1);
            self.light[top * self.width * 3..(bottom + 1) * self.width * 3].fill(0);
            let gw = self.glows_width * 3;
            let end = ((bottom / 2 + 2) * gw).min(self.glows.len());
            self.glows[top / 2 * gw..end].fill(0);
        }
        self.lit_rows = (usize::MAX, 0);
    }

    /// An antialiased line of light (Xiaolin Wu's), `amount` per pixel.
    fn line(&mut self, a: (f32, f32), b: (f32, f32), color: [f32; 3], amount: f32) {
        let (w, h) = (self.width as f32, self.height as f32);
        if (a.0 < 0.0 && b.0 < 0.0) || (a.1 < 0.0 && b.1 < 0.0) || (a.0 >= w && b.0 >= w) || (a.1 >= h && b.1 >= h) {
            return;
        }
        let steep = (b.1 - a.1).abs() > (b.0 - a.0).abs();
        let (mut a, mut b) = if steep { ((a.1, a.0), (b.1, b.0)) } else { (a, b) };
        if a.0 > b.0 {
            std::mem::swap(&mut a, &mut b);
        }
        let dx = b.0 - a.0;
        let gradient = if dx < 1e-3 { 0.0 } else { (b.1 - a.1) / dx };
        let limit = if steep { h } else { w };
        let start = a.0.max(0.0).round() as i32;
        let end = b.0.min(limit - 1.0).round() as i32;
        for major in start..=end {
            let minor = a.1 + gradient * (major as f32 - a.0);
            let floor = minor.floor();
            let frac = minor - floor;
            let floor = floor as i32;
            if steep {
                self.add(floor, major, color, amount * (1.0 - frac));
                self.add(floor + 1, major, color, amount * frac);
            } else {
                self.add(major, floor, color, amount * (1.0 - frac));
                self.add(major, floor + 1, color, amount * frac);
            }
        }
    }

    /// A glow of `radius` round (x, y), `amount` at its middle, into the
    /// half-size glow light.
    fn glow(&mut self, x: f32, y: f32, radius: f32, color: [f32; 3], amount: f32) {
        let (x, y, radius) = (x / 2.0, y / 2.0, radius / 2.0);
        let (width, height) = (self.glows_width, self.glows.len() / 3 / self.glows_width);
        let reach = radius.ceil() as i32;
        let (ix, iy) = (x.round() as i32, y.round() as i32);
        let inv = 256.0 / (radius * radius);
        let (first, last) = ((iy - reach).max(0) as usize, (iy + reach).max(0) as usize);
        if first < height {
            self.lit(first * 2, (last.min(height - 1) * 2 + 1).min(self.height.saturating_sub(1)));
        }
        let scaled = color.map(|c| c * amount * ONE);
        let (left, right) = ((ix - reach).max(0), (ix + reach).min(width as i32 - 1));
        for py in (iy - reach).max(0)..=(iy + reach).min(height as i32 - 1) {
            let fy = py as f32 - y;
            for px in left..=right {
                let fx = px as f32 - x;
                let u = ((fx * fx + fy * fy) * inv) as usize;
                if u >= 256 {
                    continue;
                }
                let k = self.falloff[u];
                let at = (py as usize * width + px as usize) * 3;
                for (light, c) in self.glows[at..at + 3].iter_mut().zip(scaled) {
                    *light = light.saturating_add((c * k) as u16);
                }
            }
        }
    }

    /// A ring of light of `radius`, about 1.5 px wide.
    fn ring(&mut self, x: f32, y: f32, radius: f32, color: [f32; 3], amount: f32) {
        let reach = (radius + 2.0).ceil() as i32;
        let (ix, iy) = (x.round() as i32, y.round() as i32);
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let (fx, fy) = ((ix + dx) as f32 - x, (iy + dy) as f32 - y);
                let off = ((fx * fx + fy * fy).sqrt() - radius).abs();
                if off < 1.5 {
                    self.add(ix + dx, iy + dy, color, amount * (1.0 - off / 1.5));
                }
            }
        }
    }

    /// The backdrop with the light laid over it.
    fn compose(&mut self) {
        let (width, gw) = (self.width, self.glows_width);
        let mut row = vec![0u16; gw * 3];
        let mut sum = vec![0u16; width * 3];
        let (top_row, bottom_row) = self.lit_rows;
        for y in 0..self.height {
            let line = y * width * 3..(y + 1) * width * 3;
            if y < top_row || y > bottom_row {
                // No light reached this row.
                self.rgb[line.clone()].copy_from_slice(&self.backdrop[line]);
                continue;
            }
            // The glow row at y / 2: one source row, or the mean of two.
            let top = &self.glows[y / 2 * gw * 3..(y / 2 + 1) * gw * 3];
            if y % 2 == 0 {
                row.copy_from_slice(top);
            } else {
                let next = &self.glows[(y / 2 + 1) * gw * 3..(y / 2 + 2) * gw * 3];
                for ((out, a), b) in row.iter_mut().zip(top).zip(next) {
                    *out = ((u32::from(*a) + u32::from(*b)) >> 1) as u16;
                }
            }
            // Each glow pixel covers two pixels across.
            let mut pairs = sum.chunks_exact_mut(6);
            for (pair, glow) in (&mut pairs).zip(row.chunks_exact(3)) {
                let [r, g, b] = [glow[0], glow[1], glow[2]];
                pair[0] = r;
                pair[1] = g;
                pair[2] = b;
                pair[3] = r;
                pair[4] = g;
                pair[5] = b;
            }
            let rest = pairs.into_remainder();
            let last = (width / 2) * 3;
            rest.copy_from_slice(&row[last..last + rest.len()]);
            let out = &mut self.rgb[line.clone()];
            let n = out.len();
            let (back, glow, light) = (&self.backdrop[line.clone()][..n], &sum[..n], &self.light[line][..n]);
            for i in 0..n {
                out[i] = back[i].saturating_add(tone(u32::from(glow[i]) + u32::from(light[i])));
            }
        }
    }

    /// A solid antialiased disc over the picture.
    fn disc(&mut self, x: f32, y: f32, radius: f32, color: [u8; 3], opacity: f32) {
        let reach = (radius + 1.0).ceil() as i32;
        let (ix, iy) = (x.round() as i32, y.round() as i32);
        for dy in -reach..=reach {
            let py = iy + dy;
            if py < 0 || py >= self.height as i32 {
                continue;
            }
            for dx in -reach..=reach {
                let px = ix + dx;
                if px < 0 || px >= self.width as i32 {
                    continue;
                }
                let d = ((px as f32 - x).powi(2) + (py as f32 - y).powi(2)).sqrt();
                let cover = (radius + 0.5 - d).clamp(0.0, 1.0) * opacity;
                if cover <= 0.0 {
                    continue;
                }
                let a = (cover * 255.0) as u32;
                let at = (py as usize * self.width + px as usize) * 3;
                for (channel, value) in self.rgb[at..at + 3].iter_mut().zip(color) {
                    *channel = ((u32::from(*channel) * (255 - a) + u32::from(value) * a) / 255) as u8;
                }
            }
        }
    }

    /// Darkens a rounded rectangle towards `bg` (a glass card) with a thin
    /// light edge.
    pub fn card(&mut self, x: i32, y: i32, w: i32, h: i32, bg: [u8; 3], edge: [u8; 3]) {
        let radius = 8;
        for py in y.max(0)..(y + h).min(self.height as i32) {
            for px in x.max(0)..(x + w).min(self.width as i32) {
                let (cx, cy) = ((px - x).min(x + w - 1 - px), (py - y).min(y + h - 1 - py));
                if cx < radius && cy < radius && (radius - cx).pow(2) + (radius - cy).pow(2) > radius * radius {
                    continue;
                }
                let border = cx == 0 || cy == 0 || (cx < radius && cy < radius && (radius - cx).pow(2) + (radius - cy).pow(2) > (radius - 1) * (radius - 1));
                let at = (py as usize * self.width + px as usize) * 3;
                let color = if border { edge } else { bg };
                let a = if border { 150 } else { 225 };
                for (channel, value) in self.rgb[at..at + 3].iter_mut().zip(color) {
                    *channel = ((u32::from(*channel) * (255 - a) + u32::from(value) * a) / 255) as u8;
                }
            }
        }
    }
}

impl Camera {
    /// Where `p` lands: screen x, y, the distance from the eye, the depth
    /// along the view (positive towards the eye).
    fn project(&self, p: [f32; 3], focal: f32, centre: (f32, f32)) -> Option<(f32, f32, f32, f32)> {
        let (x, y, z) = (p[0] - self.target[0], p[1] - self.target[1], p[2] - self.target[2]);
        let (sy, cy) = self.yaw.sin_cos();
        let (x, z) = (x * cy - z * sy, x * sy + z * cy);
        let (sp, cp) = self.pitch.sin_cos();
        let (y, z) = (y * cp - z * sp, y * sp + z * cp);
        let eye = self.distance - z;
        if eye < self.distance * 0.08 {
            return None;
        }
        let scale = focal / eye;
        Some((centre.0 + x * scale, centre.1 - y * scale, scale, z))
    }
}

/// Draws the scene; `canvas.projected` holds where each note went.
pub fn draw(canvas: &mut Canvas, scene: &Scene, camera: &Camera, look: &Look, text: &mut Text) {
    let (w, h) = (canvas.width as f32, canvas.height as f32);
    // The clouds spread wider than tall (`scene::fibonacci`): a wide window
    // is filled by its height, a narrow one by its width.
    let focal = (w * 0.82).min(h * 1.2);
    // Leave room for the card on the right when there is one.
    // Room for the card: the graph moves left of it, or above it.
    let centre = match look.panel.map(|_| panel_rect(canvas.width, canvas.height)) {
        Some((x, _, _, _)) if x > 0 && (x as f32) > w / 2.0 => (x as f32 / 2.0, h / 2.0),
        Some((_, y, _, _)) => (w / 2.0, y as f32 / 2.0),
        None => (w / 2.0, h / 2.0),
    };
    let extent = scene.extent();
    // The scale at the camera's target: notes much nearer the eye fade.
    let base = focal / camera.distance;
    canvas.clear();
    canvas.projected.clear();
    for node in &scene.nodes {
        canvas.projected.push(match camera.project(node.pos, focal, centre) {
            Some((x, y, scale, z)) => {
                let near = ((z + extent) / (2.0 * extent)).clamp(0.0, 1.0);
                let fade = ((4.0 - scale / base) / 1.4).clamp(0.1, 1.0);
                Projected { x, y, r: (node.size * scale * 2.4).clamp(2.0, 26.0), near, fade, visible: x > -60.0 && y > -60.0 && x < w + 60.0 && y < h + 60.0 }
            }
            None => Projected::default(),
        });
    }
    let lit = look.focus.or(look.hover);
    let near_lit = |index: u32| lit.is_some_and(|lit| lit == index || scene.neighbours[lit as usize].contains(&index));
    let accent = unit(look.accent);
    let pulse = 0.5 + 0.5 * (look.time * 2.2).sin();
    // Links.
    for link in &scene.graph.links {
        let (a, b) = (canvas.projected[link.from], canvas.projected[link.to]);
        if !(a.visible || b.visible) || a.r == 0.0 || b.r == 0.0 {
            continue;
        }
        let depth = 0.25 + 0.75 * (a.near + b.near) / 2.0;
        let touches_lit = lit.is_some_and(|lit| link.from as u32 == lit || link.to as u32 == lit);
        let (color, amount) = if link.kind == Kind::Agent {
            (accent, if touches_lit { 0.6 } else { 0.22 })
        } else {
            let color = mix(scene.nodes[link.from].color, scene.nodes[link.to].color, 0.5);
            (color, if touches_lit { 0.55 } else { 0.09 })
        };
        let amount = if look.focus.is_some() && !touches_lit { amount * 0.35 } else { amount };
        canvas.line((a.x, a.y), (b.x, b.y), color, amount * depth);
    }
    // Glows.
    for (index, (node, p)) in scene.nodes.iter().zip(canvas.projected.clone()).enumerate() {
        if !p.visible || p.r == 0.0 {
            continue;
        }
        let depth = 0.3 + 0.7 * p.near;
        let dim = if look.focus.is_some() && !near_lit(index as u32) { 0.3 } else { 1.0 };
        let hot = if lit == Some(index as u32) { 1.6 } else { 1.0 };
        // A soft halo, not a bloom.
        canvas.glow(p.x, p.y, (p.r * 2.4 + 3.0).min(50.0), node.color, 0.45 * depth * dim * hot * p.fade);
        if node.fresh {
            // The agent's touch: a thin ring in the accent.
            canvas.ring(p.x, p.y, p.r + 3.0 + 0.5 * pulse, accent, 0.55 * depth);
        }
    }
    canvas.compose();
    // Cores, far to near.
    let mut order: Vec<usize> = (0..scene.nodes.len()).filter(|&i| canvas.projected[i].visible && canvas.projected[i].r > 0.0).collect();
    order.sort_by(|a, b| canvas.projected[*a].near.total_cmp(&canvas.projected[*b].near));
    for &index in &order {
        let (node, p) = (&scene.nodes[index], canvas.projected[index]);
        let depth = 0.35 + 0.65 * p.near;
        let dim = if look.focus.is_some() && !near_lit(index as u32) { 0.4 } else { 1.0 };
        let core = mix(node.color, [1.0; 3], 0.12).map(|c| c * (0.25 + 0.75 * depth) * dim);
        canvas.disc(p.x, p.y, p.r, bytes(core), p.fade);
        if lit == Some(index as u32) {
            canvas.ring_over(p.x, p.y, p.r + 4.0, look.fg);
        }
    }
    labels(canvas, scene, look, text);
    overlay(canvas, scene, look, text);
}

impl Canvas {
    /// A thin solid ring over the picture (the lit note's mark).
    fn ring_over(&mut self, x: f32, y: f32, radius: f32, color: [u8; 3]) {
        let reach = (radius + 2.0).ceil() as i32;
        let (ix, iy) = (x.round() as i32, y.round() as i32);
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let (px, py) = (ix + dx, iy + dy);
                if px < 0 || py < 0 || px >= self.width as i32 || py >= self.height as i32 {
                    continue;
                }
                let off = (((px as f32 - x).powi(2) + (py as f32 - y).powi(2)).sqrt() - radius).abs();
                let cover = (1.2 - off).clamp(0.0, 1.0);
                if cover > 0.0 {
                    let a = (cover * 230.0) as u32;
                    let at = (py as usize * self.width + px as usize) * 3;
                    for (channel, value) in self.rgb[at..at + 3].iter_mut().zip(color) {
                        *channel = ((u32::from(*channel) * (255 - a) + u32::from(value) * a) / 255) as u8;
                    }
                }
            }
        }
    }
}

/// Overlap test for placed labels.
fn free(placed: &[(i32, i32, i32, i32)], rect: (i32, i32, i32, i32)) -> bool {
    placed.iter().all(|p| rect.0 + rect.2 <= p.0 || p.0 + p.2 <= rect.0 || rect.1 + rect.3 <= p.1 || p.1 + p.3 <= rect.1)
}

/// Labels: the lit note and its links, the keyword clouds, the notes
/// with the most links and the agent's fresh ones, each where it doesn't
/// cover another; nearer and bigger notes first.
fn labels(canvas: &mut Canvas, scene: &Scene, look: &Look, text: &mut Text) {
    let (w, h) = (canvas.width as i32, canvas.height as i32);
    let mut placed: Vec<(i32, i32, i32, i32)> = Vec::new();
    if look.panel.is_some() {
        let (x, y, pw, ph) = panel_rect(canvas.width, canvas.height);
        placed.push((x - 10, y - 10, pw + 20, ph + 20));
    }
    placed.push((0, 0, 460, 70));
    let lit = look.focus.or(look.hover);
    let mut wanted: Vec<(u32, u32, bool)> = Vec::new();
    if let Some(lit) = lit {
        wanted.push((lit, 16, true));
        wanted.extend(scene.neighbours[lit as usize].iter().map(|&n| (n, 13, false)));
    }
    // Fewer names in a smaller window.
    let room = canvas.width * canvas.height / 60_000;
    let hubs = (scene.nodes.len() / 14).clamp(6, 22).min(room.max(6));
    if look.focus.is_none() {
        // The agent's own recent notes first: they tell what it did.
        let fresh = |n: &u32| scene.nodes[*n as usize].fresh;
        wanted.extend((0..scene.nodes.len() as u32).filter(|n| fresh(n) && scene.graph.notes[*n as usize].agent).map(|n| (n, 13, false)));
        wanted.extend(scene.ranked.iter().take(hubs).map(|&n| (n, 14, false)));
        wanted.extend((0..scene.nodes.len() as u32).filter(fresh).map(|n| (n, 13, false)));
    }
    let halo = look.bg.map(|c| c / 2);
    // Clouds first: they name the colours.
    if look.focus.is_none() {
        for (index, cluster) in scene.clusters.iter().enumerate() {
            // The topmost visible note of the cloud, so the name sits above it.
            let members = scene.nodes.iter().zip(&canvas.projected).filter(|(node, p)| node.cluster == Some(index) && p.visible);
            let Some(top) = members.clone().map(|(_, p)| p.y).reduce(f32::min) else { continue };
            let xs: Vec<f32> = members.map(|(_, p)| p.x).collect();
            let x = xs.iter().sum::<f32>() / xs.len() as f32;
            let label = format!("#{}", cluster.name);
            let tw = text.width(&label, 15);
            let rect = ((x as i32) - tw / 2 - 4, top as i32 - 40, tw + 8, 22);
            if rect.0 < 0 || rect.1 < 0 || rect.0 + rect.2 > w || !free(&placed, rect) {
                continue;
            }
            placed.push(rect);
            text.draw(canvas, rect.0 + 4, rect.1 + 16, &label, 15, bytes(mix(cluster.color, unit(look.fg), 0.3)), 0.95, Some(halo));
        }
    }
    let mut seen = Vec::new();
    for (index, px, strong) in wanted {
        if seen.contains(&index) {
            continue;
        }
        seen.push(index);
        let p = canvas.projected[index as usize];
        if !p.visible || p.r == 0.0 {
            continue;
        }
        let node = &scene.graph.notes[index as usize];
        let title = text.fit(&node.title, px, 260);
        let tw = text.width(&title, px);
        let x = (p.x + p.r + 7.0) as i32;
        let y = (p.y + px as f32 * 0.35) as i32;
        let rect = (x - 2, y - px as i32, tw + 4, px as i32 + 6);
        if !strong && (p.fade < 0.6 || rect.0 + rect.2 > w || rect.1 < 0 || rect.1 + rect.3 > h || !free(&placed, rect)) {
            continue;
        }
        placed.push(rect);
        let depth = if strong { 1.0 } else { 0.55 + 0.45 * p.near };
        let color = if scene.nodes[index as usize].fresh { mix(unit(look.fg), unit(look.accent), 0.45) } else { unit(look.fg) };
        text.draw(canvas, x, y, &title, px, bytes(color), depth, Some(halo));
    }
}

/// The header, the agent's line, the controls and the focused note's card.
fn overlay(canvas: &mut Canvas, scene: &Scene, look: &Look, text: &mut Text) {
    let (w, h) = (canvas.width as i32, canvas.height as i32);
    let muted = bytes(mix(unit(look.bg), unit(look.fg), 0.6));
    let halo = Some(look.bg.map(|c| c / 2));
    text.draw(canvas, 22, 36, "Brain", 20, look.fg, 1.0, halo);
    text.draw(canvas, 22, 58, look.summary, 13, muted, 1.0, halo);
    if look.fresh > 0 {
        let line = format!("the agent touched {} note{} in the last 3 days", look.fresh, if look.fresh == 1 { "" } else { "s" });
        canvas.disc(28.0, 79.0, 4.5, look.accent, 1.0);
        text.draw(canvas, 40, 84, &line, 13, bytes(mix(unit(look.fg), unit(look.accent), 0.55)), 1.0, halo);
    }
    let status = look.status.unwrap_or("drag to turn \u{b7} scroll to zoom \u{b7} click a note \u{b7} space: turn or stop \u{b7} q: quit");
    text.draw(canvas, 22, h - 18, status, 13, muted, 0.9, halo);
    if let Some(hover) = look.hover.filter(|hover| look.focus != Some(*hover)) {
        let p = canvas.projected[hover as usize];
        let note = &scene.graph.notes[hover as usize];
        let title = text.fit(&note.title, 15, 360);
        let tags = note.tags.iter().map(|tag| format!("#{tag}")).collect::<Vec<_>>().join(" ");
        let detail = format!("{}{} link{}", if tags.is_empty() { String::new() } else { format!("{tags}  \u{b7}  ") }, note.degree, if note.degree == 1 { "" } else { "s" });
        let detail = text.fit(&detail, 12, 360);
        let cw = text.width(&title, 15).max(text.width(&detail, 12)) + 28;
        let (mut x, mut y) = ((p.x + p.r + 14.0) as i32, (p.y - 62.0 - p.r) as i32);
        if x + cw > w - 8 {
            x = (p.x - p.r - 14.0) as i32 - cw;
        }
        if y < 8 {
            y = (p.y + p.r + 14.0) as i32;
        }
        canvas.card(x, y, cw, 54, look.bg.map(|c| c / 2 + 4), muted);
        text.draw(canvas, x + 14, y + 23, &title, 15, look.fg, 1.0, None);
        text.draw(canvas, x + 14, y + 42, &detail, 12, muted, 1.0, None);
    }
    if let Some(panel) = look.panel {
        let (x, y, pw, ph) = panel_rect(canvas.width, canvas.height);
        canvas.card(x, y, pw, ph, look.bg.map(|c| c / 2 + 4), muted);
        let inner = pw - 40;
        let mut line_y = y + 40;
        for line in wrap(text, &panel.title, 19, inner).into_iter().take(3) {
            text.draw(canvas, x + 20, line_y, &line, 19, look.fg, 1.0, None);
            line_y += 26;
        }
        let mut tag_x = x + 20;
        line_y += 4;
        for (tag, color) in &panel.tags {
            canvas.disc(tag_x as f32 + 4.0, line_y as f32 - 4.0, 4.0, *color, 1.0);
            tag_x = text.draw(canvas, tag_x + 13, line_y, &format!("#{tag}"), 13, *color, 1.0, None) + 14;
        }
        let date_x = (x + pw - 20 - text.width(&panel.date, 12)).max(tag_x);
        text.draw(canvas, date_x, line_y, &panel.date, 12, muted, 1.0, None);
        line_y += 30;
        if !panel.links.is_empty() {
            text.draw(canvas, x + 20, line_y, &format!("Linked notes ({})", panel.links.len()), 12, muted, 1.0, None);
            line_y += 22;
            let shown = ((ph - 260) / 21 / 2).clamp(3, 10) as usize;
            for (title, color) in panel.links.iter().take(shown) {
                canvas.disc(x as f32 + 25.0, line_y as f32 - 4.5, 3.5, *color, 1.0);
                let title = text.fit(title, 14, inner - 16);
                text.draw(canvas, x + 36, line_y, &title, 14, look.fg, 0.92, None);
                line_y += 21;
            }
            if panel.links.len() > shown {
                text.draw(canvas, x + 36, line_y, &format!("and {} more", panel.links.len() - shown), 12, muted, 1.0, None);
                line_y += 21;
            }
            line_y += 14;
        }
        let bottom = y + ph - 46;
        for paragraph in &panel.lines {
            for line in wrap(text, paragraph, 13, inner) {
                if line_y > bottom - 20 {
                    break;
                }
                text.draw(canvas, x + 20, line_y, &line, 13, bytes(mix(unit(look.bg), unit(look.fg), 0.82)), 1.0, None);
                line_y += 19;
            }
            line_y += 6;
        }
        text.draw(canvas, x + 20, y + ph - 20, &panel.open_hint, 12, bytes(mix(unit(look.fg), unit(look.accent), 0.6)), 1.0, None);
    }
}

/// Where the focused note's card goes: down the right side of a wide
/// window, across the lower half of a narrow one.
pub fn panel_rect(width: usize, height: usize) -> (i32, i32, i32, i32) {
    let (w, h) = (width as i32, height as i32);
    if w > 900 {
        let pw = 380;
        (w - pw - 20, 20, pw, h - 40)
    } else {
        let top = h * 52 / 100;
        (16, top, w - 32, h - top - 44)
    }
}

/// `text` broken into lines of at most `width` pixels, at spaces.
fn wrap(text: &mut Text, words: &str, px: u32, width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in words.split_whitespace() {
        let candidate = if line.is_empty() { word.to_owned() } else { format!("{line} {word}") };
        if text.width(&candidate, px) <= width || line.is_empty() {
            line = if text.width(&candidate, px) > width { text.fit(&candidate, px, width) } else { candidate };
        } else {
            lines.push(std::mem::take(&mut line));
            line = text.fit(word, px, width);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}
