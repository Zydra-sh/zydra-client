// SPDX-License-Identifier: AGPL-3.0-only
//! The Kitty presenter and the paint layers on a scripted server stream:
//! the stream goes through `zydra_proto::client::Session` as the app feeds
//! it, the frame's cells and hit map are laid out as the renderer lays them
//! out (windows, panes, panels), `paint.rs` adds the images, and the Kitty
//! presenter's output is parsed back into its APC commands. Checked: uploads,
//! placements and their z order, a move that sends no pixels, damage as a
//! frame edit, a menu over a pixel window, deletes when a window closes,
//! Unicode placeholders, the Tiling chrome, and images that wait for room
//! while the text goes out. Owner: outcome 7.
//!
//! The modules under test are the binary's own files, compiled into this
//! test (the crate has no library), beside the presenter trait as
//! `src/present/mod.rs` declares it.

#[allow(dead_code)]
#[path = "../src/frame.rs"]
mod frame;
#[allow(dead_code)]
#[path = "../src/paint.rs"]
mod paint;
#[allow(dead_code)]
#[path = "../src/present/kitty.rs"]
mod kitty;
#[allow(dead_code)]
#[path = "../src/surfaces.rs"]
mod surfaces;
#[allow(dead_code)]
#[path = "../src/shared.rs"]
mod shared;
#[allow(dead_code)]
#[path = "../src/wallpaper.rs"]
mod wallpaper;
#[allow(dead_code)]
#[path = "../src/qr.rs"]
mod qr;
#[allow(dead_code)]
#[path = "../src/local/links.rs"]
pub mod links;
mod local {
    pub use super::links;
}
#[allow(dead_code)]
#[path = "../src/render/slide.rs"]
mod slide;
#[allow(dead_code)]
#[path = "../src/writer.rs"]
mod writer;
/// `--log` lines (`src/session.rs`, which the presenter writes its fence
/// and tile timings to): none in this test.
mod session {
    pub fn log(_line: impl std::fmt::Display) {}
}
#[path = "../src/render/gaps.rs"]
mod gaps;
#[path = "../src/render/empty.rs"]
mod empty;
#[allow(dead_code)]
#[path = "../src/render/overview.rs"]
mod overview;
#[allow(dead_code)]
#[path = "../src/render/theme.rs"]
mod theme;
mod render {
    pub(crate) use super::empty;
    pub(crate) use super::gaps;
    pub(crate) use super::gaps::gap_under;
    pub(crate) use super::overview;
    pub(crate) use super::slide;
    pub(crate) use super::theme::Colors;
}

/// The presenter trait as `src/present/mod.rs` declares it (`kitty.rs`
/// names it as `super::Presenter`), with the pacing hooks the Kitty tier
/// needs from the app (`wrote`, `pending`, `clear`, `shown`) as default
/// methods.
pub trait Presenter {
    fn present(&mut self, frame: &Frame, images: &mut ImageStore, out: &mut Vec<u8>);
    fn invalidate(&mut self);
    fn wrote(&mut self, _bytes: usize, _took: Duration) {}
    fn pending(&self) -> bool {
        false
    }
    fn redraw_at(&self) -> Option<std::time::Instant> {
        None
    }
    fn clear(&mut self, _out: &mut Vec<u8>) {}
    fn shown(&mut self, _frame: &Frame) -> Vec<(frame::WindowKey, u64)> {
        Vec::new()
    }
}

use std::collections::BTreeMap;
use std::time::Duration;

use frame::{Cell, CellText, DEFAULT_BG, Frame, Hit, ImageKey, ImageSource, ImageStore, Mark, Placement, Rgb, SourceId, z};
use kitty::{KittyPresenter, Options, UNDER_CELLS_Z};
use paint::{Painter, Tiles};
use surfaces::Surfaces;
use zydra_proto::control::{DeviceKind, Hello, Limits, Welcome};
use zydra_proto::cosmoja::{
    Cosmoja, CosmojaOp, CosmojaSnapshot, CosmojaWindow, Dock, DockItem, DockKind, Geometry, Layout, LayoutMode, TopBar, Wallpaper, WindowState,
};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Chrome, Content, Panel, Place, Rich, RichSnapshot, SceneDelta, SceneOp, SceneSnapshot, Theme, Window};
use zydra_proto::tile::{Damage, TileFormat};
use zydra_proto::{Capability, Control, Framing, Message, PixelRect, Rect, Row, Run, Scene, Screen, Session, Style, Tile};

const SCREEN: Screen = Screen { cols: 100, rows: 30, cell_width: 9, cell_height: 18 };
/// The one source the test client shows.
const SOURCE: SourceId = SourceId(0);
const TERMINAL: u32 = 1;
const BROWSER: u32 = 2;
const PANE: u32 = 10;
const MENU: u32 = 7;
/// The browser's surface in pixels.
const SURFACE: (u32, u32) = (200, 120);
const OFFERED: [Capability; 3] = [Capability::RICH_SCENE, Capability::PANEL_MODEL, Capability::COSMOJA];

fn theme() -> Theme {
    Theme { foreground: [220, 220, 220], background: [20, 22, 30], palette: [[128; 3]; 16], accents: vec![[90, 140, 250]], ..Theme::default() }
}

fn png(width: u32, height: u32, shade: u8) -> Vec<u8> {
    let rgba: Vec<u8> = (0..width * height).flat_map(|index| [shade, (index % 251) as u8, 255 - shade, 255]).collect();
    paint::encode_rgba(&rgba, width, height).unwrap()
}

fn damage(commit: u64, keyframe: bool, rect: PixelRect, data: Vec<u8>) -> Message {
    Message::Tile(Tile::Damage(Damage { window: BROWSER, commit, keyframe, last: true, width: SURFACE.0, height: SURFACE.1, rect, format: TileFormat::Png, data }))
}

fn row(text: &str) -> Row {
    Row { runs: vec![Run { style: Style::default(), text: text.into(), cols: text.chars().count() as u16, link: 0 }], wrapped: false }
}

fn window(handle: u32, title: &str, rect: Rect, content: Content) -> Window {
    Window { handle, id: format!("w{handle}"), app: "app".into(), title: title.into(), place: Place { rect, ..Place::default() }, flags: 0, content }
}

/// A Cosmoja window's frame and its content rect under the title bar.
fn cosmoja_window(handle: u32, frame: Rect, z: u32) -> CosmojaWindow {
    CosmojaWindow { handle, geometry: Geometry::default(), frame, z, state: WindowState::NORMAL, group: 0, icon: 0 }
}

fn content(frame: Rect) -> Rect {
    Rect { left: frame.left, top: frame.top + 1, width: frame.width, height: frame.height - 1 }
}

const TERMINAL_FRAME: Rect = Rect { left: 4, top: 3, width: 60, height: 18 };
const BROWSER_FRAME: Rect = Rect { left: 30, top: 8, width: 50, height: 16 };
const MOVED_FRAME: Rect = Rect { left: 20, top: 6, width: 50, height: 16 };
const MENU_RECT: Rect = Rect { left: 40, top: 10, width: 20, height: 6 };

fn cosmoja_snapshot() -> Message {
    Message::Scene(Scene::CosmojaSnapshot(cosmoja_parts()))
}

/// The Cosmoja desktop of [`cosmoja_snapshot`], for a test to change.
fn cosmoja_parts() -> CosmojaSnapshot {
    let scene = SceneSnapshot {
        revision: 1,
        screen: SCREEN,
        theme: theme(),
        windows: vec![window(TERMINAL, "shell", content(TERMINAL_FRAME), Content::Cells { pane: PANE })],
        focus: Some(TERMINAL),
        ..SceneSnapshot::default()
    };
    let cosmoja = Cosmoja {
        layout: Layout {
            mode: LayoutMode::COSMOJA,
            work_area: Rect { left: 0, top: 1, width: 100, height: 27 },
            wallpaper: Wallpaper { id: String::new(), dark: true, image: 0 },
            ..Layout::default()
        },
        windows: vec![cosmoja_window(TERMINAL, TERMINAL_FRAME, 0)],
        top_bar: TopBar { app: "Terminal".into(), items: Vec::new() },
        dock: Dock {
            items: vec![
                DockItem { id: 1, kind: DockKind::APP, window: TERMINAL, title: "Terminal".into(), running: true, focused: true, ..DockItem::default() },
                DockItem { id: 2, kind: DockKind::LAUNCHER, title: "Launch".into(), ..DockItem::default() },
            ],
        },
        snap: None,
    };
    CosmojaSnapshot { scene, rich: Rich::default(), cosmoja, picture: None }
}

fn delta(revision: u64, ops: Vec<SceneOp>) -> Message {
    Message::Scene(Scene::Delta(SceneDelta { revision, ops }))
}

fn menu() -> Panel {
    Panel {
        id: MENU,
        rect: MENU_RECT,
        rows: vec![row(""), row("  New window"), row("  Settings"), row("  Close"), row(""), row("")],
        glass: true,
        ..Panel::default()
    }
}

/// A session past its Welcome, and the client's whole pipeline after it,
/// as the app runs it: commits into the store (`surfaces.rs`) and the
/// log, the renderer's frame, the paint layers, the presenter.
struct Client {
    session: Session,
    surfaces: Surfaces,
    tiles: Tiles,
    painter: Painter,
    presenter: KittyPresenter,
    images: ImageStore,
    /// The mask the layout gives pictures (`Placement::rounded`).
    rounded: Option<u8>,
    /// The pointer's cell, and hit areas the layout adds (a title bar
    /// button, a dock item) for it.
    pointer: Option<(u16, u16)>,
    hits: Vec<(Rect, Hit)>,
    /// Marks the layout adds, as the renderer adds a panel's graphics.
    marks: Vec<Mark>,
}

impl Client {
    fn new(options: Options) -> Self {
        let mut session = Session::new(Framing::Stream);
        let hello = Hello { protocol: 1, client: "zydra".into(), version: "test".into(), device: DeviceKind::DESKTOP, viewer: SCREEN, capabilities: OFFERED.into() };
        session.encode(Message::Control(Control::Hello(hello))).unwrap();
        let limits = Limits { max_frame: 4 << 20, max_client_frame: 64 << 10, max_text: 32 << 10, credit: 64 << 20, history_page: 1000 };
        let welcome = Welcome { protocol: 1, viewer: 1, capabilities: OFFERED.into(), limits };
        let events = session.feed(&frames(&[Message::Control(Control::Welcome(welcome))])).unwrap();
        assert!(events.welcome.is_some());
        let tiles = Tiles::default();
        let presenter = KittyPresenter::new(options, Some(tiles.clone()));
        Self { session, surfaces: Surfaces::default(), tiles, painter: Painter::default(), presenter, images: ImageStore::default(), rounded: None, pointer: None, hits: Vec::new(), marks: Vec::new() }
    }

    /// Feeds one server write and draws the frame after it: the output.
    fn step(&mut self, messages: &[Message]) -> Output {
        let events = self.session.feed(&frames(messages)).unwrap();
        assert!(events.error.is_none(), "{:?}", events.error);
        self.surfaces.apply(SOURCE, &events.tiles, &mut self.images);
        self.tiles.commits(SOURCE, &events.tiles, &mut self.images);
        self.draw()
    }

    fn draw(&mut self) -> Output {
        let mut frame = layout(self.session.mirror(), self.rounded);
        for (rect, hit) in &self.hits {
            frame.hits.push(*rect, *hit);
        }
        frame.marks.extend(self.marks.iter().cloned());
        self.painter.paint(&mut frame, SOURCE, self.session.mirror(), &render::slide::Slides::default(), None, self.pointer, None, &mut self.images);
        assert_eq!(self.painter.take_error(), None);
        let mut out = Vec::new();
        self.presenter.present(&frame, &mut self.images, &mut out);
        Output::parse(&out)
    }
}

fn frames(messages: &[Message]) -> Vec<u8> {
    let mut out = Vec::new();
    for message in messages {
        message.encode(&mut out).unwrap();
    }
    out
}

/// The renderer's wallpaper fill and a pixel window's fill: colours of
/// their own, as `render::Colors` mixes them.
const WALLPAPER: Rgb = Rgb { r: 40, g: 50, b: 80 };
const PIXEL_FILL: Rgb = Rgb { r: 45, g: 47, b: 55 };

/// The frame's cells, hits and pictures as the renderer lays them out
/// with `painted`: the wallpaper's fill, the windows back to front with
/// their title rows and contents (a pane's rows, a pixel window's fill
/// showing what lies under the cells and its picture there, at
/// `z::PICTURE` under `ImageKey::tile` with the mask `rounded`), each
/// panel's rows over a fill in the theme's background.
fn layout(mirror: &Mirror, rounded: Option<u8>) -> Frame {
    let scene = mirror.scene().expect("a scene");
    let [r, g, b] = scene.theme.background;
    let background = Rgb { r, g, b };
    let [r, g, b] = scene.theme.foreground;
    let foreground = Rgb { r, g, b };
    let mut frame = Frame::new(SCREEN, &Cell::blank(foreground, background));
    let cosmoja = mirror.cosmoja();
    if let Some(cosmoja) = cosmoja {
        frame.fill(cosmoja.layout.work_area, &Cell::blank(foreground, WALLPAPER));
    }
    // Back to front: by Cosmoja's z, else in the scene's order.
    let mut ordered: Vec<(u32, &Window, Rect)> = scene
        .windows
        .iter()
        .map(|window| match cosmoja.and_then(|cosmoja| cosmoja.windows.iter().find(|place| place.handle == window.handle)) {
            Some(place) => (place.z, window, place.frame),
            None => (0, window, window.place.chrome.map_or(window.place.rect, |chrome| chrome.tile)),
        })
        .collect();
    ordered.sort_by_key(|(z, ..)| *z);
    for (_, window, outer) in ordered {
        frame.fill(outer, &Cell::blank(foreground, background));
        let rect = window.place.rect;
        match window.content {
            Content::Cells { pane } => {
                frame.hits.push(rect, Hit::Pane { source: SOURCE, window: window.handle, pane });
                write(&mut frame, rect.left, rect.top, "$ echo hi", foreground, background);
            }
            _ => {
                frame.fill(rect, &Cell::blank(foreground, PIXEL_FILL));
                if let Some(commit) = mirror.tile(window.handle).and_then(|tile| tile.last_commit()) {
                    frame.fill(rect, &Cell { attrs: DEFAULT_BG, ..Cell::blank(foreground, PIXEL_FILL) });
                    let source = ImageSource::Tile { source: SOURCE, window: window.handle, commit };
                    frame.images.push(Placement { key: ImageKey::tile(SOURCE, window.handle, commit), cells: rect, z: z::PICTURE, source, rounded });
                }
                frame.hits.push(rect, Hit::Window { source: SOURCE, window: window.handle });
            }
        }
    }
    for panel in &scene.panels {
        frame.fill(panel.rect, &Cell::blank(foreground, background));
        frame.panels.push((panel.id, panel.rect));
        for (index, row) in panel.rows.iter().enumerate() {
            let text: String = row.runs.iter().map(|run| run.text.as_str()).collect();
            write(&mut frame, panel.rect.left, panel.rect.top + index as i32, &text, foreground, background);
        }
        frame.hits.push(panel.rect, Hit::Panel { panel: panel.id, action: None });
    }
    frame
}

fn write(frame: &mut Frame, left: i32, top: i32, text: &str, fg: Rgb, bg: Rgb) {
    for (index, char) in text.chars().enumerate() {
        if let Some(cell) = frame.cell_mut(left + index as i32, top) {
            *cell = Cell { text: CellText::new(&char.to_string()), fg, bg, attrs: 0, link: None };
        }
    }
}

/// One Kitty graphics command, its chunks joined.
#[derive(Clone, Debug)]
struct Command {
    keys: BTreeMap<String, String>,
    payload: Vec<u8>,
    /// The cursor's cell (row, column) from the last CUP before it.
    at: Option<(u16, u16)>,
}

impl Command {
    fn key(&self, key: &str) -> Option<&str> {
        self.keys.get(key).map(String::as_str)
    }

    fn number(&self, key: &str) -> i64 {
        self.key(key).unwrap_or_else(|| panic!("{key} in {self:?}")).parse().unwrap()
    }

    fn action(&self) -> &str {
        self.key("a").unwrap_or("t")
    }
}

/// A presenter's output: its graphics commands and the text around them.
struct Output {
    raw: Vec<u8>,
    commands: Vec<Command>,
    /// The bytes outside APC commands.
    text: Vec<u8>,
}

impl Output {
    fn parse(raw: &[u8]) -> Self {
        let mut commands: Vec<Command> = Vec::new();
        let mut text = Vec::new();
        let mut at = None;
        let mut continuing = false;
        let mut index = 0;
        while index < raw.len() {
            if raw[index..].starts_with(b"\x1b_G") {
                let end = index + find(&raw[index..], b"\x1b\\").expect("an APC ends");
                let body = &raw[index + 3..end];
                let (control, data) = match body.iter().position(|byte| *byte == b';') {
                    Some(semicolon) => (&body[..semicolon], &body[semicolon + 1..]),
                    None => (body, &[][..]),
                };
                let keys: BTreeMap<String, String> = std::str::from_utf8(control)
                    .unwrap()
                    .split(',')
                    .filter(|pair| !pair.is_empty())
                    .map(|pair| {
                        let (key, value) = pair.split_once('=').expect("key=value");
                        (key.to_owned(), value.to_owned())
                    })
                    .collect();
                let more = keys.get("m").is_some_and(|more| more == "1");
                if continuing {
                    let last = commands.last_mut().expect("a first chunk");
                    last.payload.extend(base64(data));
                } else {
                    commands.push(Command { keys, payload: base64(data), at });
                }
                continuing = more;
                index = end + 2;
                continue;
            }
            if raw[index..].starts_with(b"\x1b[") {
                let end = index + 2 + raw[index + 2..].iter().position(|byte| byte.is_ascii_alphabetic()).unwrap();
                if raw[end] == b'H' {
                    let params = std::str::from_utf8(&raw[index + 2..end]).unwrap();
                    let (row, col) = params.split_once(';').unwrap_or(("1", "1"));
                    at = Some((row.parse::<u16>().unwrap() - 1, col.parse::<u16>().unwrap() - 1));
                }
                text.extend_from_slice(&raw[index..=end]);
                index = end + 1;
                continue;
            }
            text.push(raw[index]);
            index += 1;
        }
        Self { raw: raw.to_vec(), commands, text }
    }

    fn actions(&self, action: &str) -> Vec<&Command> {
        self.commands.iter().filter(|command| command.action() == action).collect()
    }

    fn uploads(&self) -> Vec<&Command> {
        self.actions("t")
    }

    /// The placement of image `id`.
    fn placement(&self, id: i64) -> Option<&Command> {
        self.actions("p").into_iter().find(|command| command.number("i") == id)
    }

    fn deleted(&self, id: i64) -> bool {
        self.actions("d").iter().any(|command| command.key("d") == Some("I") && command.number("i") == id)
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn base64(data: &[u8]) -> Vec<u8> {
    let value = |byte: u8| match byte {
        b'A'..=b'Z' => byte - b'A',
        b'a'..=b'z' => byte - b'a' + 26,
        b'0'..=b'9' => byte - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => panic!("not base64: {byte}"),
    };
    let mut out = Vec::new();
    for chunk in data.chunks(4) {
        let digits: Vec<u8> = chunk.iter().copied().filter(|byte| *byte != b'=').map(value).collect();
        let bits = digits.iter().fold(0_u32, |bits, digit| bits << 6 | u32::from(*digit)) << (6 * (4 - digits.len()));
        out.extend_from_slice(&bits.to_be_bytes()[1..digits.len()]);
    }
    out
}

/// The z of each image placed so far, by id.
#[derive(Default)]
struct Stack(BTreeMap<i64, i64>);

impl Stack {
    fn note(&mut self, output: &Output) {
        for command in output.actions("p") {
            if command.key("U").is_none() {
                self.0.insert(command.number("i"), command.number("z"));
            }
        }
    }

    fn z(&self, id: i64) -> i64 {
        self.0[&id]
    }
}

/// A Cosmoja desktop: a terminal opens; a browser (a pixel window) opens,
/// moves, takes damage; a menu opens over it; it closes.
#[test]
fn a_pixel_window_opens_moves_takes_damage_hides_under_a_menu_and_closes() {
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
    let mut stack = Stack::default();

    // The desktop: wallpaper, the terminal's image, the top bar, the dock.
    let first = client.step(&[cosmoja_snapshot()]);
    assert_eq!(first.uploads().len(), 4, "wallpaper, window, top bar, dock");
    assert!(first.uploads().iter().all(|upload| upload.key("f") == Some("100") && upload.key("q") == Some("2")));
    assert_eq!(first.actions("p").len(), 4);
    stack.note(&first);
    let zs: Vec<i64> = stack.0.values().copied().collect();
    assert!(zs.iter().all(|z| *z < i64::from(UNDER_CELLS_Z)), "every image under the cells' backgrounds: {zs:?}");
    let wallpaper = *stack.0.iter().min_by_key(|(_, z)| **z).unwrap().0;
    assert_eq!(first.placement(wallpaper).unwrap().at, Some((0, 0)));
    assert_eq!((first.placement(wallpaper).unwrap().number("c"), first.placement(wallpaper).unwrap().number("r")), (100, 30));
    first.placement_at_window(TERMINAL_FRAME);
    // The text went first, in one synchronized update, and the cells the
    // images show through keep the default background.
    assert!(first.raw.starts_with(b"\x1b[?2026h"));
    assert!(contains(&first.text, b"$ echo hi"));
    assert!(contains(&first.text, b";49m"));

    // The browser opens over the terminal: its window image and the
    // keyframe as it came.
    let keyframe = png(SURFACE.0, SURFACE.1, 40);
    let opened = client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
            SceneOp::Focus(Some(BROWSER)),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, keyframe.clone()),
    ]);
    stack.note(&opened);
    let tile = opened.uploads().into_iter().find(|upload| upload.payload == keyframe).expect("the keyframe sent as it came").number("i");
    let tile_place = opened.placement(tile).unwrap();
    assert_eq!(tile_place.at, Some((9, 30)), "over the browser's content");
    assert_eq!((tile_place.number("c"), tile_place.number("r")), (50, 15));
    let browser_image = opened.placement_at_window(BROWSER_FRAME);
    // Focus moved: both windows' images are drawn again, the terminal's
    // unfocused.
    let terminal_image = opened.placement_at_window(TERMINAL_FRAME);
    assert!(stack.z(terminal_image) < stack.z(browser_image), "the browser is in front");
    assert!(stack.z(browser_image) < stack.z(tile), "its picture over its own image");
    assert!(stack.z(tile) < stack.z(first.dock_or_bar(&stack, wallpaper)), "under the bars");
    assert!(stack.z(wallpaper) < stack.z(terminal_image));

    // It moves: placed again, no pixels sent.
    let moved = client.step(&[delta(3, vec![
        SceneOp::Place { window: BROWSER, place: Place { rect: content(MOVED_FRAME), ..Place::default() } },
        SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, MOVED_FRAME, 1))),
    ])]);
    stack.note(&moved);
    assert!(moved.uploads().is_empty() && moved.actions("f").is_empty(), "a move sends no pixels");
    assert_eq!(moved.placement(tile).unwrap().at, Some((7, 20)));
    assert!(moved.placement(browser_image).is_some(), "its window image placed again");
    assert!(moved.placement(terminal_image).is_none(), "the terminal stays");

    // Damage: one frame edit onto the window's image, nothing else.
    let patch = png(16, 16, 200);
    let damaged = client.step(&[damage(2, false, PixelRect { x: 8, y: 8, width: 16, height: 16 }, patch.clone())]);
    let edits = damaged.actions("f");
    assert_eq!(edits.len(), 1);
    assert_eq!((edits[0].number("i"), edits[0].number("r"), edits[0].number("x"), edits[0].number("y"), edits[0].number("C")), (tile, 1, 8, 8, 1));
    assert_eq!(edits[0].payload, patch);
    assert!(damaged.uploads().is_empty() && damaged.actions("p").is_empty());

    // A menu opens over the browser: its glass lies over the browser's
    // picture and under the menu's text, which covers the picture.
    let menu_open = client.step(&[delta(4, vec![SceneOp::Panel(menu())])]);
    stack.note(&menu_open);
    let glass = menu_open.uploads();
    assert_eq!(glass.len(), 1, "the menu's glass");
    let glass = glass[0].number("i");
    assert_eq!(menu_open.placement(glass).unwrap().at, Some((10, 40)));
    assert!(stack.z(glass) > stack.z(tile) && stack.z(glass) < i64::from(UNDER_CELLS_Z));
    assert!(contains(&menu_open.text, b"New window"));

    // It closes: the browser's images go with their data; the menu's glass
    // leaves the screen and stays on the terminal for its next opening.
    let closed = client.step(&[delta(5, vec![SceneOp::RemovePanel(MENU), SceneOp::RemoveWindow(BROWSER), SceneOp::Focus(Some(TERMINAL))])]);
    assert!(closed.deleted(tile), "the picture deleted");
    assert!(closed.deleted(browser_image), "its window image deleted");
    assert!(!closed.deleted(glass), "the menu's glass kept");
    assert!(closed.actions("d").iter().any(|command| command.key("d") == Some("i") && command.number("i") == glass), "the menu's glass off the screen");
    // It opens again: the kept glass is placed again, not drawn or sent.
    let reopened = client.step(&[delta(6, vec![SceneOp::Panel(menu())])]);
    assert!(reopened.placement(glass).is_some(), "the kept glass placed again");
    assert!(reopened.uploads().iter().all(|upload| upload.number("i") != glass));
    assert!(!closed.deleted(wallpaper));
}

impl Output {
    /// The id of the window image placed at `frame` (its shadow reaches
    /// whole cells past it on every side).
    fn placement_at_window(&self, frame: Rect) -> i64 {
        self.actions("p")
            .into_iter()
            .find(|command| {
                let Some((row, col)) = command.at else { return false };
                let (grow_x, grow_y) = (i64::from(frame.left) - i64::from(col), i64::from(frame.top) - i64::from(row));
                grow_x >= 0 && grow_y >= 0 && command.number("c") == i64::from(frame.width) + 2 * grow_x && command.number("r") == i64::from(frame.height) + 2 * grow_y
            })
            .unwrap_or_else(|| panic!("no window image at {frame:?}: {:?}", self.commands))
            .number("i")
    }

    /// The id of an image placed above every window: the top bar's.
    fn dock_or_bar(&self, stack: &Stack, wallpaper: i64) -> i64 {
        self.actions("p")
            .into_iter()
            .find(|command| command.at == Some((0, 0)) && command.number("i") != wallpaper && command.number("r") == 1)
            .map(|command| command.number("i"))
            .unwrap_or_else(|| *stack.0.iter().max_by_key(|(_, z)| **z).unwrap().0)
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    find(haystack, needle).is_some()
}

/// With Unicode placeholders the picture is a virtual placement and the
/// browser's cells are U+10EEEE, except where the menu's cells lie.
#[test]
fn placeholders_draw_the_picture_in_its_cells_and_a_menu_replaces_them() {
    let mut client = Client::new(Options { placeholders: true, sync: true, edits: true, background: false, tiles: false, shm: false });
    client.step(&[cosmoja_snapshot()]);
    let keyframe = png(SURFACE.0, SURFACE.1, 90);
    let opened = client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, keyframe.clone()),
    ]);
    let tile = opened.uploads().into_iter().find(|upload| upload.payload == keyframe).unwrap().number("i");
    let virtual_place = opened.actions("p").into_iter().find(|command| command.number("i") == tile).unwrap();
    assert_eq!((virtual_place.key("U"), virtual_place.number("c"), virtual_place.number("r")), (Some("1"), 50, 15));
    // The image id is the placeholders' foreground colour.
    let colour = format!("38;2;{};{};{}", tile >> 16 & 255, tile >> 8 & 255, tile & 255);
    let text = String::from_utf8(opened.text.clone()).unwrap();
    assert!(text.contains(&colour), "the id in the foreground");
    assert_eq!(text.matches('\u{10EEEE}').count(), 50 * 15, "every cell of the content");
    let mut screen = vt100::Parser::new(30, 100, 0);
    screen.process(&opened.raw);
    let cell = |screen: &vt100::Parser, row: u16, col: u16| screen.screen().cell(row, col).unwrap().contents().to_string();
    assert!(cell(&screen, 9, 30).starts_with('\u{10EEEE}'));
    assert_eq!(cell(&screen, 9, 30).chars().nth(1), Some('\u{0305}'), "row 0");
    assert_eq!(cell(&screen, 10, 31).chars().collect::<Vec<_>>()[1..], ['\u{030D}', '\u{030D}'], "row 1, column 1");

    // The menu over it: its cells hold its text, the rest stay.
    let menu_open = client.step(&[delta(3, vec![SceneOp::Panel(menu())])]);
    screen.process(&menu_open.raw);
    let row: String = (40..60).map(|col| cell(&screen, 11, col)).collect();
    assert!(row.contains("New window") && !row.contains('\u{10EEEE}'), "{row:?}");
    assert!(cell(&screen, 11, 39).starts_with('\u{10EEEE}') && cell(&screen, 11, 60).starts_with('\u{10EEEE}'), "beside the menu");
    assert!(menu_open.actions("p").iter().all(|command| command.number("i") != tile), "the picture's placement stays");
}

/// Kitty 0.48 draws nothing through the placeholders of an image a frame
/// edit (`a=f`) touched: production Tiling showed its pixel windows as
/// their bare cells. A picture shown through placeholders takes no frame
/// edits, its mask and its later commits included: each commit's picture
/// goes whole, masked, as a new image with its own virtual placement.
#[test]
fn a_picture_shown_through_placeholders_takes_no_frame_edits() {
    let mut client = Client::new(Options { placeholders: true, sync: true, edits: true, background: false, tiles: false, shm: false });
    client.rounded = Some(0b1111);
    client.step(&[cosmoja_snapshot()]);
    let opened = client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, png(SURFACE.0, SURFACE.1, 90)),
    ]);
    assert!(opened.actions("f").is_empty(), "no frame edits, the mask's included");
    let virtual_id = |output: &Output| output.actions("p").into_iter().find(|command| command.key("U") == Some("1")).expect("a virtual placement").number("i");
    let first = virtual_id(&opened);
    let upload = opened.uploads().into_iter().find(|upload| upload.number("i") == first).expect("its upload");
    let corner = &decoded(&upload.payload)[..4];
    assert_eq!(corner[3], 0, "masked before it went");

    let damaged = client.step(&[damage(2, false, PixelRect { x: 8, y: 8, width: 16, height: 16 }, png(16, 16, 200))]);
    assert!(damaged.actions("f").is_empty(), "a later commit goes whole too");
    let second = virtual_id(&damaged);
    assert_ne!(first, second);
    assert!(damaged.deleted(first), "the old picture goes");
    let colour = format!("38;2;{};{};{}", second >> 16 & 255, second >> 8 & 255, second & 255);
    assert!(String::from_utf8_lossy(&damaged.text).contains(&colour), "the placeholders name the new image");
}

/// Without frame edits (a terminal other than Kitty itself) each commit's
/// picture comes whole from the store, as a new image that replaces the
/// old one once it is placed.
#[test]
fn without_frame_edits_each_commit_replaces_the_picture_from_the_store() {
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: false, background: false, tiles: false, shm: false });
    client.step(&[cosmoja_snapshot()]);
    let opened = client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, png(SURFACE.0, SURFACE.1, 40)),
    ]);
    // The picture under the text: the body's stroke goes over it from the same cell.
    let picture = |output: &Output| {
        let placed = output.actions("p").into_iter().find(|command| command.at == Some((9, 30)) && command.number("z") < 0).expect("the picture placed").number("i");
        let upload = output.uploads().into_iter().find(|upload| upload.number("i") == placed).expect("its upload");
        assert!(upload.payload.starts_with(b"\x89PNG"), "sent as a PNG");
        placed
    };
    let first = picture(&opened);
    let damaged = client.step(&[damage(2, false, PixelRect { x: 8, y: 8, width: 16, height: 16 }, png(16, 16, 200))]);
    assert!(damaged.actions("f").is_empty(), "no frame edits");
    let second = picture(&damaged);
    assert_ne!(first, second);
    assert!(damaged.deleted(first), "the old picture goes");
    let placed = find(&damaged.raw, format!("a=p,i={second},").as_bytes()).unwrap();
    let deleted = find(&damaged.raw, format!("a=d,d=I,i={first},").as_bytes()).unwrap();
    assert!(placed < deleted, "after the new one is placed");
}

/// Tiling: each tile's chrome over its picture as four strips (the tag's
/// row with the top edge, the bottom edge, the sides), the border cells
/// showing them through the default background.
#[test]
fn tiling_places_each_tiles_chrome_over_its_picture() {
    let mut client = Client::new(Options { placeholders: false, sync: false, edits: true, background: false, tiles: false, shm: false });
    let tile = Rect { left: 2, top: 2, width: 40, height: 20 };
    let mut browser = window(BROWSER, "browser", tile, Content::Pixels);
    browser.place.chrome = Some(Chrome { tile, corners: 15, separator: false, accent: 0 });
    let scene = SceneSnapshot { revision: 1, screen: SCREEN, theme: theme(), windows: vec![browser], focus: Some(BROWSER), ..SceneSnapshot::default() };
    let keyframe = png(SURFACE.0, SURFACE.1, 10);
    let output = client.step(&[
        Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() })),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, keyframe.clone()),
    ]);
    assert_eq!(output.uploads().len(), 5, "the picture and the chrome's strips");
    let picture = output.uploads().into_iter().find(|upload| upload.payload == keyframe).unwrap().number("i");
    let picture = output.placement(picture).unwrap();
    assert_eq!((picture.at, picture.number("c"), picture.number("r")), (Some((2, 2)), 40, 20), "the whole tile");
    // The chrome (border, corners, title tag) over the picture and the
    // text, as over SSH: Kitty draws a placeholder picture over every image
    // under the text.
    let mut strips: Vec<_> = output
        .uploads()
        .into_iter()
        .filter(|upload| upload.payload != keyframe)
        .map(|upload| output.placement(upload.number("i")).unwrap())
        .map(|strip| {
            assert!(picture.number("z") < i64::from(UNDER_CELLS_Z) && strip.number("z") > 0);
            (strip.at, strip.number("c"), strip.number("r"))
        })
        .collect();
    strips.sort();
    // The tag's row and the tile's top edge, the sides, the bottom edge.
    let at = [(Some((1, 2)), 40, 2), (Some((3, 2)), 1, 18), (Some((3, 41)), 1, 18), (Some((21, 2)), 40, 1)];
    assert_eq!(strips, at);
    // A panel over the tile: the chrome goes back under the text, so the
    // panel's cells stay over it.
    let menu_open = client.step(&[delta(2, vec![SceneOp::Panel(Panel { rect: Rect { left: 10, top: 8, width: 20, height: 6 }, ..menu() })])]);
    let again: Vec<_> = menu_open.actions("p").into_iter().filter(|placement| at.iter().any(|(cell, _, _)| placement.at == *cell)).collect();
    assert_eq!(again.len(), 4, "every strip placed again");
    assert!(again.iter().all(|strip| strip.number("z") < i64::from(UNDER_CELLS_Z)));
    assert!(!output.raw.starts_with(b"\x1b[?2026h"), "no synchronized update without the mode");
}

/// Boxy: the focused tile has no title tag. Boxy hangs a tag inside the
/// tile's top line, over its content (DemoPath: Emacs's menu, a browser's
/// reload button), and the status bar already names the focused window.
/// Its neighbour keeps its tag.
#[test]
fn a_focused_boxy_tile_has_no_title_tag_over_its_content() {
    use zydra_proto::scene::corner_bits::{DRAW_BOTTOM, DRAW_LEFT, DRAW_RIGHT, DRAW_TOP};
    let mut client = Client::new(Options { placeholders: false, sync: false, edits: true, background: false, tiles: false, shm: false });
    let tiles = [Rect { left: 0, top: 0, width: 30, height: 20 }, Rect { left: 30, top: 0, width: 30, height: 20 }];
    // The focused (right) tile draws all four lines, its neighbour the rest.
    let corners = [DRAW_LEFT | DRAW_TOP | DRAW_BOTTOM, DRAW_LEFT | DRAW_TOP | DRAW_RIGHT | DRAW_BOTTOM];
    let windows: Vec<Window> = (0..2)
        .map(|index| {
            let mut shell = window(BROWSER + index, "a long enough title", tiles[index as usize], Content::Cells { pane: BROWSER + index });
            shell.place.chrome = Some(Chrome { tile: tiles[index as usize], corners: corners[index as usize], separator: false, accent: 0 });
            shell
        })
        .collect();
    let scene = SceneSnapshot { revision: 1, screen: SCREEN, theme: theme(), windows, focus: Some(BROWSER + 1), ..SceneSnapshot::default() };
    let output = client.step(&[Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() }))]);
    let accent = [90, 140, 250, 255];
    // The accent's pixels in the chrome strips placed at a tile's columns.
    let tag_pixels = |tile: Rect| -> usize {
        output
            .uploads()
            .into_iter()
            .filter(|upload| output.placement(upload.number("i")).is_some_and(|placed| placed.at.is_some_and(|(_, col)| i32::from(col) == tile.left) && placed.number("c") == i64::from(tile.width)))
            .map(|upload| decoded(&upload.payload).chunks_exact(4).filter(|pixel| *pixel == accent).count())
            .sum()
    };
    assert!(tag_pixels(tiles[0]) > 0, "the neighbour's tag");
    assert_eq!(tag_pixels(tiles[1]), 0, "no tag on the focused Boxy tile");
}

/// A focus change draws a tile's chrome in its other look; a change back
/// places the first look again without sending its pixels (the painter
/// keeps it, and so does the terminal).
#[test]
fn a_focus_change_back_places_the_kept_chrome_and_sends_no_pixels() {
    let mut client = Client::new(Options { placeholders: false, sync: false, edits: true, background: false, tiles: false, shm: false });
    let tile = Rect { left: 2, top: 2, width: 40, height: 20 };
    let mut shell = window(BROWSER, "shell", tile, Content::Cells { pane: BROWSER });
    shell.place.chrome = Some(Chrome { tile, corners: 15, separator: false, accent: 0 });
    let scene = SceneSnapshot { revision: 1, screen: SCREEN, theme: theme(), windows: vec![shell], focus: Some(BROWSER), ..SceneSnapshot::default() };
    let first = client.step(&[Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() }))]);
    let focused: Vec<i64> = first.uploads().iter().map(|upload| upload.number("i")).collect();
    assert_eq!(focused.len(), 4, "the focused chrome's strips");
    let away = client.step(&[delta(2, vec![SceneOp::Focus(None)])]);
    assert_eq!(away.uploads().len(), 4, "the plain look");
    assert!(focused.iter().all(|id| !away.deleted(*id)), "the focused look stays on the terminal");
    let back = client.step(&[delta(3, vec![SceneOp::Focus(Some(BROWSER))])]);
    assert!(back.uploads().is_empty(), "no pixels for a look the terminal holds");
    assert!(focused.iter().all(|id| back.placement(*id).is_some()), "placed again");
}

/// The pointer over a tile that is not focused lifts it as over SSH (F26):
/// its chrome in the hovered look and a faint veil over the tile's text.
/// Off it, the veil's placement goes and its pixels stay for the next.
#[test]
fn the_tile_under_the_pointer_is_lifted_by_a_veil_over_its_text() {
    let mut client = Client::new(Options { placeholders: false, sync: false, edits: true, background: false, tiles: false, shm: false });
    let tiles = [Rect { left: 2, top: 2, width: 30, height: 20 }, Rect { left: 34, top: 2, width: 30, height: 20 }];
    let windows: Vec<Window> = (0..2)
        .map(|index| {
            let mut shell = window(BROWSER + index, "shell", tiles[index as usize], Content::Cells { pane: BROWSER + index });
            shell.place.chrome = Some(Chrome { tile: tiles[index as usize], corners: 15, separator: false, accent: 0 });
            shell
        })
        .collect();
    let scene = SceneSnapshot { revision: 1, screen: SCREEN, theme: theme(), windows, focus: Some(BROWSER), ..SceneSnapshot::default() };
    let rest = client.step(&[Message::Scene(Scene::RichSnapshot(RichSnapshot { scene, rich: Rich::default() }))]);
    assert!(rest.actions("p").iter().all(|placement| placement.number("z") < 0), "nothing over the text");
    // Over the focused tile: nothing lifts.
    client.pointer = Some((10, 10));
    assert!(client.draw().uploads().is_empty());
    client.pointer = Some((40, 10));
    let lifted = client.draw();
    let veil = lifted.actions("p").into_iter().find(|placement| placement.number("z") >= 0).expect("a veil over the text");
    assert_eq!((veil.at, veil.number("c"), veil.number("r")), (Some((2, 34)), 30, 20), "over the hovered tile");
    assert_eq!(lifted.uploads().len(), 5, "the veil and the hovered chrome's strips");
    let id = veil.number("i");
    client.pointer = Some((10, 10));
    let left = client.draw();
    assert!(left.uploads().is_empty(), "the plain chrome is still on the terminal");
    assert!(!left.deleted(id) && left.actions("d").iter().any(|delete| delete.number("i") == id), "the veil's placement goes, its pixels stay");
}

/// On a slow terminal the text goes out at once and the images follow a
/// frame at a time, the frontmost first.
#[test]
fn images_wait_for_room_while_the_text_goes_out() {
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
    // 64 KiB a frame: the terminal took 4 MiB/s.
    client.presenter.wrote(4 << 20, Duration::from_secs(1));
    let first = client.step(&[cosmoja_snapshot()]);
    let first_upload = find(&first.raw, b"\x1b_Ga=t").expect("one upload");
    let text = find(&first.raw, b"$ echo hi").expect("the text");
    assert!(text < first_upload, "the text before any pixels");
    assert!(client.presenter.pending(), "images wait");
    let mut uploads = first.uploads().len();
    let mut placed: Vec<i64> = first.actions("p").iter().map(|command| command.number("z")).collect();
    for _ in 0..10 {
        if !client.presenter.pending() {
            break;
        }
        let next = client.draw();
        assert!(!contains(&next.text, b"echo"), "no text drawn again");
        uploads += next.uploads().len();
        placed.extend(next.actions("p").iter().map(|command| command.number("z")));
    }
    assert!(!client.presenter.pending());
    assert_eq!(uploads, 4);
    assert_eq!(placed.iter().min(), placed.last(), "the wallpaper last: {placed:?}");
}

/// The pixels image `id` holds after `output`'s upload and frame edits,
/// as Kitty applies them (an edit with `C=1` replaces its rect).
fn applied(output: &Output, id: i64, mut pixels: Vec<u8>) -> Vec<u8> {
    let mut images = ImageStore::default();
    for command in output.commands.iter().filter(|command| command.key("i").and_then(|value| value.parse::<i64>().ok()) == Some(id)) {
        let rgba = match command.key("f") {
            Some("100") => {
                images.insert_png(ImageKey(1), command.payload.clone().into()).unwrap();
                images.rgba(ImageKey(1)).unwrap().to_vec()
            }
            _ => command.payload.clone(),
        };
        match command.action() {
            "t" => pixels = rgba,
            "f" => {
                assert_eq!(command.key("C"), Some("1"));
                let (x, y) = (command.number("x") as usize, command.number("y") as usize);
                let width = command.key("s").map_or_else(|| images.size(ImageKey(1)).unwrap().0 as usize, |width| width.parse().unwrap());
                for (row, line) in rgba.chunks_exact(width * 4).enumerate() {
                    let at = ((y + row) * SURFACE.0 as usize + x) * 4;
                    pixels[at..at + line.len()].copy_from_slice(line);
                }
            }
            _ => {}
        }
    }
    pixels
}

fn decoded(png: &[u8]) -> Vec<u8> {
    let mut images = ImageStore::default();
    images.insert_png(ImageKey(1), png.to_vec().into()).unwrap();
    images.rgba(ImageKey(1)).unwrap().to_vec()
}

/// A picture rounded inside its frame as the guest masks it: the keyframe
/// goes as it came and the masked edges follow as frame edits; a later
/// commit in the middle sends no mask, one at a corner sends that corner's
/// edges again. Each time Kitty's image is the guest's masked picture.
#[test]
fn a_rounded_picture_goes_masked_with_frame_edits_over_its_edges() {
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
    client.rounded = Some(0b1111);
    client.step(&[cosmoja_snapshot()]);
    let keyframe = png(SURFACE.0, SURFACE.1, 40);
    let opened = client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, keyframe.clone()),
    ]);
    let tile = opened.uploads().into_iter().find(|upload| upload.payload == keyframe).expect("the keyframe as it came").number("i");
    let edges = opened.actions("f");
    assert_eq!(edges.len(), 8, "four edges and four corners");
    assert!(edges.iter().all(|edit| edit.number("i") == tile && edit.key("f") == Some("32")));
    let mut shown = applied(&opened, tile, Vec::new());
    let mut picture = decoded(&keyframe);
    assert_eq!(shown, frame::masked(&picture, SURFACE.0, SURFACE.1, 0b1111));
    assert_eq!((shown[3], shown[(SURFACE.0 as usize * 5 + 5) * 4 + 3], shown[(SURFACE.0 as usize * 60 + 100) * 4 + 3]), (0, 255, 255), "the corner clear, the rest whole");

    // Damage in the middle: one edit, no mask.
    let middle = png(16, 16, 200);
    let damaged = client.step(&[damage(2, false, PixelRect { x: 80, y: 50, width: 16, height: 16 }, middle.clone())]);
    assert_eq!(damaged.actions("f").len(), 1);
    let patch = |picture: &mut Vec<u8>, x: usize, y: usize, png: &[u8]| {
        for (row, line) in decoded(png).chunks_exact(16 * 4).enumerate() {
            let at = ((y + row) * SURFACE.0 as usize + x) * 4;
            picture[at..at + line.len()].copy_from_slice(line);
        }
    };
    patch(&mut picture, 80, 50, &middle);
    shown = applied(&damaged, tile, shown);
    assert_eq!(shown, frame::masked(&picture, SURFACE.0, SURFACE.1, 0b1111));

    // Damage at the top-left corner: its edges and corner go again.
    let corner = png(16, 16, 120);
    let damaged = client.step(&[damage(3, false, PixelRect { x: 0, y: 0, width: 16, height: 16 }, corner.clone())]);
    let edits = damaged.actions("f");
    assert_eq!(edits.len(), 1 + 3, "the rect, then the top and left edges and the top-left corner");
    patch(&mut picture, 0, 0, &corner);
    shown = applied(&damaged, tile, shown);
    assert_eq!(shown, frame::masked(&picture, SURFACE.0, SURFACE.1, 0b1111));
}

/// Without frame edits the store's picture goes masked as a PNG.
#[test]
fn without_frame_edits_a_rounded_picture_goes_masked_from_the_store() {
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: false, background: false, tiles: false, shm: false });
    client.rounded = Some(0b0011);
    client.step(&[cosmoja_snapshot()]);
    let keyframe = png(SURFACE.0, SURFACE.1, 40);
    let opened = client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, keyframe.clone()),
    ]);
    // The picture under the text: the body's stroke goes over it from the same cell.
    let placed = opened.actions("p").into_iter().find(|command| command.at == Some((9, 30)) && command.number("z") < 0).expect("the picture placed").number("i");
    let upload = opened.uploads().into_iter().find(|upload| upload.number("i") == placed).expect("its upload");
    assert_eq!(decoded(&upload.payload), frame::masked(&decoded(&keyframe), SURFACE.0, SURFACE.1, 0b0011));
    // A new mask (the window joined a stack) sends the picture again.
    client.rounded = Some(0b1111);
    let again = client.draw();
    let placed_again = again.actions("p").into_iter().find(|command| command.at == Some((9, 30)) && command.number("z") < 0).expect("placed again").number("i");
    assert_ne!(placed_again, placed);
    let upload = again.uploads().into_iter().find(|upload| upload.number("i") == placed_again).expect("its upload");
    assert_eq!(decoded(&upload.payload), frame::masked(&decoded(&keyframe), SURFACE.0, SURFACE.1, 0b1111));
}

/// The pixels of the image placed at `at` (row, column) with `size`
/// cells, as uploaded in `output`.
fn uploaded_at(output: &Output, at: (u16, u16), size: Option<(i64, i64)>) -> (i64, Vec<u8>) {
    let placed = output
        .actions("p")
        .into_iter()
        .find(|command| command.at == Some(at) && size.is_none_or(|(cols, rows)| command.number("c") == cols && command.number("r") == rows))
        .unwrap_or_else(|| panic!("nothing placed at {at:?}: {:?}", output.commands))
        .number("i");
    let upload = output.uploads().into_iter().find(|upload| upload.number("i") == placed).expect("its upload");
    (placed, decoded(&upload.payload))
}

/// Cosmoja's wallpaper is the guest's picture: a built-in one by its id in
/// the theme's cut, the user's own once it came, the gradient for none,
/// each covering the screen.
#[test]
fn the_wallpaper_is_the_built_in_or_the_users_picture() {
    use zydra_desktop_paint::cosmoja::wallpaper::{builtin, cover};
    let covered = |frame: zydra_desktop_paint::frame::PixelFrame| cover(&frame, 900, 540).unwrap().rgba().to_vec();
    let shown = |parts: &CosmojaSnapshot| {
        let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
        uploaded_at(&client.step(&[Message::Scene(Scene::CosmojaSnapshot(parts.clone()))]), (0, 0), Some((100, 30))).1
    };
    let mut parts = cosmoja_parts();
    parts.cosmoja.layout.wallpaper = Wallpaper { id: "dunes".into(), dark: true, image: 0 };
    assert_eq!(shown(&parts), covered(wallpaper::decode(include_bytes!("../assets/wallpapers/dunes-dark.jpg")).unwrap()));
    parts.cosmoja.layout.wallpaper.dark = false;
    assert_eq!(shown(&parts), covered(wallpaper::decode(include_bytes!("../assets/wallpapers/dunes-light.jpg")).unwrap()));
    // The user's picture: a JPEG the guest sends with the layout.
    let jpeg = include_bytes!("../assets/wallpapers/lavender-light.jpg");
    parts.cosmoja.layout.wallpaper = Wallpaper { id: wallpaper::USER.into(), dark: true, image: 42 };
    parts.picture = Some(zydra_proto::cosmoja::Picture { id: 42, data: jpeg.to_vec() });
    assert_eq!(shown(&parts), covered(wallpaper::decode(jpeg).unwrap()));
    // None, and one the client does not know: the gradient.
    for id in ["", "aurora"] {
        parts.cosmoja.layout.wallpaper = Wallpaper { id: id.into(), dark: true, image: 0 };
        parts.picture = None;
        assert_eq!(shown(&parts), covered(builtin(true)), "{id:?}");
    }
}

/// A panel docked at the left (the side chat) with more cells than the
/// wallpaper left round the windows: the wallpaper's cells still show the
/// picture, not the renderer's fill (the owner's Cosmoja showed a dark
/// fill round the windows while the side chat was open).
#[test]
fn the_wallpaper_shows_beside_a_panel_larger_than_it() {
    let mut parts = cosmoja_parts();
    let frame_rect = Rect { left: 70, top: 2, width: 30, height: 26 };
    parts.cosmoja.windows = vec![cosmoja_window(TERMINAL, frame_rect, 0)];
    parts.scene.windows = vec![window(TERMINAL, "shell", content(frame_rect), Content::Cells { pane: PANE })];
    parts.scene.panels.push(Panel { id: MENU, rect: Rect { left: 0, top: 1, width: 68, height: 27 }, rows: vec![row("chat")], glass: true, ..Panel::default() });
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
    client.step(&[Message::Scene(Scene::CosmojaSnapshot(parts))]);
    let mut frame = layout(client.session.mirror(), None);
    client.painter.paint(&mut frame, SOURCE, client.session.mirror(), &render::slide::Slides::default(), None, None, None, &mut client.images);
    assert_eq!(client.painter.take_error(), None);
    for (col, row) in [(68, 10), (69, 27), (80, 1)] {
        let cell = frame.cell(col, row).expect("a cell");
        assert_eq!(cell.bg, WALLPAPER, "({col}, {row}) is the wallpaper's");
        assert_ne!(cell.attrs & DEFAULT_BG, 0, "({col}, {row}) shows the wallpaper picture");
    }
}

/// The title bar button and the dock item under the pointer light up at
/// once in their images, drawn again here; nothing else is, and a look
/// shown before comes back without its pixels.
#[test]
fn title_bar_buttons_and_dock_items_light_up_under_the_pointer() {
    use zydra_proto::cosmoja::{FrameHit, dock_item_rects};
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
    let close = Rect { left: TERMINAL_FRAME.left + 1, top: TERMINAL_FRAME.top, width: 1, height: 1 };
    let item = dock_item_rects(SCREEN.cols, SCREEN.rows, 2).next().expect("a dock item");
    client.hits = vec![(close, Hit::Chrome { source: SOURCE, window: TERMINAL, part: FrameHit::Close }), (item, Hit::Dock { item: 1 })];
    let first = client.step(&[cosmoja_snapshot()]);
    let window_at = |output: &Output| {
        let id = output.placement_at_window(TERMINAL_FRAME);
        decoded(&output.uploads().into_iter().find(|upload| upload.number("i") == id).expect("the window's image sent").payload)
    };
    let plain = window_at(&first);
    let dock_upload = |output: &Output| output.uploads().into_iter().find(|upload| output.placement(upload.number("i")).and_then(|place| place.at).is_some_and(|(row, _)| row >= 26)).map(|upload| decoded(&upload.payload));
    let plain_dock = dock_upload(&first).expect("the dock");

    client.pointer = Some((close.left as u16, close.top as u16));
    let lit = client.draw();
    assert_eq!(lit.uploads().len(), 1, "the window's image alone");
    assert_ne!(window_at(&lit), plain, "its close button lit");

    client.pointer = Some((item.left as u16 + 1, item.top as u16));
    let docked = client.draw();
    // The window's unlit look is still on the terminal: placed again, not sent.
    assert_eq!(docked.uploads().len(), 1, "the dock lit alone");
    assert_eq!(docked.placement_at_window(TERMINAL_FRAME), first.placement_at_window(TERMINAL_FRAME), "the window unlit");
    assert_ne!(dock_upload(&docked).expect("the dock drawn again"), plain_dock);

    client.pointer = Some((50, 15));
    let away = client.draw();
    assert_eq!(dock_upload(&away).expect("the dock unlit"), plain_dock);
}

/// The dock carries the timeline's line (`Rich.strip`) along its top, as
/// the guest draws it, and rises while the timeline's sheet is open.
#[test]
fn the_dock_carries_the_timeline_line_and_rises_with_its_sheet() {
    use zydra_desktop_paint::cosmoja::Metrics;
    use zydra_desktop_paint::cosmoja::dock::dock_layout;
    use zydra_proto::scene::{PanelKind, Strip, StripColors};
    let red = [250, 10, 10];
    let colors = StripColors { line: red, branch: red, played: red, snapshot: red, playhead: red, gap: red };
    let strip = Strip { left: 10, columns: 40, pieces: vec![(0, 320)], played: 320, dots: Vec::new(), head: None, live: true, colors };
    let metrics = Metrics::new((900, 540), (9, 18));
    let dock = |parts: &CosmojaSnapshot, raised: bool| {
        let layout = dock_layout(&metrics, 2, raised);
        let at = ((layout.image.y / 18) as u16, (layout.image.x / 9) as u16);
        let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
        let (_, pixels) = uploaded_at(&client.step(&[Message::Scene(Scene::CosmojaSnapshot(parts.clone()))]), at, None);
        let (x, y) = (layout.track.x + layout.track.width / 2 - layout.image.x, layout.track.y + layout.track.height / 2 - layout.image.y);
        let at = ((y * layout.image.width + x) * 4) as usize;
        (pixels[at..at + 3].to_vec(), pixels)
    };
    let mut parts = cosmoja_parts();
    let (without, _) = dock(&parts, false);
    assert_ne!(without, red);
    parts.rich.strip = Some(strip);
    let (line, resting) = dock(&parts, false);
    assert_eq!(line, red, "the line across the dock's top");
    parts.scene.panels = vec![Panel { id: 9, kind: PanelKind::TIMELINE_SHEET, rect: Rect { left: 20, top: 20, width: 60, height: 6 }, ..Panel::default() }];
    let (line, raised) = dock(&parts, true);
    assert_eq!(line, red);
    assert_ne!(raised, resting, "risen");
}

/// While the timeline's sheet is up on glass with its branches it holds
/// the line, as over SSH: the line runs along the branches' bottom edge,
/// stretched over their columns, the branches are drawn on the sheet, and
/// the dock draws no line.
#[test]
fn the_timeline_sheet_holds_the_line_and_draws_its_branches() {
    use zydra_desktop_paint::cosmoja::Metrics;
    use zydra_desktop_paint::cosmoja::dock::dock_layout;
    use zydra_proto::scene::{Graphic, Limb, PanelDetail, PanelGraphic, PanelKind, Strip, StripColors, Tree};
    let red = [250, 10, 10];
    let colors = StripColors { line: red, branch: red, played: red, snapshot: red, playhead: red, gap: red };
    let strip = Strip { left: 0, columns: 100, pieces: vec![(0, 800)], played: 800, dots: Vec::new(), head: None, live: true, colors };
    // One branch: it leaves the line at column 10 and runs on, a row and a
    // half up, from column 15 to column 40.
    let limb = Limb { x: 80, from: 0, to: 24, bend: 120, end: 320, pieces: vec![(80, 320)], dots: Vec::new(), played: 80, head: None, lit: false };
    let sheet = Rect { left: 20, top: 20, width: 60, height: 6 };
    let mut parts = cosmoja_parts();
    parts.rich.strip = Some(strip);
    parts.scene.panels = vec![Panel { id: 9, kind: PanelKind::TIMELINE_SHEET, rect: sheet, glass: true, ..Panel::default() }];
    let tree = PanelGraphic { row: 1, col: 2, cols: 50, rows: 2, graphic: Graphic::Tree(Tree { limbs: vec![limb], colors }) };
    parts.rich.details = vec![PanelDetail { panel: 9, graphics: vec![tree], ..PanelDetail::default() }];
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
    let output = client.step(&[Message::Scene(Scene::CosmojaSnapshot(parts))]);

    let (_, pixels) = uploaded_at(&output, (sheet.top as u16, sheet.left as u16), Some((i64::from(sheet.width), i64::from(sheet.height))));
    let width = u32::from(sheet.width) * 9;
    let pixel = |x: u32, y: u32| {
        let at = ((y * width + x) * 4) as usize;
        pixels[at..at + 3].to_vec()
    };
    // The branches' bottom edge is three rows down the sheet; the line at
    // its tallest (2/5 of an 18 px row) lies on it.
    let (bottom, line) = (3 * 18, 18 * 2 / 5);
    for col in [3, 20, 50] {
        assert_eq!(pixel(col * 9, bottom - line / 2), red, "the line at column {col}");
    }
    assert_ne!(pixel(10 * 9, bottom + 4), red, "nothing under the line");
    assert_eq!(pixel((2 + 30) * 9, bottom - 27), red, "the branch's run");
    assert_ne!(pixel((2 + 30) * 9, 4), red, "nothing above it");

    let metrics = Metrics::new((900, 540), (9, 18));
    let layout = dock_layout(&metrics, 2, true);
    let (_, dock) = uploaded_at(&output, ((layout.image.y / 18) as u16, (layout.image.x / 9) as u16), None);
    let (x, y) = (layout.track.x + layout.track.width / 2 - layout.image.x, layout.track.y + layout.track.height / 2 - layout.image.y);
    let at = ((y * layout.image.width + x) * 4) as usize;
    assert_ne!(dock[at..at + 3].to_vec(), red, "the dock draws no line while the sheet holds it");
}

/// A panel's marks go as the guest's pictures where the panel is on top: a
/// symbol stroked in its cells' text colour over their ground, a key's
/// chip; a mark under a later panel goes as nothing and keeps its text.
#[test]
fn a_panels_icons_and_key_chips_go_as_pictures_where_the_panel_is_on_top() {
    use frame::Shape;
    let mut parts = cosmoja_parts();
    parts.scene.panels = vec![
        Panel { id: 8, rect: Rect { left: 10, top: 5, width: 30, height: 4 }, ..Panel::default() },
        Panel { id: 9, rect: Rect { left: 30, top: 5, width: 10, height: 4 }, ..Panel::default() },
    ];
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: true, background: false, tiles: false, shm: false });
    client.marks = vec![
        Mark { cells: Rect { left: 11, top: 6, width: 2, height: 1 }, panel: 8, shape: Shape::Symbol(4) },
        Mark { cells: Rect { left: 14, top: 6, width: 6, height: 1 }, panel: 8, shape: Shape::Keycap("Ctrl".into()) },
        Mark { cells: Rect { left: 31, top: 6, width: 2, height: 1 }, panel: 8, shape: Shape::Symbol(5) },
    ];
    let output = client.step(&[Message::Scene(Scene::CosmojaSnapshot(parts))]);

    // The theme's text on its background, as the layout draws the panels.
    let (ink, ground) = ([220, 220, 220], [20, 22, 30]);
    let (_, gear) = uploaded_at(&output, (6, 11), Some((2, 1)));
    assert_eq!(gear.len(), 18 * 18 * 4);
    assert_eq!(gear[..3], ground, "the corner is the cells' ground");
    assert!(gear.chunks_exact(4).all(|pixel| pixel[3] == 255), "opaque over a ground that shows nothing under it");
    assert!(gear.chunks_exact(4).any(|pixel| pixel[0] > 150), "the gear in the ink");
    assert!(gear.chunks_exact(4).all(|pixel| (ground[0]..=ink[0]).contains(&pixel[0])), "nothing but ink over ground");
    let (_, chip) = uploaded_at(&output, (6, 14), Some((6, 1)));
    assert_eq!(chip.len(), 6 * 9 * 18 * 4);
    assert!(chip.chunks_exact(4).any(|pixel| pixel[..3] != ground), "the chip and its legend");
    assert!(
        !output.actions("p").into_iter().any(|command| command.at == Some((6, 31))),
        "a mark under another panel goes as nothing: {:?}",
        output.commands
    );
}

/// With the encoder thread, a commit's picture does not hold the frame that
/// shows it: the window keeps its last picture, and a later frame (the app
/// presents again every 16 ms while images wait) uploads the new one.
#[test]
fn the_encoder_thread_keeps_the_old_picture_until_the_new_one_is_encoded() {
    let mut client = Client::new(Options { placeholders: false, sync: true, edits: false, background: true, tiles: false, shm: false });
    client.step(&[cosmoja_snapshot()]);
    let opened = client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, png(SURFACE.0, SURFACE.1, 40)),
    ]);
    // The picture under the text: the body's stroke goes over it from the same cell.
    let placed = |output: &Output| output.actions("p").into_iter().find(|command| command.at == Some((9, 30)) && command.number("z") < 0).map(|command| command.number("i"));
    assert_eq!(placed(&opened), None, "nothing to show before the first picture is encoded");
    assert!(client.presenter.pending(), "the app presents again");
    let until_placed = |client: &mut Client| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let output = client.draw();
            if let Some(id) = placed(&output) {
                let upload = output.uploads().into_iter().find(|upload| upload.number("i") == id).expect("its upload");
                assert!(upload.payload.starts_with(b"\x89PNG"), "sent as a PNG");
                return (id, output);
            }
            assert!(std::time::Instant::now() < deadline, "the picture never came");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let (first, _) = until_placed(&mut client);
    let damaged = client.step(&[damage(2, false, PixelRect { x: 8, y: 8, width: 16, height: 16 }, png(16, 16, 200))]);
    assert!(!damaged.deleted(first), "the old picture stays while the new one is encoded");
    let (second, replaced) = until_placed(&mut client);
    assert_ne!(first, second);
    assert!(replaced.deleted(first), "then the old picture goes");
}

/// With tiles, a picture through placeholders goes as images of 32x8 cells
/// each; a commit that changes a few pixels re-sends only the tile they lie
/// in, and every cell of the content names its tile's image.
#[test]
fn tiles_resend_only_the_tile_a_commit_changed() {
    let mut client = Client::new(Options { placeholders: true, sync: true, edits: true, background: true, tiles: true, shm: false });
    client.step(&[cosmoja_snapshot()]);
    let mut outputs = vec![client.step(&[
        delta(2, vec![
            SceneOp::Window(window(BROWSER, "browser", content(BROWSER_FRAME), Content::Pixels)),
            SceneOp::Cosmoja(CosmojaOp::Window(cosmoja_window(BROWSER, BROWSER_FRAME, 1))),
        ]),
        Message::Tile(Tile::Size { window: BROWSER, width: SURFACE.0, height: SURFACE.1 }),
        damage(1, true, PixelRect { x: 0, y: 0, width: SURFACE.0, height: SURFACE.1 }, png(SURFACE.0, SURFACE.1, 90)),
    ])];
    // The tiles' images: those placed as virtual placements.
    let tiles = |outputs: &[Output]| -> Vec<i64> {
        outputs.iter().flat_map(|output| output.actions("p").into_iter().filter(|command| command.key("U") == Some("1")).map(|command| command.number("i"))).collect()
    };
    // Draws until `count` tiles came (the encoder thread is busy meanwhile).
    let until = |client: &mut Client, outputs: &mut Vec<Output>, count: usize| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while tiles(outputs).len() < count {
            assert!(std::time::Instant::now() < deadline, "the tiles never came");
            std::thread::sleep(std::time::Duration::from_millis(5));
            outputs.push(client.draw());
        }
        // One more frame: nothing else is due.
        outputs.push(client.draw());
    };
    until(&mut client, &mut outputs, 4);
    let uploads = tiles(&outputs);
    assert!(uploads.iter().all(|id| outputs.iter().any(|output| output.uploads().iter().any(|upload| upload.number("i") == *id))), "each tile uploaded");
    assert_eq!(uploads.len(), 4, "a 50x15 content is 2 by 2 tiles");
    let mut sizes: Vec<(i64, i64)> = outputs
        .iter()
        .flat_map(|output| output.actions("p").into_iter().filter(|command| command.key("U") == Some("1")).map(|command| (command.number("c"), command.number("r"))))
        .collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [(18, 7), (18, 8), (32, 7), (32, 8)]);
    let mut screen = vt100::Parser::new(30, 100, 0);
    for output in &outputs {
        screen.process(&output.raw);
    }
    let placeholders = (8..30).flat_map(|row| (0..100).map(move |col| (row, col))).filter(|(row, col)| screen.screen().cell(*row, *col).unwrap().contents().starts_with('\u{10EEEE}')).count();
    assert_eq!(placeholders, 50 * 15, "every cell of the content");

    // A small change in the first tile re-sends that tile alone.
    let mut changed = vec![client.step(&[damage(2, false, PixelRect { x: 8, y: 8, width: 16, height: 16 }, png(16, 16, 200))])];
    until(&mut client, &mut changed, 1);
    let resent = tiles(&changed);
    assert_eq!(resent.len(), 1, "one tile again");
    let first = outputs
        .iter()
        .flat_map(|output| output.actions("p"))
        .find(|command| command.key("U") == Some("1") && (command.number("c"), command.number("r")) == (32, 8))
        .unwrap()
        .number("i");
    assert!(changed.iter().any(|output| output.deleted(first)), "the first tile's old image goes");
    assert!(uploads.iter().filter(|id| **id != first).all(|id| !changed.iter().any(|output| output.deleted(*id))), "the other tiles stay");
}
