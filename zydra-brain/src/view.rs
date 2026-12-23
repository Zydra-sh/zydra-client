// SPDX-License-Identifier: AGPL-3.0-only
//! The interactive view: the layout unfolds, then the graph turns slowly
//! by itself for a while (`SPIN_FOR` after the last input; Space stops it,
//! Space again keeps it turning). Drag turns it, the wheel zooms, hovering
//! names a note, a click focuses one (the camera moves to it, its links
//! light up, a card shows its text) and a click on the focused note, or
//! Enter, opens it.
//!
//! Frames are drawn only when something changes: at most `SPIN_FPS` while
//! it turns by itself, `DRAG_FPS` while dragged, none at rest.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zydra_agentd::notes::Notes;

use crate::open::{self, Opener};
use crate::render::{self, Camera, Canvas, Look, Panel};
use crate::scene::{Palette, Scene};
use crate::term::{Button, Input, Key, Term};
use crate::text::Text;

const SPIN_FPS: u64 = 12;
const DRAG_FPS: u64 = 30;
/// It turns by itself this long after the last input.
const SPIN_FOR: Duration = Duration::from_secs(90);
/// Radians a second.
const SPIN_SPEED: f32 = 0.12;
/// The layout gets this much of each frame.
const LAYOUT_BUDGET: Duration = Duration::from_millis(14);
/// Distance from the graph's middle, in multiples of its extent.
const FRAME: f32 = 2.1;
/// A passing message's life.
const STATUS_FOR: Duration = Duration::from_secs(4);

/// The camera's starting angle, a little from above.
pub fn camera(scene: &Scene) -> Camera {
    Camera { yaw: 0.5, pitch: 0.32, distance: scene.extent() * FRAME, target: [0.0; 3] }
}

/// The header's second line.
pub fn summary(scene: &Scene) -> String {
    format!("{} notes \u{b7} {} links \u{b7} {} keywords", scene.nodes.len(), scene.graph.links.len(), scene.clusters.len())
}

/// The focused note's card: its keywords, date, linked notes and first lines.
pub fn panel(scene: &Scene, notes: &Notes, index: u32, opener: &Opener) -> Panel {
    let note = &scene.graph.notes[index as usize];
    let tag_color = |tag: &str| scene.clusters.iter().find(|cluster| cluster.name == tag).map_or([150, 156, 170], |cluster| cluster.color.map(|c| (c * 255.0) as u8));
    let mut linked: Vec<u32> = scene.neighbours[index as usize].clone();
    linked.sort_by(|a, b| scene.graph.notes[*b as usize].degree.cmp(&scene.graph.notes[*a as usize].degree));
    let id = &note.id;
    let date = format!("{}-{}-{} {}:{}", &id[0..4], &id[4..6], &id[6..8], &id[9..11], &id[11..13]);
    Panel {
        title: note.title.clone(),
        tags: note.tags.iter().map(|tag| (tag.clone(), tag_color(tag))).collect(),
        date,
        links: linked.iter().map(|&n| (scene.graph.notes[n as usize].title.clone(), scene.nodes[n as usize].color.map(|c| (c * 255.0) as u8))).collect(),
        lines: notes.read(id).map(|text| body(&text)).unwrap_or_default(),
        open_hint: opener.hint().to_owned(),
    }
}

/// A note's first lines as plain text: no front matter, drawers or
/// keywords, links as their descriptions, headings as their words.
pub fn body(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut drawer = false;
    let mut front = text.starts_with("---\n");
    for (number, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if front {
            front = number == 0 || trimmed != "---";
            continue;
        }
        if trimmed.starts_with(':') && trimmed.ends_with(':') && trimmed.len() > 2 {
            drawer = !trimmed.eq_ignore_ascii_case(":END:");
            continue;
        }
        if drawer || trimmed.is_empty() || trimmed.starts_with("#+") || trimmed.starts_with('#') && !trimmed.starts_with("# ") {
            continue;
        }
        let trimmed = trimmed.trim_start_matches('*').trim_start_matches("# ").trim();
        let mut out = String::new();
        let mut rest = trimmed;
        while let Some(at) = rest.find("[[") {
            out += &rest[..at];
            rest = &rest[at + 2..];
            let Some(end) = rest.find("]]") else { break };
            let link = &rest[..end];
            out += link.split_once("][").map_or(link, |(_, description)| description);
            rest = &rest[end + 2..];
        }
        out += rest;
        if !out.trim().is_empty() {
            lines.push(out.trim().to_owned());
        }
        if lines.len() >= 12 {
            break;
        }
    }
    lines
}

struct Drag {
    from: (f32, f32),
    last: (f32, f32),
    moved: bool,
}

pub struct View {
    scene: Scene,
    notes: Notes,
    opener: Opener,
    canvas: Canvas,
    text: Text,
    palette: Palette,
    camera: Camera,
    /// The zoom asked for (1 frames the whole graph).
    zoom: f32,
    goal_target: [f32; 3],
    goal_zoom: f32,
    hover: Option<u32>,
    focus: Option<u32>,
    panel: Option<Panel>,
    drag: Option<Drag>,
    /// Space: None turns for a while after input, Some(true) always,
    /// Some(false) never.
    spin: Option<bool>,
    last_input: Instant,
    started: Instant,
    status: Option<(String, Instant)>,
    summary: String,
    fresh: usize,
}

impl View {
    pub fn new(scene: Scene, notes: Notes, opener: Opener, text: Text, palette: Palette, width: usize, height: usize) -> Self {
        let camera = camera(&scene);
        let summary = summary(&scene);
        let fresh = scene.nodes.iter().filter(|node| node.fresh).count();
        Self {
            canvas: Canvas::new(width, height, palette.bg),
            scene,
            notes,
            opener,
            text,
            palette,
            camera,
            zoom: 1.0,
            goal_target: [0.0; 3],
            goal_zoom: 1.0,
            hover: None,
            focus: None,
            panel: None,
            drag: None,
            spin: None,
            last_input: Instant::now(),
            started: Instant::now(),
            status: None,
            summary,
            fresh,
        }
    }

    /// Turning by itself: not while dragged, while the pointer rests on a
    /// note or one is focused (it would slide away), and only for a while
    /// after the last input unless Space made it turn for good.
    fn spinning(&self, now: Instant) -> bool {
        self.drag.is_none() && self.hover.is_none() && self.focus.is_none() && self.spin.unwrap_or_else(|| now.duration_since(self.last_input) < SPIN_FOR)
    }

    fn gliding(&self) -> bool {
        (self.zoom - self.goal_zoom).abs() > 0.002 || (0..3).any(|axis| (self.camera.target[axis] - self.goal_target[axis]).abs() > 0.05)
    }

    /// The note under (x, y), the nearest to the eye when several are.
    fn hit(&self, x: f32, y: f32) -> Option<u32> {
        let mut best: Option<(f32, u32)> = None;
        for (index, p) in self.canvas.projected.iter().enumerate() {
            if !p.visible || p.r == 0.0 || p.fade < 0.3 {
                continue;
            }
            let d = ((p.x - x).powi(2) + (p.y - y).powi(2)).sqrt();
            let reach = (p.r + 5.0).max(9.0);
            if d <= reach {
                let score = d / reach - p.near * 0.5;
                if best.is_none_or(|(s, _)| score < s) {
                    best = Some((score, index as u32));
                }
            }
        }
        best.map(|(_, index)| index)
    }

    fn in_panel(&self, x: f32, y: f32) -> bool {
        let (left, top, width, height) = render::panel_rect(self.canvas.width, self.canvas.height);
        self.panel.is_some() && (left as f32..(left + width) as f32).contains(&x) && (top as f32..(top + height) as f32).contains(&y)
    }

    fn say(&mut self, message: String) {
        self.status = Some((message, Instant::now()));
    }

    fn focus_on(&mut self, index: u32) {
        self.focus = Some(index);
        self.goal_target = self.scene.nodes[index as usize].pos;
        self.goal_zoom = 0.7;
        self.panel = Some(panel(&self.scene, &self.notes, index, &self.opener));
    }

    fn unfocus(&mut self) {
        self.focus = None;
        self.panel = None;
        self.goal_target = [0.0; 3];
        self.goal_zoom = 1.0;
    }

    fn open(&mut self, term: &mut Term, index: u32) {
        let note = &self.scene.graph.notes[index as usize];
        let (id, title) = (note.id.clone(), note.title.clone());
        let file = self.notes.dir().join(&note.file);
        let message = match open::open(&self.opener, term, &id, &file) {
            Ok(message) => message.replace("{title}", &title),
            Err(error) => error,
        };
        self.say(message);
    }

    /// Applies one input; false to quit.
    fn input(&mut self, term: &mut Term, input: Input) -> bool {
        self.last_input = Instant::now();
        match input {
            Input::Key(Key::Char('q') | Key::CtrlC) => return false,
            Input::Key(Key::Escape) => self.unfocus(),
            Input::Key(Key::Char(' ')) => {
                // Turning stops; Space again turns it for good.
                self.spin = Some(self.spin == Some(false));
                self.say(if self.spin == Some(true) { "Turning until Space".into() } else { "Still until Space".into() });
            }
            Input::Key(Key::Char('+' | '=')) => self.goal_zoom = (self.goal_zoom * 0.85).max(0.2),
            Input::Key(Key::Char('-' | '_')) => self.goal_zoom = (self.goal_zoom / 0.85).min(4.0),
            Input::Key(Key::Char('r')) => {
                self.unfocus();
                self.camera.pitch = 0.32;
            }
            Input::Key(Key::Left) => self.camera.yaw -= 0.15,
            Input::Key(Key::Right) => self.camera.yaw += 0.15,
            Input::Key(Key::Up) => self.camera.pitch = (self.camera.pitch - 0.12).clamp(-1.3, 1.3),
            Input::Key(Key::Down) => self.camera.pitch = (self.camera.pitch + 0.12).clamp(-1.3, 1.3),
            Input::Key(Key::Enter) => {
                if let Some(index) = self.focus.or(self.hover) {
                    self.open(term, index);
                }
            }
            Input::Key(_) => {}
            Input::Focus(_) => {}
            Input::Wheel(_, _, direction) => self.goal_zoom = (self.goal_zoom * if direction > 0 { 0.88 } else { 1.0 / 0.88 }).clamp(0.2, 4.0),
            Input::Press(Button::Left, x, y) => self.drag = Some(Drag { from: (x, y), last: (x, y), moved: false }),
            Input::Press(..) => {}
            Input::Move(x, y, held) => {
                if let Some(drag) = self.drag.as_mut().filter(|_| held) {
                    if (x - drag.from.0).abs() + (y - drag.from.1).abs() > 4.0 {
                        drag.moved = true;
                    }
                    if drag.moved {
                        self.camera.yaw += (x - drag.last.0) * 0.006;
                        self.camera.pitch = (self.camera.pitch + (y - drag.last.1) * 0.006).clamp(-1.3, 1.3);
                    }
                    drag.last = (x, y);
                } else {
                    self.hover = if self.in_panel(x, y) { None } else { self.hit(x, y) };
                }
            }
            Input::Release(x, y) => {
                let click = self.drag.take().is_some_and(|drag| !drag.moved);
                if click && !self.in_panel(x, y) {
                    match self.hit(x, y) {
                        Some(index) if self.focus == Some(index) => self.open(term, index),
                        Some(index) => self.focus_on(index),
                        None => self.unfocus(),
                    }
                }
            }
        }
        true
    }

    /// Moves the camera and the layout on by `dt` seconds of wall time.
    fn step(&mut self, now: Instant, dt: f32) {
        if self.scene.settling() {
            let started = Instant::now();
            while self.scene.settling() && started.elapsed() < LAYOUT_BUDGET {
                self.scene.tick();
            }
            if let Some(focus) = self.focus {
                self.goal_target = self.scene.nodes[focus as usize].pos;
            }
        }
        if self.spinning(now) {
            self.camera.yaw += SPIN_SPEED * dt;
        }
        let k = (dt * 6.0).min(1.0);
        self.zoom += (self.goal_zoom - self.zoom) * k;
        for axis in 0..3 {
            self.camera.target[axis] += (self.goal_target[axis] - self.camera.target[axis]) * k;
        }
        self.camera.distance = self.scene.extent() * FRAME * self.zoom;
    }

    /// Draws the frame.
    pub fn draw(&mut self, now: Instant) {
        if self.status.as_ref().is_some_and(|(_, at)| now.duration_since(*at) > STATUS_FOR) {
            self.status = None;
        }
        let accent = self.palette.ansi[4];
        let look = Look {
            hover: self.hover,
            focus: self.focus,
            time: now.duration_since(self.started).as_secs_f32(),
            panel: self.panel.as_ref(),
            summary: &self.summary,
            status: self.status.as_ref().map(|(message, _)| message.as_str()),
            fg: self.palette.fg,
            bg: self.palette.bg,
            accent,
            fresh: self.fresh,
        };
        render::draw(&mut self.canvas, &self.scene, &self.camera, &look, &mut self.text);
    }

    pub fn rgb(&self) -> (&[u8], u32, u32) {
        (&self.canvas.rgb, self.canvas.width as u32, self.canvas.height as u32)
    }

    pub fn resize(&mut self, width: usize, height: usize) {
        self.canvas.resize(width, height, self.palette.bg);
    }

    /// For still pictures: turn, focus and hover without a terminal.
    pub fn pose(&mut self, yaw: f32, focus: Option<u32>, hover: Option<u32>) {
        self.camera.yaw = yaw;
        if let Some(focus) = focus {
            self.focus_on(focus);
            self.camera.target = self.goal_target;
            self.zoom = self.goal_zoom;
        }
        self.camera.distance = self.scene.extent() * FRAME * self.zoom;
        // Positions are known once drawn: hover needs a first frame.
        self.draw(Instant::now());
        self.hover = hover;
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// The interactive loop, until q.
    pub fn run(&mut self, term: &mut Term) -> std::io::Result<()> {
        let mut size = term.size();
        self.resize(size.width as usize, size.height as usize);
        let mut dirty = true;
        let mut next = Instant::now();
        let mut last = Instant::now();
        loop {
            let now = Instant::now();
            let moving = self.scene.settling() || self.spinning(now) || self.gliding() || self.status.is_some();
            let interval = Duration::from_millis(1000 / if self.drag.as_ref().is_some_and(|drag| drag.moved) { DRAG_FPS } else { SPIN_FPS });
            let wait = if dirty || moving { next.saturating_duration_since(now) } else { Duration::from_secs(1) };
            for input in term.input(wait)? {
                let before = (self.hover, self.focus, self.camera.yaw, self.camera.pitch, self.goal_zoom, self.spin);
                if !self.input(term, input) {
                    return Ok(());
                }
                dirty |= before != (self.hover, self.focus, self.camera.yaw, self.camera.pitch, self.goal_zoom, self.spin) || self.status.is_some();
            }
            let now_size = term.size();
            if now_size != size && now_size.width > 0 && now_size.height > 0 {
                size = now_size;
                self.resize(size.width as usize, size.height as usize);
                dirty = true;
            }
            let now = Instant::now();
            if (dirty || moving) && now >= next {
                let dt = now.duration_since(last).as_secs_f32().min(0.25);
                last = now;
                self.step(now, dt);
                self.draw(now);
                let (rgb, width, height) = self.rgb();
                let rgb = rgb.to_vec();
                term.show(&rgb, width, height)?;
                next = now + interval;
                dirty = false;
            } else if !moving && !dirty {
                last = now;
            }
        }
    }
}

/// The default notes folder: `~/notes`.
pub fn notes_dir() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("notes"), |home| Path::new(&home).join("notes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notes_body_reads_as_plain_lines() {
        let text = "#+title: Plan\n#+filetags: :x:\n\n* Goals\n:PROPERTIES:\n:ID: abc\n:END:\nSee [[denote:20261201T090000][the garden]] and [[https://example.com]].\n- one\n";
        assert_eq!(body(text), vec!["Goals", "See the garden and https://example.com.", "- one"]);
        assert_eq!(body("---\ntitle: x\n---\nHello\n"), vec!["Hello"]);
    }
}
