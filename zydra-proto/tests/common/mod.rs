// SPDX-License-Identifier: AGPL-3.0-only
//! Sample messages covering every variant of every enum, per family.
#![allow(dead_code)]

use zydra_proto::common::{CellPoint, Color, GridSize, PixelRect, Rect, Row, Run, Screen, Style, attrs};
use zydra_proto::control::{
    Capability, Close, ConfirmAction, ConfirmRole, Control, Credit, DeviceKind, Hello, HostConfirm, HostConfirmAnswer,
    Limits, Resync, Welcome, close,
};
use zydra_proto::input::{
    Button, HistoryRequest, Input, InputEvent, Key, KeyAction, PasteAs, PasteData, Pointer, PointerAction, PointerPos,
    Scroll, WorkspaceCommand, mods,
};
use zydra_proto::pane::{
    CellPos, Cursor, CursorShape, HistoryPage, Hyperlink, Mark, MarkKind, Modes, Pane, PaneDelta, PaneOp,
    PaneSnapshot, Selection,
};
use zydra_proto::scene::{
    Camera, Chrome, Content, Decoration, Edge, Graphic, HitTarget, Image, Limb, Mode, Motion, Notification, Overview,
    Panel, PanelDetail, PanelGraphic, PanelKind, Past, Place, PointerShape, Rich, RichSnapshot, Role, Scene, SceneDelta,
    SceneOp, SceneSnapshot, Strip, StripColors, Symbol, TargetRole, Theme, Tone, Tree, Window, Workspace,
};
use zydra_proto::tile::{Damage, Tile, TileFormat};
use zydra_proto::{ClipboardMessage, ClipboardTarget, Message};

pub fn run(style: Style, text: &str) -> Run {
    Run { style, text: text.into(), cols: text.chars().count() as u16, link: 0 }
}

pub fn row(runs: Vec<Run>) -> Row {
    Row { runs, wrapped: false }
}

pub const PLAIN: Style = Style { fg: Color::Default, bg: Color::Default, attrs: 0 };

pub fn viewer() -> Screen {
    Screen { cols: 200, rows: 50, cell_width: 9, cell_height: 18 }
}

pub fn control() -> Vec<Message> {
    let hello = Hello {
        protocol: 1,
        client: "zydra".into(),
        version: "0.1.0".into(),
        device: DeviceKind::DESKTOP,
        viewer: viewer(),
        capabilities: vec![Capability::DEFLATE, Capability(900)],
    };
    let welcome = Welcome {
        protocol: 1,
        viewer: 3,
        capabilities: vec![Capability::DEFLATE],
        limits: Limits { max_frame: 4 << 20, max_client_frame: 64 << 10, max_text: 32 << 10, credit: 1 << 20, history_page: 1000 },
    };
    [
        Control::Hello(hello),
        Control::Welcome(welcome),
        Control::Ping(5),
        Control::Pong(5),
        Control::Credit(Credit { channel: 2, bytes: 65536 }),
        Control::Resync(Resync::All),
        Control::Resync(Resync::Scene),
        Control::Resync(Resync::Pane(7)),
        Control::Resync(Resync::Tile(8)),
        Control::Close(Close { code: close::GOING_AWAY, reason: "bye".into() }),
        Control::HostConfirm(host_confirm()),
        Control::HostConfirmAnswer(HostConfirmAnswer { id: 300, action: 1 }),
        Control::HostConfirmClosed(300),
    ]
    .into_iter()
    .map(Message::Control)
    .collect()
}

/// The public-port question as the host asks it (publish spec 1.5).
pub fn host_confirm() -> HostConfirm {
    HostConfirm {
        id: 300,
        title: "Make port 5678 public?".into(),
        body: "n8n in n8n (/nix/store/x/bin/n8n start)\nAnyone with the link can open it.".into(),
        actions: vec![
            ConfirmAction { id: 1, label: "Publish".into(), role: ConfirmRole::DEFAULT },
            ConfirmAction { id: 2, label: "Cancel".into(), role: ConfirmRole::CANCEL },
        ],
    }
}

pub fn window(handle: u32, content: Content) -> Window {
    Window {
        handle,
        id: "0b6c1d2e-3f40-4152-8364-758697a8b9ca".into(),
        app: "terminal".into(),
        title: "fish".into(),
        place: Place {
            rect: Rect { left: 1, top: 2, width: 78, height: 31 },
            workspace: 2,
            column: 1,
            stack: 0,
            chrome: Some(Chrome { tile: Rect { left: 0, top: 1, width: 80, height: 33 }, corners: 15, separator: false, accent: 2 }),
        },
        flags: 0,
        content,
    }
}

pub fn panel() -> Panel {
    Panel {
        id: 4,
        kind: PanelKind::MENU,
        rect: Rect { left: 2, top: 1, width: 12, height: 2 },
        rows: vec![
            row(vec![run(Style { fg: Color::Rgb([1, 2, 3]), bg: Color::Indexed(8), attrs: attrs::BOLD }, "Open")]),
            row(vec![run(PLAIN, "Quit")]),
        ],
        targets: vec![HitTarget { rect: Rect { left: 0, top: 0, width: 12, height: 1 }, action: 1 }],
        selected: Some(1),
        caret: Some(CellPoint { row: 0, col: 4 }),
        glass: true,
    }
}

pub fn theme() -> Theme {
    let mut palette = [[0u8; 3]; 16];
    for (index, colour) in palette.iter_mut().enumerate() {
        *colour = [index as u8; 3];
    }
    Theme { foreground: [220, 220, 220], background: [16, 16, 16], cursor: [255, 200, 0], selection: [60, 60, 90], palette, accents: vec![[255, 0, 0], [0, 255, 0]] }
}

pub fn notification() -> Notification {
    Notification { id: 9, window: Some(1), app: "cargo".into(), title: "Build finished".into(), body: "0 errors".into() }
}

pub fn scene() -> Vec<Message> {
    let snapshot = SceneSnapshot {
        revision: 300,
        screen: viewer(),
        theme: theme(),
        workspaces: vec![Workspace { name: "main".into(), accent: 1 }],
        active_workspace: 0,
        windows: vec![window(1, Content::Cells { pane: 1 }), window(2, Content::Pixels), window(3, Content::Empty)],
        focus: Some(1),
        panels: vec![panel()],
        pointer: PointerShape::TEXT,
        notifications: vec![notification()],
    };
    let place = window(1, Content::Empty).place;
    let delta = SceneDelta {
        revision: 301,
        ops: vec![
            SceneOp::Screen(viewer()),
            SceneOp::Theme(theme()),
            SceneOp::Workspaces { workspaces: vec![Workspace { name: "web".into(), accent: 0 }], active: 0 },
            SceneOp::Window(window(5, Content::Cells { pane: 2 })),
            SceneOp::RemoveWindow(3),
            SceneOp::Title { window: 1, title: "vim".into() },
            SceneOp::Place { window: 1, place },
            SceneOp::ZOrder(vec![2, 1, 5]),
            SceneOp::Focus(None),
            SceneOp::Panel(panel()),
            SceneOp::RemovePanel(4),
            SceneOp::PanelRows { panel: 4, first: 1, rows: vec![row(vec![run(PLAIN, "Exit")])] },
            SceneOp::PanelSelect { panel: 4, selected: None },
            SceneOp::Pointer(PointerShape::HAND),
            SceneOp::Notify(notification()),
            SceneOp::Dismiss(9),
        ],
    };
    vec![Message::Scene(Scene::Snapshot(snapshot)), Message::Scene(Scene::Delta(delta))]
}

pub fn strip_colors() -> StripColors {
    StripColors {
        line: [1, 2, 3],
        branch: [4, 5, 6],
        played: [7, 8, 9],
        snapshot: [10, 11, 12],
        playhead: [13, 14, 15],
        gap: [16, 17, 18],
    }
}

pub fn strip() -> Strip {
    Strip {
        left: 2,
        columns: 196,
        pieces: vec![(0, 400), (420, 1568)],
        played: 900,
        dots: vec![80, 300],
        head: Some(901),
        live: false,
        colors: strip_colors(),
    }
}

pub fn tree() -> Tree {
    let limb = Limb {
        x: 200,
        from: 0,
        to: 32,
        bend: 216,
        end: 640,
        pieces: vec![(201, 500), (520, 640)],
        dots: vec![260],
        played: 300,
        head: Some(301),
        lit: true,
    };
    let twig = Limb { x: 400, from: 33, to: 64, bend: 416, end: 480, played: 400, ..Limb::default() };
    Tree { limbs: vec![limb, twig], colors: strip_colors() }
}

pub fn image() -> Image {
    Image { id: 300, width: 2, height: 1, rgba: vec![255, 0, 0, 255, 0, 0, 255, 128] }
}

/// A detail with every graphic and every decoration, each field a value
/// of its own so the golden bytes pin the field order.
pub fn panel_detail() -> PanelDetail {
    let graphic = |row, col, cols, rows, graphic| PanelGraphic { row, col, cols, rows, graphic };
    let rect = Rect { left: -1, top: 2, width: 30, height: 4 };
    let (fill, track) = ([1, 2, 3, 255], [4, 5, 6, 64]);
    PanelDetail {
        panel: 4,
        graphics: vec![
            graphic(0, 1, 5, 2, Graphic::Keycap { legend: "Ctrl".into() }),
            graphic(1, 0, 2, 1, Graphic::Icon { symbol: Symbol::GEAR }),
            graphic(1, 2, 2, 1, Graphic::Image { image: 300, round: true }),
            graphic(2, 0, 2, 1, Graphic::Check { checked: true }),
            graphic(3, 0, 10, 1, Graphic::Progress { percent: Some(40), phase: 0, fill, track }),
            graphic(4, 0, 10, 1, Graphic::Progress { percent: None, phase: 15, fill, track }),
            graphic(5, 0, 3, 1, Graphic::Signal { bars: 2, of: 4, fill, track }),
            graphic(6, 0, 1, 1, Graphic::Arrow { fill: [9, 8, 7, 250] }),
            graphic(7, 0, 4, 3, Graphic::Phone { color: [200, 201, 202, 203] }),
            graphic(8, 0, 2, 1, Graphic::BranchMark { color: [70, 80, 90] }),
            graphic(9, 0, 12, 4, Graphic::Tree(tree())),
        ],
        decorations: vec![
            Decoration::Fill { rect, color: [10, 20, 30, 40], radius: 6 },
            Decoration::Outline { rect, color: [11, 21, 31, 41], radius: 7 },
            Decoration::Edge { row: 1, left: 2, right: 12, color: [12, 22, 32, 42] },
            Decoration::Rule { row: 3, left: 4, right: 13, color: [13, 23, 33, 43] },
            Decoration::Divider { col: 5, top: 6, bottom: 14, color: [14, 24, 34, 44] },
            Decoration::Seam { col: 7, top: 8, bottom: 15, color: [15, 25, 35, 45] },
            Decoration::Caret { row: 9, col: 10, color: [16, 26, 36, 46] },
            Decoration::Dots { row: 11, right: 28, colors: vec![[1, 1, 1], [2, 2, 2]], edge: [17, 27, 37, 47] },
            Decoration::Qr { rect, span: 4, modules: vec![0b1010_0101, 0xff] },
            Decoration::Selection { rect, tone: Tone::ACCENT, pressed: true },
        ],
        roles: vec![TargetRole { action: 1, role: Role::ROW }, TargetRole { action: 300, role: Role::DANGER }],
        base: [18, 28, 38, 48],
    }
}

/// What a `RICH_SCENE` client gets: a rich snapshot and a delta with every
/// op after `Dismiss`.
pub fn rich_scene() -> Vec<Message> {
    let snapshot = RichSnapshot {
        scene: SceneSnapshot {
            revision: 300,
            screen: viewer(),
            panels: vec![Panel { kind: PanelKind::TIMELINE_SHEET, ..panel() }],
            ..SceneSnapshot::default()
        },
        rich: Rich {
            details: vec![panel_detail()],
            images: vec![image()],
            camera: Camera { x: -200, y: 51 },
            strip: Some(strip()),
            overview: Some(Overview { selected: Some(2) }),
            reduced_motion: true,
            mode: Mode::Past(Past { branch: 2, time: 1_800_000_000_000_300, playing: true }),
            phone_windows: vec![2, 300],
        },
    };
    let delta = SceneDelta {
        revision: 301,
        ops: vec![
            SceneOp::Motion(Motion::Snap),
            SceneOp::PanelDetail(panel_detail()),
            SceneOp::Image(image()),
            SceneOp::Camera(Camera { x: 80, y: -50 }),
            SceneOp::Strip(Some(strip())),
            SceneOp::Strip(None),
            SceneOp::Overview(Some(Overview { selected: None })),
            SceneOp::Overview(None),
            SceneOp::ReducedMotion(false),
            SceneOp::Motion(Motion::Animate),
            SceneOp::Bounce(Edge::Left),
            SceneOp::Bounce(Edge::Right),
            SceneOp::Bounce(Edge::Top),
            SceneOp::Bounce(Edge::Bottom),
            SceneOp::Mode(Mode::Past(Past { branch: 300, time: 1_800_000_000_000_000, playing: false })),
            SceneOp::Mode(Mode::Live),
            SceneOp::PhoneWindows(vec![2, 300]),
            SceneOp::PhoneWindows(Vec::new()),
        ],
    };
    vec![Message::Scene(Scene::RichSnapshot(snapshot)), Message::Scene(Scene::Delta(delta))]
}

pub fn cursor() -> Cursor {
    Cursor { row: 3, col: 7, shape: CursorShape::Bar, blink: false, visible: true }
}

pub fn pane() -> Vec<Message> {
    let link = Run { style: Style { fg: Color::Indexed(4), bg: Color::Default, attrs: attrs::UNDERLINE }, text: "docs".into(), cols: 4, link: 1 };
    let snapshot = PaneSnapshot {
        pane: 1,
        revision: 40,
        size: GridSize { cols: 80, rows: 24 },
        top: 1000,
        history: 1000,
        rows: vec![row(vec![run(PLAIN, "$ ls"), link]), Row { runs: vec![run(PLAIN, "日本")], wrapped: true }, Row::default()],
        cursor: cursor(),
        selection: Some(Selection { start: CellPos { row: 1000, col: 0 }, end: CellPos { row: 1001, col: 3 }, rectangular: false }),
        links: vec![Hyperlink { id: 1, uri: "https://zydra.sh/docs".into() }],
        marks: vec![Mark { row: 1000, kind: MarkKind::Prompt }],
        modes: Modes { mouse: true, alt_screen: false, bracketed_paste: true },
        cwd: Some("/home/user".into()),
    };
    let delta = PaneDelta {
        pane: 1,
        revision: 41,
        ops: vec![
            PaneOp::Resize(GridSize { cols: 100, rows: 30 }),
            PaneOp::Rows { first: 2, rows: vec![row(vec![run(PLAIN, "ok")])] },
            PaneOp::Cells { row: 3, col: 2, runs: vec![run(PLAIN, "cargo")] },
            PaneOp::Scroll { top: 0, bottom: 30, lines: 2, history: true },
            PaneOp::Cursor(Cursor { shape: CursorShape::Block, ..cursor() }),
            PaneOp::Selection(None),
            PaneOp::Link(Hyperlink { id: 2, uri: "file:///tmp".into() }),
            PaneOp::DropLink(1),
            PaneOp::Mark(Mark { row: 1002, kind: MarkKind::Command { command: "ls".into() } }),
            PaneOp::Mark(Mark { row: 1003, kind: MarkKind::Finished { exit_code: -1 } }),
            PaneOp::History(500),
            PaneOp::Modes(Modes { mouse: false, alt_screen: true, bracketed_paste: false }),
            PaneOp::Cwd(None),
            PaneOp::Cursor(Cursor { shape: CursorShape::Underline, ..cursor() }),
            PaneOp::Cursor(Cursor { shape: CursorShape::Default, blink: true, visible: false, ..cursor() }),
        ],
    };
    let page = HistoryPage { pane: 1, revision: 41, start: 900, first_existing: 880, rows: vec![row(vec![run(PLAIN, "old")])] };
    [Pane::Snapshot(snapshot), Pane::Delta(delta), Pane::History(page)].into_iter().map(Message::Pane).collect()
}

pub fn tile() -> Vec<Message> {
    // A keyframe split over two frames, then a one-rect commit.
    let top = Damage {
        window: 2,
        commit: 7,
        keyframe: true,
        last: false,
        width: 320,
        height: 200,
        rect: PixelRect { x: 0, y: 0, width: 320, height: 100 },
        format: TileFormat::Png,
        data: vec![0x89, b'P', b'N', b'G'],
    };
    let bottom = Damage { last: true, rect: PixelRect { x: 0, y: 100, width: 320, height: 100 }, ..top.clone() };
    let rgba = Damage {
        window: 2,
        commit: 8,
        keyframe: false,
        last: true,
        width: 320,
        height: 200,
        rect: PixelRect { x: 10, y: 20, width: 1, height: 2 },
        format: TileFormat::Rgba,
        data: vec![1, 2, 3, 255, 4, 5, 6, 255],
    };
    [Tile::Size { window: 2, width: 320, height: 200 }, Tile::Damage(top), Tile::Damage(bottom), Tile::Damage(rgba)]
        .into_iter()
        .map(Message::Tile)
        .collect()
}

pub fn pos() -> PointerPos {
    PointerPos { col: 40, row: 10, px: Some((100, 60)) }
}

pub fn input() -> Vec<Message> {
    let key = |key: &str, code: &str, mods, text: &str, action| {
        InputEvent::Key(Key { key: key.into(), code: code.into(), mods, text: text.into(), action })
    };
    let pointer = |button, action| InputEvent::Pointer(Pointer { pos: pos(), button, action, mods: mods::SHIFT });
    [
        // An AZERTY "a", a dead key and a numpad Enter: key, code and text
        // differ from their neighbours so the golden bytes pin their order.
        key("a", "KeyQ", 0, "a", KeyAction::Press),
        key("Dead", "BracketLeft", mods::SHIFT, "¨", KeyAction::Repeat),
        key("Enter", "NumpadEnter", mods::CTRL, "", KeyAction::Release),
        InputEvent::Text { text: "héllo\n".into(), paste: true },
        pointer(Button::None, PointerAction::Move),
        pointer(Button::Left, PointerAction::Press),
        pointer(Button::Middle, PointerAction::Release),
        pointer(Button::Right, PointerAction::Press),
        pointer(Button::Back, PointerAction::Press),
        InputEvent::Pointer(Pointer { pos: PointerPos { px: None, ..pos() }, button: Button::Forward, action: PointerAction::Press, mods: 0 }),
        InputEvent::Scroll(Scroll { pos: pos(), dx: 0, dy: -3, mods: 0 }),
        InputEvent::Focus { window: 2 },
        InputEvent::Resize(Screen { cols: 120, rows: 40, cell_width: 0, cell_height: 0 }),
        InputEvent::PanelAction { panel: 4, action: 1 },
        InputEvent::Workspace(WorkspaceCommand::Activate(2)),
        InputEvent::Workspace(WorkspaceCommand::Previous),
        InputEvent::Workspace(WorkspaceCommand::Next),
        InputEvent::History(HistoryRequest { pane: 1, start: 900, count: 100 }),
        InputEvent::Launcher,
    ]
    .into_iter()
    .map(|event| Message::Input(Input { scene: 301, pane: 41, event }))
    .collect()
}

pub fn clipboard() -> Vec<Message> {
    [
        ClipboardMessage::Copy { target: ClipboardTarget::Clipboard, text: "héllo\n\tworld".into() },
        ClipboardMessage::Copy { target: ClipboardTarget::Primary, text: String::new() },
    ]
    .into_iter()
    .map(Message::Clipboard)
    .collect()
}

/// A data paste in two pieces (`Capability::DATA_PASTE`). Not part of
/// `input()`: the golden bytes there are the inputs version 1 shipped with.
pub fn data_paste() -> Vec<Message> {
    let piece = |offset, data: &[u8]| PasteData { id: 7, mime: "image/png".into(), how: PasteAs::KEY, size: 300, offset, data: data.to_vec() };
    [piece(256, &[1, 2, 3, 4]), PasteData { how: PasteAs::PATH, mime: "image/jpeg".into(), ..piece(0, &[0xff, 0xd8, 0xff]) }]
        .into_iter()
        .map(|piece| Message::Input(Input { scene: 301, pane: 41, event: InputEvent::PasteData(piece) }))
        .collect()
}

/// A recipe launch (`Capability::LAUNCH_RECIPE`), the input after the data
/// paste. Not part of `input()` either.
pub fn launch_recipe() -> Vec<Message> {
    vec![Message::Input(Input { scene: 301, pane: 41, event: InputEvent::LaunchRecipe { recipe: "full-bot".into() } })]
}

/// The host menus (family 6, `Capability::VIEW_MENUS`): every variant, a
/// page with an item of each kind.
#[cfg(feature = "view")]
pub fn view() -> Vec<Message> {
    use zydra_proto::view::{
        Act, Binding, Invoke, Invoked, KeyMap, MenuDelta, MenuItem, MenuOpen, MenuPage, MenuTree, Outcome, View, page,
    };
    let item = |id, act, page, key: &str| MenuItem { id, act, page, key: key.into() };
    let main = MenuPage {
        id: page::MAIN,
        parent: 0,
        back_to: 0,
        panel: Panel {
            id: 0,
            kind: PanelKind::MENU,
            rect: Rect { left: 3, top: 1, width: 20, height: 4 },
            rows: vec![row(vec![run(Style::default(), "Launch")])],
            targets: vec![HitTarget { rect: Rect { left: 1, top: 1, width: 18, height: 1 }, action: 1 }],
            selected: Some(1),
            caret: None,
            glass: true,
        },
        detail: None,
        model: None,
        items: vec![
            item(1, Act::INVOKE, 0, "l"),
            item(2, Act::STAY, 0, ""),
            item(3, Act::TOGGLE, 0, ""),
            item(4, Act::PAGE, page::SETTINGS, "s"),
            item(5, Act::BACK, 0, ""),
            item(6, Act::HANDOFF, 0, ""),
            item(7, Act::NONE, 0, ""),
        ],
        selected: 1,
    };
    [
        View::KeyMap(KeyMap { bindings: vec![Binding { command: "menu".into(), chords: vec!["alt+m".into()], opens: page::MAIN }] }),
        View::Menus(MenuTree { rev: 1, pages: vec![main.clone()], images: vec![Image { id: 1, width: 1, height: 1, rgba: vec![1, 2, 3, 4] }] }),
        View::MenuDelta(MenuDelta { base: 1, rev: 2, pages: vec![MenuPage { id: page::window(9), ..main }], removed: vec![page::LOOK], images: Vec::new() }),
        View::Open(MenuOpen { page: page::WORKSPACES, selected: 3 }),
        View::Invoked(Invoked { seq: 4, outcome: Outcome::REFUSED }),
        View::Invoke(Invoke { seq: 4, rev: 2, page: page::MAIN, item: 1 }),
        View::Resync,
    ]
    .into_iter()
    .map(Message::View)
    .collect()
}

/// The provider family (family 7, `Capability::WINDOW_PROVIDER`): every
/// variant and every op, windows of both kinds.
#[cfg(feature = "provider")]
pub fn provider() -> Vec<Message> {
    use zydra_proto::provider::{
        Provide, ProvidedWindow, Provider, ProviderCard, ProviderDelta, ProviderOp, ProviderSnapshot, WindowEvent, WindowInput,
        WindowSize, window_flags,
    };
    let size = |cols, rows| WindowSize { cols, rows, width_px: u32::from(cols) * 9, height_px: u32::from(rows) * 18 };
    let terminal = ProvidedWindow {
        handle: 1,
        id: "pane-1".into(),
        app: "terminal".into(),
        app_id: String::new(),
        title: "zsh".into(),
        icon: 0,
        content: Content::Cells { pane: 4 },
        size: size(80, 24),
        min: None,
        parent: None,
        at: CellPoint::default(),
        flags: window_flags::ATTENTION,
    };
    let picture = ProvidedWindow {
        handle: 2,
        id: "pane-1-picture-2".into(),
        app: "picture".into(),
        content: Content::Pixels,
        size: size(10, 4),
        parent: Some(1),
        at: CellPoint { row: 2, col: 3 },
        flags: window_flags::OVERLAY,
        ..ProvidedWindow::default()
    };
    let browser = ProvidedWindow {
        handle: 3,
        id: "pane-3".into(),
        app: "browser".into(),
        app_id: "firefox".into(),
        title: "Zydra".into(),
        icon: 1,
        content: Content::Pixels,
        size: size(100, 30),
        min: Some(size(20, 5)),
        parent: None,
        at: CellPoint::default(),
        flags: 0,
    };
    let model = zydra_proto::scene::PanelModel { panel: 40, title: "Allow?".into(), body: vec!["Claude wants to type".into()], ..Default::default() };
    let card = ProviderCard { window: Some(1), model, cells: None };
    let icon = Image { id: 1, width: 1, height: 1, rgba: vec![1, 2, 3, 4] };
    let notification = Notification { id: 9, window: Some(1), app: "terminal".into(), title: "done".into(), body: "make".into() };
    let input = |event| Provider::Input(WindowInput { window: 3, revision: 2, pane: 0, event });
    [
        Provider::Snapshot(ProviderSnapshot {
            revision: 1,
            theme: theme(),
            windows: vec![terminal.clone(), picture, browser.clone()],
            focus: Some(1),
            pointer: PointerShape::TEXT,
            notifications: vec![notification.clone()],
            cards: vec![card.clone()],
            images: vec![icon.clone()],
            docks: Vec::new(),
            chats: Vec::new(),
        }),
        Provider::Delta(ProviderDelta {
            revision: 2,
            ops: vec![
                ProviderOp::Window(browser),
                ProviderOp::RemoveWindow(2),
                ProviderOp::Title { window: 1, title: "vim".into() },
                ProviderOp::Size { window: 3, size: size(60, 20) },
                ProviderOp::Flags { window: 1, flags: 0 },
                ProviderOp::Focus(Some(3)),
                ProviderOp::Theme(theme()),
                ProviderOp::Pointer(PointerShape::HAND),
                ProviderOp::Notify(notification),
                ProviderOp::Dismiss(9),
                ProviderOp::Card(card),
                ProviderOp::RemoveCard { window: Some(1), panel: 40 },
                ProviderOp::Image(icon),
            ],
        }),
        Provider::Provide(Provide { window: 3, size: size(60, 20) }),
        Provider::Hide { window: 1 },
        input(WindowEvent::Key(Key { key: "a".into(), code: "KeyA".into(), mods: mods::CTRL, text: String::new(), action: KeyAction::Press })),
        input(WindowEvent::Text { text: "ls\n".into(), paste: true }),
        input(WindowEvent::Pointer(Pointer { pos: PointerPos { col: 3, row: 4, px: Some((30, 75)) }, button: Button::Left, action: PointerAction::Press, mods: 0 })),
        input(WindowEvent::Scroll(Scroll { pos: PointerPos { col: 1, row: 2, px: None }, dx: 0, dy: -3, mods: mods::SHIFT })),
        Provider::Focus { window: Some(3) },
        Provider::Focus { window: None },
        Provider::CardAction { window: Some(1), panel: 40, action: 2 },
    ]
    .into_iter()
    .map(Message::Provider)
    .collect()
}

/// Every sample, all families.
pub fn all() -> Vec<Message> {
    let mut all = [control(), scene(), rich_scene(), pane(), tile(), input(), data_paste(), launch_recipe(), clipboard()].concat();
    #[cfg(feature = "view")]
    all.extend(view());
    #[cfg(feature = "provider")]
    all.extend(provider());
    all
}

pub fn frames(messages: &[Message]) -> Vec<u8> {
    let mut out = Vec::new();
    for message in messages {
        message.encode(&mut out).unwrap();
    }
    out
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// A tiny deterministic generator (xorshift64).
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}
