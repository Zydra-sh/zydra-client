// SPDX-License-Identifier: AGPL-3.0-only
//! Records the synthetic demo timeline the web player's smoke tests use
//! (frontend/tests/landing-demo; the site's /demo is a real recording, see
//! tests/kitty-harness/homedemo): a terminal and a browser window, two
//! branches, real VP9 video, about 1 MB in all.
//!
//! nix shell nixpkgs#ffmpeg -c cargo run --example landing_demo -- ../../frontend/tests/landing-demo/timeline
//!
//! Branch 1, "main" (2026-10-08 09:14:00Z, 42 s): `cargo test` fails, the
//! browser scrolls the docs and opens the pricing page (12-26 s), a commit,
//! a pin at 30 s,
//! then an agent run breaks the build. Branch 2, "retry", forks from the pin's snapshot
//! (requested at 38 s, so it restores 8 s earlier), recorded from 09:15:00Z:
//! the tests pass and the fix is committed.
//!
//! The browser's pixels are drawn here and encoded by ffmpeg's libvpx-vp9
//! with the spec's realtime settings, so the web player decodes real VP9.

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use zydra_timeline_format::store::{Store, StoreConfig};
use zydra_timeline_format::{
    Cell, Color, Fork, GitAction, Grid, Layout, LayoutOp, Marker, MarkerKind, PaneId, PixelRect, Rect, Screen,
    StreamInfo, StreamKind, VideoConfig, Window,
};

const SECOND: u64 = 1_000_000;
/// 2026-10-08T09:14:00Z.
const T0: u64 = 1_791_450_840 * SECOND;
const COLS: u16 = 128;
const ROWS: u16 = 36;
const CELL_W: u16 = 10;
const CELL_H: u16 = 20;
const TERM_COLS: u16 = 63;
const BROWSER_LEFT: u16 = 64;
const BROWSER_COLS: u16 = COLS - BROWSER_LEFT;
const VIDEO_W: u32 = BROWSER_COLS as u32 * CELL_W as u32;
const VIDEO_H: u32 = ROWS as u32 * CELL_H as u32;
const FPS: u64 = 10;

fn terminal_pane() -> PaneId {
    PaneId::parse("6f1c2d8e-3b4a-4c5d-9e7f-1a2b3c4d5e6f").unwrap()
}

/// The browser window.
fn browser_pane() -> PaneId {
    PaneId::parse("0f8fad5b-d9cb-469f-a165-70867728950e").unwrap()
}

fn layout(title: &str) -> Layout {
    Layout {
        screen: Screen { cols: COLS, rows: ROWS, cell_width: CELL_W, cell_height: CELL_H },
        windows: vec![
            Window {
                pane: terminal_pane(),
                rect: Rect { left: 0, top: 0, width: TERM_COLS, height: ROWS },
                title: "zsh ~/src/app".into(),
                app: "terminal".into(),
                ..Window::default()
            },
            Window {
                pane: browser_pane(),
                rect: Rect { left: BROWSER_LEFT.into(), top: 0, width: BROWSER_COLS, height: ROWS },
                title: title.into(),
                app: "browser".into(),
                ..Window::default()
            },
        ],
        focus: Some(terminal_pane()),
        attached: true,
        ..Layout::default()
    }
}

// ---- terminal -------------------------------------------------------------

#[derive(Clone)]
struct Line {
    text: String,
    color: Color,
    bold: bool,
}

/// A scrolling terminal: finished lines, then the prompt line being typed.
#[derive(Clone)]
struct Term {
    lines: Vec<Line>,
    input: Option<String>,
}

const PROMPT: &str = "~/src/app main $ ";

impl Term {
    fn grid(&self) -> Grid {
        let mut grid = Grid::blank(TERM_COLS, ROWS);
        let mut shown: Vec<Line> = self.lines.clone();
        if let Some(input) = &self.input {
            shown.push(Line { text: format!("{PROMPT}{input}"), color: Color::Default, bold: false });
        }
        let skip = shown.len().saturating_sub(usize::from(ROWS));
        for (row, line) in shown[skip..].iter().enumerate() {
            let prompt = line.text.starts_with(PROMPT);
            for (col, ch) in line.text.chars().take(usize::from(TERM_COLS)).enumerate() {
                let (fg, attrs) = if prompt && col < PROMPT.len() {
                    (if col < 9 { Color::Indexed(4) } else { Color::Indexed(5) }, 1)
                } else {
                    (line.color, u16::from(line.bold))
                };
                grid.cells[row * usize::from(TERM_COLS) + col] = Cell { text: ch.to_string(), fg, attrs, ..Cell::default() };
            }
        }
        if self.input.is_some() {
            let row = (shown.len() - skip - 1) as u16;
            let col = shown.last().map_or(0, |line| line.text.chars().count()).min(usize::from(TERM_COLS) - 1) as u16;
            grid.cursor = Some((row, col));
        }
        grid
    }
}

enum Event {
    Cells(Grid),
    Video(usize),
    Marker(Marker),
    Layout(Vec<LayoutOp>),
}

struct Script {
    term: Term,
    events: Vec<(u64, Event)>,
}

impl Script {
    fn new(term: Term, start: u64) -> Self {
        let mut script = Self { term, events: Vec::new() };
        script.snapshot(start);
        script
    }

    fn snapshot(&mut self, time: u64) {
        self.events.push((time, Event::Cells(self.term.grid())));
    }

    /// Types `text` at the prompt, 14 keys a second, then runs it.
    fn command(&mut self, time: u64, text: &str) -> u64 {
        let mut at = time;
        for (index, _) in text.char_indices().skip(1).chain([(text.len(), ' ')]) {
            self.term.input = Some(text[..index].to_owned());
            self.snapshot(at);
            at += SECOND / 14;
        }
        self.term.lines.push(Line { text: format!("{PROMPT}{text}"), color: Color::Default, bold: false });
        self.term.input = None;
        self.snapshot(at);
        self.marker(at, Some(terminal_pane()), MarkerKind::CommandStart { command: text.into() });
        at
    }

    fn print(&mut self, time: u64, text: &str, color: Color, bold: bool) {
        self.term.lines.push(Line { text: text.into(), color, bold });
        self.snapshot(time);
    }

    fn finish(&mut self, time: u64, command: &str, exit_code: i32) {
        self.term.input = Some(String::new());
        self.snapshot(time);
        self.marker(time, Some(terminal_pane()), MarkerKind::CommandEnd { command: command.into(), exit_code });
    }

    fn marker(&mut self, time: u64, pane: Option<PaneId>, kind: MarkerKind) {
        self.events.push((time, Event::Marker(Marker { time, pane, kind })));
    }

    fn layout(&mut self, time: u64, ops: Vec<LayoutOp>) {
        self.events.push((time, Event::Layout(ops)));
    }
}

fn cargo_test(script: &mut Script, start: u64, failing: bool) -> u64 {
    let command = "cargo test --offline";
    let mut at = script.command(start, command);
    for (index, name) in ["zydra-core", "zydra-store", "zydra-net", "zydra-app"].iter().enumerate() {
        at += SECOND * 3 / 10;
        script.print(at, &format!("   Compiling {name} v0.{index}.0 (~/src/app/{name})"), Color::Indexed(2), true);
    }
    at += SECOND / 2;
    script.print(at, "    Finished `test` profile in 3.21s", Color::Indexed(2), true);
    at += SECOND / 5;
    script.print(at, "     Running unittests src/lib.rs", Color::Default, false);
    for test in ["store::recovers_a_torn_tail", "net::reconnects_after_idle", "app::saves_on_exit"] {
        at += SECOND / 5;
        script.print(at, &format!("test {test} ... ok"), Color::Default, false);
    }
    at += SECOND / 4;
    if failing {
        script.print(at, "test net::flaky_timeout ... FAILED", Color::Indexed(1), true);
        at += SECOND / 5;
        script.print(at, "test result: FAILED. 41 passed; 1 failed", Color::Indexed(1), true);
        script.finish(at, command, 101);
    } else {
        script.print(at, "test net::flaky_timeout ... ok", Color::Default, false);
        at += SECOND / 5;
        script.print(at, "test result: ok. 42 passed; 0 failed", Color::Indexed(2), true);
        script.finish(at, command, 0);
    }
    at
}

// ---- browser pixels -------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Docs { scroll: u32 },
    Pricing,
}

struct Canvas(Vec<u8>);

impl Canvas {
    fn new(rgb: [u8; 3]) -> Self {
        Self(rgb.repeat((VIDEO_W * VIDEO_H) as usize))
    }

    fn fill(&mut self, x: i64, y: i64, w: i64, h: i64, rgb: [u8; 3]) {
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(VIDEO_W.into()), (y + h).min(VIDEO_H.into()));
        for row in y0..y1 {
            for col in x0..x1 {
                let at = ((row * i64::from(VIDEO_W) + col) * 3) as usize;
                self.0[at..at + 3].copy_from_slice(&rgb);
            }
        }
    }
}

const PAPER: [u8; 3] = [244, 235, 221];
const INK: [u8; 3] = [59, 42, 29];
const MUTED: [u8; 3] = [196, 178, 156];
const PURPLE: [u8; 3] = [71, 38, 140];
const CREMA: [u8; 3] = [169, 113, 58];

/// A page with a sticky header; text is drawn as bars of ink, like a page
/// seen from across the room.
fn draw(page: Page) -> Vec<u8> {
    let mut canvas = Canvas::new(PAPER);
    match page {
        Page::Docs { scroll } => {
            let mut y = 70 - i64::from(scroll);
            for block in 0..14i64 {
                canvas.fill(28, y, 260 + (block * 37) % 180, 16, if block % 4 == 0 { PURPLE } else { CREMA });
                y += 34;
                for line in 0..5i64 {
                    let width = 560 - ((block * 7 + line * 13) % 5) * 40 - if line == 4 { 220 } else { 0 };
                    canvas.fill(28, y, width, 9, MUTED);
                    y += 20;
                }
                if block % 3 == 1 {
                    canvas.fill(28, y + 6, 584, 92, [42, 31, 24]);
                    for line in 0..4i64 {
                        canvas.fill(44, y + 20 + line * 18, 180 + (line * 61) % 240, 8, [226, 205, 173]);
                    }
                    y += 118;
                }
                y += 24;
            }
        }
        Page::Pricing => {
            canvas.fill(28, 90, 320, 22, PURPLE);
            canvas.fill(28, 130, 480, 9, MUTED);
            for card in 0..3i64 {
                let x = 28 + card * 198;
                canvas.fill(x, 180, 186, 300, if card == 2 { [230, 214, 246] } else { [236, 224, 206] });
                canvas.fill(x + 16, 200, 90, 14, INK);
                canvas.fill(x + 16, 236, 60, 28, PURPLE);
                for line in 0..4i64 {
                    canvas.fill(x + 16, 290 + line * 26, 130 - line * 12, 8, MUTED);
                }
            }
        }
    }
    canvas.fill(0, 0, VIDEO_W.into(), 48, [26, 19, 16]);
    canvas.fill(20, 17, 110, 14, [236, 219, 196]);
    canvas.fill(VIDEO_W as i64 - 200, 18, 50, 12, MUTED);
    canvas.fill(VIDEO_W as i64 - 130, 18, 50, 12, MUTED);
    canvas.fill(VIDEO_W as i64 - 60, 18, 36, 12, [195, 170, 247]);
    canvas.0
}

/// Encodes the frames with libvpx-vp9 (the spec's realtime settings), keys
/// at `keys` (frame indices). Returns one VP9 frame per input frame.
fn encode(frames: &[Vec<u8>], keys: &[usize]) -> Vec<Vec<u8>> {
    let force = keys.iter().map(|index| format!("eq(n,{index})")).collect::<Vec<_>>().join("+");
    let mut child = Command::new("ffmpeg")
        .args(["-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s"])
        .arg(format!("{VIDEO_W}x{VIDEO_H}"))
        .args(["-r", &FPS.to_string(), "-i", "-", "-c:v", "libvpx-vp9", "-pix_fmt", "yuv420p"])
        .args(["-deadline", "realtime", "-cpu-used", "8", "-tune-content", "screen", "-crf", "34", "-b:v", "0"])
        .args(["-row-mt", "0", "-tile-columns", "0", "-frame-parallel", "0", "-lag-in-frames", "0", "-auto-alt-ref", "0"])
        .args(["-threads", "1", "-g", "100000", "-force_key_frames"])
        .arg(format!("expr:{force}"))
        .args(["-f", "ivf", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("ffmpeg with libvpx-vp9 in PATH (nix shell nixpkgs#ffmpeg)");
    let mut stdin = child.stdin.take().unwrap();
    let input: Vec<u8> = frames.concat();
    let writer = std::thread::spawn(move || stdin.write_all(&input));
    let mut ivf = Vec::new();
    child.stdout.take().unwrap().read_to_end(&mut ivf).unwrap();
    writer.join().unwrap().unwrap();
    assert!(child.wait().unwrap().success(), "ffmpeg failed");
    // IVF: 32-byte file header, then per frame a 12-byte header (size, pts).
    let mut out = Vec::new();
    let mut at = usize::from(u16::from_le_bytes([ivf[6], ivf[7]]));
    while at + 12 <= ivf.len() {
        let size = u32::from_le_bytes(ivf[at..at + 4].try_into().unwrap()) as usize;
        out.push(ivf[at + 12..at + 12 + size].to_vec());
        at += 12 + size;
    }
    assert_eq!(out.len(), frames.len(), "one VP9 frame per input frame");
    out
}

/// VP9 profile 0 uncompressed header: show_existing_frame bit 3, frame_type bit 2 (0 = key).
fn is_key(frame: &[u8]) -> bool {
    frame[0] & 0x0c == 0
}

struct Video {
    times: Vec<u64>,
    frames: Vec<Vec<u8>>,
}

/// Browser frames for one segment: a frame whenever the page changes, a
/// key first and then after 10 s of activity.
fn video(pages: &[(u64, Page)]) -> Video {
    let mut times = Vec::new();
    let mut pixels = Vec::new();
    let mut keys = Vec::new();
    let mut last_key = None;
    let mut previous = None;
    for &(time, page) in pages {
        if previous == Some(page) {
            continue;
        }
        if last_key.is_none_or(|key| time >= key + 10 * SECOND) {
            keys.push(times.len());
            last_key = Some(time);
        }
        times.push(time);
        pixels.push(draw(page));
        previous = Some(page);
    }
    let frames = encode(&pixels, &keys);
    for (index, frame) in frames.iter().enumerate() {
        assert_eq!(is_key(frame), keys.contains(&index), "frame {index} key flag");
    }
    Video { times, frames }
}

fn scroll(pages: &mut Vec<(u64, Page)>, from: u64, seconds: u64, start: u32) -> u32 {
    let frames = seconds * FPS;
    for frame in 0..=frames {
        pages.push((from + frame * SECOND / FPS, Page::Docs { scroll: start + frame as u32 * 24 }));
    }
    start + frames as u32 * 24
}

fn record(store: &mut Store, branch: u64, start: u64, end: u64, title: &str, mut script: Script, video: Video) {
    for (index, time) in video.times.iter().enumerate() {
        script.events.push((*time, Event::Video(index)));
    }
    script.events.sort_by_key(|(time, _)| *time);
    let writer = store.begin_segment(branch, start, layout(title)).unwrap();
    let cells = writer.start_stream(start, StreamInfo { pane: Some(terminal_pane()), kind: StreamKind::Cells }).unwrap();
    let config = VideoConfig {
        codec: "vp09.00.40.08".into(),
        coded_width: VIDEO_W,
        coded_height: VIDEO_H,
        region: PixelRect { x: 0, y: 0, width: VIDEO_W, height: VIDEO_H },
        description: Vec::new(),
    };
    let stream = writer.start_stream(start, StreamInfo { pane: Some(browser_pane()), kind: StreamKind::Video(config) }).unwrap();
    for (time, event) in &script.events {
        match event {
            Event::Cells(grid) => writer.cells(*time, cells, grid).unwrap(),
            Event::Video(index) => {
                let frame = &video.frames[*index];
                writer.video_frame(*time, stream, is_key(frame), frame).unwrap();
            }
            Event::Marker(marker) => writer.marker(marker).unwrap(),
            Event::Layout(ops) => writer.layout_ops(*time, ops).unwrap(),
        }
    }
    store.seal(end).unwrap();
}

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("usage: landing_demo OUT_DIR"));
    assert!(!dir.join("tree.ztl").exists(), "{} already holds a timeline", dir.display());
    let mut store = Store::open(&dir, StoreConfig::default()).unwrap();
    let s = |seconds: f64| T0 + (seconds * SECOND as f64) as u64;

    // Branch 1, main.
    let main = store.create_branch(T0, None, "main").unwrap();
    let mut script = Script::new(Term { lines: vec![], input: Some(String::new()) }, T0);
    script.marker(T0, None, MarkerKind::SnapshotTick { snapshot: "snap-091400".into() });
    cargo_test(&mut script, s(0.6), true);
    script.marker(s(8.0), Some(browser_pane()), MarkerKind::Pin { label: "docs: timeline".into() });
    script.layout(s(12.0), vec![LayoutOp::Focus(Some(browser_pane())), LayoutOp::Title(browser_pane(), "Pricing · Zydra".into())]);
    script.marker(s(14.0), None, MarkerKind::Notification { app: "cargo".into(), summary: "Tests failed".into(), body: "net::flaky_timeout".into() });
    script.marker(s(20.0), None, MarkerKind::SnapshotTick { snapshot: "snap-091420".into() });
    script.layout(s(21.0), vec![LayoutOp::Focus(Some(terminal_pane()))]);
    let at = script.command(s(21.2), "git commit -am \"Mark the flaky test\"");
    script.print(at + SECOND / 3, "[main 4be1c2a] Mark the flaky test", Color::Default, false);
    script.print(at + SECOND / 3, " 1 file changed, 1 insertion(+)", Color::Default, false);
    script.finish(at + SECOND / 2, "git commit -am \"Mark the flaky test\"", 0);
    script.marker(at + SECOND / 2, Some(terminal_pane()), MarkerKind::Git {
        repo: "~/src/app".into(),
        action: GitAction::Commit,
        reference: "main".into(),
        commit: "4be1c2a9f0".into(),
        summary: "Mark the flaky test".into(),
    });
    script.layout(s(26.0), vec![LayoutOp::Title(browser_pane(), "Timeline · Zydra docs".into())]);
    // A pin takes a snapshot at the same instant.
    script.marker(s(30.0), None, MarkerKind::Pin { label: "before the agent run".into() });
    script.marker(s(30.0), None, MarkerKind::SnapshotTick { snapshot: "snap-091430".into() });
    let agent = "agent --fix \"make the flaky test pass\"";
    let mut at = script.command(s(30.4), agent);
    for line in ["agent: reading tests/net.rs", "agent: rewriting src/net.rs (timeouts)", "agent: removing retry loop", "agent: done, 3 files changed"] {
        at += SECOND * 7 / 10;
        script.print(at, line, Color::Indexed(6), false);
    }
    script.finish(at + SECOND / 5, agent, 0);
    let mut at = script.command(at + SECOND / 2, "cargo build");
    at += SECOND;
    script.print(at, "error[E0425]: cannot find value `retry` in this scope", Color::Indexed(1), true);
    script.print(at, "  --> src/net.rs:88:17", Color::Indexed(4), false);
    script.print(at + SECOND / 5, "error: could not compile `zydra-net`", Color::Indexed(1), true);
    script.finish(at + SECOND / 5, "cargo build", 101);
    let mut pages = vec![(T0, Page::Docs { scroll: 0 })];
    let end = scroll(&mut pages, s(8.0), 4, 0);
    pages.push((s(12.0), Page::Pricing));
    pages.push((s(26.0), Page::Docs { scroll: end }));
    scroll(&mut pages, s(27.0), 3, end);
    let main_video = video(&pages);
    record(&mut store, main, T0, s(42.0), "Timeline · Zydra docs", script, main_video);

    // Branch 2, retry: restored from the pin at 30 s, requested at 38 s.
    let retry_start = s(60.0);
    let fork = Fork { parent: main, at: s(30.0), requested: s(38.0), snapshot: "snap-091430".into() };
    let retry = store.create_branch(retry_start, Some(fork), "retry").unwrap();
    // The restored VM shows the terminal as it was at the pin.
    let mut restored = Script::new(Term { lines: vec![], input: Some(String::new()) }, T0);
    cargo_test(&mut restored, s(0.6), true);
    let at = restored.command(s(21.2), "git commit -am \"Mark the flaky test\"");
    restored.print(at, "[main 4be1c2a] Mark the flaky test", Color::Default, false);
    restored.print(at, " 1 file changed, 1 insertion(+)", Color::Default, false);
    restored.finish(at, "", 0);
    let mut script = Script::new(restored.term.clone(), retry_start);
    script.marker(retry_start, None, MarkerKind::Notification {
        app: "zydra".into(),
        summary: "Restored 09:14:30".into(),
        body: "8 s earlier than requested".into(),
    });
    let at = cargo_test(&mut script, s(61.0), false);
    let commit = "git commit -am \"Fix the flaky test\"";
    let at = script.command(at + SECOND, commit);
    script.print(at + SECOND / 3, "[main 9d03e7b] Fix the flaky test", Color::Default, false);
    script.finish(at + SECOND / 2, commit, 0);
    script.marker(at + SECOND / 2, Some(terminal_pane()), MarkerKind::Git {
        repo: "~/src/app".into(),
        action: GitAction::Commit,
        reference: "main".into(),
        commit: "9d03e7b5a1".into(),
        summary: "Fix the flaky test".into(),
    });
    script.marker(at + SECOND, None, MarkerKind::Notification { app: "cargo".into(), summary: "Tests passed".into(), body: "42 passed".into() });
    let mut pages = vec![(retry_start, Page::Docs { scroll: 168 })];
    scroll(&mut pages, s(70.0), 3, 168);
    let retry_video = video(&pages);
    record(&mut store, retry, retry_start, s(75.0), "Timeline · Zydra docs", script, retry_video);

    let total: u64 = walk(&dir);
    println!("{}: {} bytes", dir.display(), total);
}

fn walk(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() { walk(&entry.path()) } else { entry.metadata().unwrap().len() }
        })
        .sum()
}
