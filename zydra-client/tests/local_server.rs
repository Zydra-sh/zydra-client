// SPDX-License-Identifier: AGPL-3.0-only
//! The local server end to end: a server in a temporary
//! directory with `ZYDRA_LOCAL_SHELL` set to a stand-in program, driven by
//! a protocol client on `zydra_proto::client::Session` and its `Mirror`:
//! echo, DSR and DA, titles, OSC 52, Tiling keys, detach, takeover,
//! security and lifetime (milestone 1), and Cosmoja (milestone 3).
#![cfg(unix)]

use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use zydra_proto::client::{Framing, Session};
use zydra_proto::control::{Capability, Close, Control, DeviceKind, Hello, TerminalColors, close};
use zydra_proto::cosmoja::{Cosmoja, CosmojaInput, Drag, DragPhase, Geometry, LayoutMode, Point, SnapZone, WindowAction, WindowState};
use zydra_proto::input::{Button, HistoryRequest, Input, InputEvent, Key, KeyAction, Pointer, PointerAction, PointerPos, mods};
use zydra_proto::pane::MarkKind;
use zydra_proto::scene::SceneSnapshot;
use zydra_proto::{Message, Screen};

const ZYDRA: &str = env!("CARGO_BIN_EXE_zydra");
const WAIT: Duration = Duration::from_secs(15);

static NEXT: AtomicU32 = AtomicU32::new(0);

/// A private scratch directory, removed afterwards. It lives in `/tmp`, not
/// `$TMPDIR`: a nested nix-shell's `$TMPDIR` left no room for a socket path
/// within `SUN_LEN`.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = Path::new("/tmp").join(format!("zydra-local-server-{}-{n}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `zydra --local-server` running `body` (a `/bin/sh` script) in its windows.
struct Server {
    scratch: Scratch,
    child: Child,
    socket: PathBuf,
}

impl Server {
    fn start(name: &str, body: &str) -> Self {
        Self::start_with(name, body, |_| {})
    }

    fn start_with(name: &str, body: &str, prepare: impl FnOnce(&Path)) -> Self {
        let scratch = Scratch::new(name);
        let program = scratch.0.join("program");
        std::fs::write(&program, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let runtime = scratch.0.join("run");
        std::fs::DirBuilder::new().mode(0o700).create(&runtime).unwrap();
        prepare(&runtime);
        let socket = runtime.join("zydra").join("test.sock");
        let child = Self::launch(&scratch.0, &socket);
        Self { scratch, child, socket }
    }

    fn launch(scratch: &Path, socket: &Path) -> Child {
        // In `/`, not the crate: a first window prints before the viewer
        // attaches, at the server's default width, and a line longer than
        // the viewer's width (the crate's path) reflows with its start in
        // the history, out of the screen the tests read.
        // `bin` in the scratch directory comes first on PATH (stand-in
        // agents).
        let path = std::env::join_paths(std::iter::once(scratch.join("bin")).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
        Command::new(ZYDRA)
            .current_dir("/")
            .arg("--local-server")
            .arg(socket)
            .env("XDG_RUNTIME_DIR", scratch.join("run"))
            .env("XDG_STATE_HOME", scratch.join("state"))
            .env("XDG_CONFIG_HOME", scratch.join("config"))
            .env("HOME", scratch)
            .env("PATH", path)
            .env("ZYDRA_LOCAL_SHELL", scratch.join("program"))
            .env("ZYDRA_START", "shell")
            .env_remove("ZYDRA_LOCAL_COLUMNS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    /// SIGKILL, then a new server on the same socket and state.
    fn kill_and_start_again(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.child = Self::launch(&self.scratch.0, &self.socket);
    }

    /// The session's saved layout: `test.json` beside `test.sock`'s name.
    fn saved(&self) -> Option<serde_json::Value> {
        let text = std::fs::read_to_string(self.scratch.0.join("state").join("zydra").join("test.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.scratch.0.join("state").join("zydra").join("local-server.log")).unwrap_or_default()
    }

    /// `NAME.info`'s words: pid, version, window count.
    fn info(&self) -> Vec<String> {
        std::fs::read_to_string(self.socket.with_extension("info")).unwrap_or_default().split_whitespace().map(str::to_owned).collect()
    }

    /// Waits until `NAME.info` names `windows` windows.
    fn until_info_windows(&self, windows: usize) {
        let deadline = Instant::now() + WAIT;
        while self.info().get(2) != Some(&windows.to_string()) {
            assert!(Instant::now() < deadline, "NAME.info never named {windows} windows: {:?}", self.info());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn connect(&self) -> Viewer {
        self.connect_with(&[Capability::RICH_SCENE, Capability::CLIPBOARD])
    }

    /// A viewer that draws Cosmoja's chrome itself, as the native client.
    fn connect_cosmoja(&self) -> Viewer {
        self.connect_with(&[Capability::RICH_SCENE, Capability::CLIPBOARD, Capability::COSMOJA, Capability::COSMOJA_INPUT])
    }

    fn connect_with(&self, capabilities: &[Capability]) -> Viewer {
        let deadline = Instant::now() + WAIT;
        loop {
            match UnixStream::connect(&self.socket) {
                Ok(stream) => return Viewer::new(stream, capabilities),
                Err(error) if Instant::now() > deadline => panic!("no server on {}: {error}\n{}", self.socket.display(), self.log()),
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }

    fn wait_exit(&mut self, within: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().unwrap() {
                return Some(status);
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A protocol client: `Session` over the socket, its mirror and what the
/// server sent besides the scene and panes.
struct Viewer {
    stream: UnixStream,
    session: Session,
    eof: bool,
    resyncs: usize,
    clipboard: Vec<String>,
    close: Option<Close>,
    /// Every scene change the session reported, oldest first.
    changes: Vec<zydra_proto::client::SceneChange>,
    /// The window of every finished tile commit, oldest first.
    tiles: Vec<u32>,
}

impl Viewer {
    fn new(mut stream: UnixStream, capabilities: &[Capability]) -> Self {
        stream.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let mut session = Session::new(Framing::Stream);
        let hello = Hello {
            protocol: 1,
            client: "local-server-test".into(),
            version: "0".into(),
            device: DeviceKind::DESKTOP,
            viewer: Screen { cols: 100, rows: 30, cell_width: 10, cell_height: 20 },
            capabilities: capabilities.to_vec(),
        };
        let frame = session.encode(Message::Control(Control::Hello(hello))).unwrap();
        stream.write_all(&frame).unwrap();
        Self { stream, session, eof: false, resyncs: 0, clipboard: Vec::new(), close: None, changes: Vec::new(), tiles: Vec::new() }
    }

    /// Reads what arrived and answers what the session queued.
    fn pump(&mut self) {
        let mut buffer = [0; 64 << 10];
        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => {
                    self.eof = true;
                    return;
                }
                Ok(count) => {
                    let events = self.session.feed(&buffer[..count]).expect("the server keeps the protocol");
                    assert!(events.error.is_none(), "protocol error: {:?}", events.error);
                    self.resyncs += events.resyncs.len();
                    self.clipboard.extend(events.clipboard.into_iter().map(|copy| copy.text));
                    if events.close.is_some() {
                        self.close = events.close;
                    }
                    self.changes.extend(events.scene);
                    self.tiles.extend(events.tiles.iter().map(|ready| ready.window));
                    for frame in self.session.take_outgoing() {
                        let _ = self.stream.write_all(&frame);
                    }
                }
                Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return,
                Err(_) => {
                    self.eof = true;
                    return;
                }
            }
        }
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + WAIT;
        loop {
            self.pump();
            if done(self) {
                return;
            }
            if Instant::now() > deadline || (self.eof && !done(self)) {
                panic!("waiting for {what}: eof {}, close {:?}, screen:\n{}", self.eof, self.close, self.screen());
            }
        }
    }

    fn scene(&self) -> Option<&SceneSnapshot> {
        self.session.mirror().scene()
    }

    fn handles(&self) -> Vec<u32> {
        self.scene().map(|scene| scene.windows.iter().map(|window| window.handle).collect()).unwrap_or_default()
    }

    fn pane_text(&self, pane: u32) -> String {
        let Some(mirror) = self.session.mirror().pane(pane) else { return String::new() };
        let top = mirror.top();
        (0..u64::from(mirror.size().rows))
            .filter_map(|index| mirror.row(top + index))
            .map(|row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>().trim_end().to_owned())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every window's screen.
    fn screen(&self) -> String {
        self.handles().into_iter().map(|handle| format!("[{handle}]\n{}", self.pane_text(handle))).collect::<Vec<_>>().join("\n")
    }

    fn shows(&self, text: &str) -> bool {
        self.screen().contains(text)
    }

    fn send(&mut self, event: InputEvent) {
        let scene = self.scene().map_or(0, |scene| scene.revision);
        let frame = self.session.encode(Message::Input(Input { scene, pane: 0, event })).unwrap();
        self.stream.write_all(&frame).unwrap();
    }

    /// A key's press and release, as Kitty reports them.
    fn key(&mut self, key: &str, code: &str, mods: u8) {
        self.press(key, code, mods);
        self.send_key(key, code, mods, KeyAction::Release);
    }

    /// A key's press alone, as a terminal without release reports (tmux).
    fn press(&mut self, key: &str, code: &str, mods: u8) {
        self.send_key(key, code, mods, KeyAction::Press);
    }

    fn send_key(&mut self, key: &str, code: &str, mods: u8, action: KeyAction) {
        let text = if mods == 0 && key.chars().count() == 1 { key.to_owned() } else { String::new() };
        self.send(InputEvent::Key(Key { key: key.into(), code: code.into(), mods, text, action }));
    }

    /// Alt+P, then Enter on the launcher's first row: a new terminal.
    fn open_terminal(&mut self) {
        self.key("p", "KeyP", mods::ALT);
        self.key("Enter", "Enter", 0);
    }

    fn type_line(&mut self, line: &str) {
        for char in line.chars() {
            let code = if char.is_ascii_alphabetic() { format!("Key{}", char.to_ascii_uppercase()) } else { String::new() };
            self.key(&char.to_string(), &code, 0);
        }
        self.key("Enter", "Enter", 0);
    }

    fn cosmoja(&self) -> Option<&Cosmoja> {
        self.session.mirror().cosmoja()
    }

    fn is_cosmoja(&self) -> bool {
        self.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::COSMOJA)
    }

    /// Each floating window's handle, geometry and state, by handle.
    fn floats(&self) -> Vec<(u32, Geometry, WindowState)> {
        let mut floats: Vec<_> = self.cosmoja().map(|cosmoja| cosmoja.windows.iter().map(|window| (window.handle, window.geometry, window.state)).collect()).unwrap_or_default();
        floats.sort_by_key(|float| float.0);
        floats
    }

    /// Alt+Shift+C: Tiling to Cosmoja or back.
    fn switch_layout(&mut self) {
        self.key("c", "KeyC", mods::ALT | mods::SHIFT);
    }

    fn drag(&mut self, window: u32, geometry: Geometry, pointer: Point, phase: DragPhase) {
        self.send(InputEvent::Cosmoja(CosmojaInput::Drag(Drag { window, edges: 0, geometry, pointer, phase })));
    }
}

const ECHO: &str = "stty -echo; printf 'ready\\n'; while IFS= read -r line; do printf 'got:%s\\n' \"$line\"; done";

#[test]
fn a_key_reaches_the_program_and_its_output_comes_back_as_rows() {
    let server = Server::start("echo", ECHO);
    let mut viewer = server.connect();
    viewer.until("the program's first line", |viewer| viewer.shows("ready"));
    viewer.type_line("hi");
    viewer.until("the echo", |viewer| viewer.shows("got:hi"));
    viewer.type_line("again");
    viewer.until("the second echo", |viewer| viewer.shows("got:again"));
    assert_eq!(viewer.resyncs, 0, "the mirror never resyncs");
}

/// A client that sends its terminal's colours gets the desktop in them
/// (plain Zydra's default: Zydra colours are off without ZPKM):
/// the scene's theme, and the programs' colour queries, as the guest
/// draws in the colours the owner's terminal reports.
#[test]
fn the_terminals_colours_become_the_desktops() {
    let body = r#"stty raw -echo
printf 'ready\r\n'
dd bs=1 count=1 2>/dev/null >/dev/null
printf '\033]11;?\033\\'
bg=$(dd bs=1 count=25 2>/dev/null | tr -d '\033')
printf '\r\nbg:%s\r\n' "$bg"
sleep 60"#;
    let server = Server::start("colors", body);
    let mut viewer = server.connect_with(&[Capability::RICH_SCENE, Capability::CLIPBOARD, Capability::TERMINAL_COLORS]);
    viewer.until("the program", |viewer| viewer.shows("ready"));
    let mut palette = [[0x11; 3]; 16];
    palette[4] = [0x26, 0x8b, 0xd2];
    let colors = TerminalColors { foreground: [0x83, 0x94, 0x96], background: [0x00, 0x2b, 0x36], palette };
    let frame = viewer.session.encode(Message::Control(Control::TerminalColors(colors))).expect("granted");
    viewer.stream.write_all(&frame).unwrap();
    viewer.until("the theme", |viewer| viewer.scene().is_some_and(|scene| scene.theme.background == colors.background));
    let theme = &viewer.scene().unwrap().theme;
    assert_eq!((theme.foreground, theme.palette), (colors.foreground, colors.palette));
    assert_eq!(theme.selection, palette[4], "the interface accent is the terminal's blue");
    viewer.key("x", "KeyX", 0);
    viewer.until("the answer", |viewer| viewer.shows("bg:"));
    let screen = viewer.screen();
    assert!(screen.contains("bg:]11;rgb:0000/2b2b/3636"), "{screen}");
}

/// Zydra colours (on by default where ZPKM is installed, owner
/// 2026-12-22; here from the file): whatever a dark
/// terminal reports, the desktop draws in the brand's dark scheme and tells
/// its programs the brand's terminal colours; the accent is the brand
/// purple. A light terminal gets the light scheme.
#[test]
fn zydra_colours_put_the_desktop_in_the_brands_scheme() {
    use zydra_desktop_paint::brand::{DARK, LIGHT};
    let body = r#"stty raw -echo
printf 'ready\r\n'
dd bs=1 count=1 2>/dev/null >/dev/null
printf '\033]11;?\033\\'
bg=$(dd bs=1 count=25 2>/dev/null | tr -d '\033')
printf '\r\nbg:%s\r\n' "$bg"
sleep 60"#;
    for (name, background, brand) in [("brand-dark", [0x00, 0x2b, 0x36], DARK), ("brand-light", [0xf4, 0xf1, 0xea], LIGHT)] {
        let server = Server::start_with(name, body, |runtime| write_file(&config_file(runtime), "zydra_colors = true\n"));
        let mut viewer = server.connect_with(&[Capability::RICH_SCENE, Capability::CLIPBOARD, Capability::TERMINAL_COLORS]);
        viewer.until("the program", |viewer| viewer.shows("ready"));
        let colors = TerminalColors { foreground: [0x83, 0x94, 0x96], background, palette: [[0x11; 3]; 16] };
        let frame = viewer.session.encode(Message::Control(Control::TerminalColors(colors))).expect("granted");
        viewer.stream.write_all(&frame).unwrap();
        viewer.until("the brand's theme", |viewer| viewer.scene().is_some_and(|scene| scene.theme.background == brand.terminal.background));
        let theme = &viewer.scene().unwrap().theme;
        assert_eq!((theme.foreground, theme.palette), (brand.terminal.foreground, brand.terminal.palette), "{name}");
        assert_eq!(theme.selection, brand.purple, "{name}: the accent is the brand's purple");
        viewer.key("x", "KeyX", 0);
        viewer.until("the answer", |viewer| viewer.shows("bg:"));
        let [r, g, b] = brand.terminal.background;
        let answer = format!("bg:]11;rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}");
        assert!(viewer.screen().contains(&answer), "{name}: {}", viewer.screen());
    }
}

/// The colours go only where the server granted them: a client that did
/// not offer them cannot send them.
#[test]
fn terminal_colours_need_the_grant() {
    let server = Server::start("colors-ungranted", ECHO);
    let mut viewer = server.connect();
    viewer.until("the program", |viewer| viewer.shows("ready"));
    let colors = TerminalColors { foreground: [1; 3], background: [2; 3], palette: [[3; 3]; 16] };
    assert!(viewer.session.encode(Message::Control(Control::TerminalColors(colors))).is_err());
}

/// After the first scene the desktop goes as what changed, so the client
/// eases a focus move instead of jumping; a move towards an edge with
/// nothing there says so (the client bounces), as the guest sends both.
#[test]
fn focus_moves_go_as_deltas_and_an_empty_edge_bounces() {
    use zydra_proto::scene::{Edge, Motion};
    let server = Server::start("motion", ECHO);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.open_terminal();
    viewer.until("two windows", |viewer| viewer.handles().len() == 2);
    let focused = viewer.scene().unwrap().focus;
    viewer.changes.clear();
    viewer.key("h", "KeyH", mods::ALT);
    viewer.until("the focus move", |viewer| viewer.scene().is_some_and(|scene| scene.focus != focused));
    assert!(viewer.changes.iter().all(|change| !change.snapshot && change.motion == Motion::Animate), "{:?}", viewer.changes);
    viewer.changes.clear();
    viewer.key("h", "KeyH", mods::ALT);
    viewer.until("the bounce", |viewer| viewer.changes.iter().any(|change| change.bounce == Some(Edge::Left)));
}

#[test]
fn dsr_and_da_queries_get_answers() {
    let body = r#"stty raw -echo
printf 'go\033[6n'
dsr=$(dd bs=1 count=6 2>/dev/null | od -An -c | tr -s ' ')
printf '\033[c'
da=$(dd bs=1 count=9 2>/dev/null | od -An -c | tr -s ' ')
printf '\r\ndsr:%s\r\nda:%s\r\n' "$dsr" "$da"
sleep 60"#;
    let server = Server::start("queries", body);
    let mut viewer = server.connect();
    viewer.until("both answers", |viewer| viewer.shows("da:"));
    let screen = viewer.screen();
    assert!(screen.contains("dsr: 033 [ 1 ; 3 R"), "{screen}");
    // Level 2 with ANSI colour (22): `kitten icat` waits for an attribute
    // list after a bare `?6c`.
    assert!(screen.contains("da: 033 [ ? 6 2 ; 2 2 c"), "{screen}");
}

#[test]
fn osc_52_stores_reach_the_clipboard_and_reads_get_nothing() {
    let body = r#"stty raw -echo
printf 'ready\r\n'
dd bs=1 count=1 >/dev/null 2>&1
printf '\033]52;c;aGVsbG8=\007'
printf '\033]52;c;?\007\033[6n'
reply=$(dd bs=1 count=6 2>/dev/null | od -An -c | tr -s ' ')
printf 'reply:%s\r\n' "$reply"
sleep 60"#;
    let server = Server::start("osc52", body);
    let mut viewer = server.connect();
    // The copy goes to the client attached when the program writes it.
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.key("x", "KeyX", 0);
    viewer.until("the reply line", |viewer| viewer.shows("reply:"));
    viewer.until("the copy", |viewer| !viewer.clipboard.is_empty());
    assert_eq!(viewer.clipboard, ["hello"]);
    // The first bytes the program read are the DSR answer: the read was
    // refused without a byte.
    assert!(viewer.shows("reply: 033 [ 2 ; 1 R"), "{}", viewer.screen());
}

#[test]
fn a_programs_title_names_its_window() {
    let server = Server::start("title", "printf '\\033]2;my title\\007ready\\n'; sleep 60");
    let mut viewer = server.connect();
    viewer.until("the title", |viewer| viewer.scene().is_some_and(|scene| scene.windows.iter().any(|window| window.title == "my title")));
    let bar = &viewer.scene().unwrap().panels[0];
    let text: String = bar.rows[0].runs.iter().map(|run| run.text.as_str()).collect();
    assert!(text.contains("my title"), "{text}");
}

#[test]
fn tiling_keys_open_focus_and_move_columns() {
    let server = Server::start("tiling", ECHO);
    let mut viewer = server.connect();
    viewer.until("one window", |viewer| viewer.handles().len() == 1 && viewer.shows("ready"));
    let first = viewer.handles()[0];
    viewer.open_terminal();
    viewer.until("a second window", |viewer| viewer.handles().len() == 2);
    let scene = viewer.scene().unwrap();
    let second = scene.focus.unwrap();
    assert_ne!(second, first);
    let place = |viewer: &Viewer, handle| viewer.scene().unwrap().windows.iter().find(|window| window.handle == handle).unwrap().place;
    assert_eq!((place(&viewer, first).column, place(&viewer, second).column), (0, 1));
    // `zydra ls` reads the count without connecting.
    server.until_info_windows(2);
    assert_eq!(server.info()[1], env!("CARGO_PKG_VERSION"));
    // The focused column shows whole, the one before peeks in at the left.
    let focused = place(&viewer, second).chrome.unwrap().tile;
    assert!(focused.left > 0 && focused.left + i32::from(focused.width) < 100, "{focused:?}");
    viewer.key("h", "KeyH", mods::ALT);
    viewer.until("focus on the first", |viewer| viewer.scene().unwrap().focus == Some(first));
    viewer.key("l", "KeyL", mods::ALT | mods::SHIFT);
    viewer.until("the first moved right", |viewer| place(viewer, first).column == 1);
    // The new window runs the program too, and keys go to the focused one.
    viewer.type_line("left");
    viewer.until("the moved window's echo", |viewer| viewer.pane_text(first).contains("got:left"));
    assert!(!viewer.pane_text(second).contains("got:left"));
}

/// The program draws a Kitty picture (a 2x2 red square) before it echoes.
const PICTURE: &str = "stty -echo; printf '\\033_Ga=T,q=2,f=32,s=2,v=2;/wAA//8AAP//AAD//wAA/w==\\033\\\\'; printf 'ready\\n'; while IFS= read -r line; do printf 'got:%s\\n' \"$line\"; done";

/// A pane's Kitty picture (its overlay window) leaves the scene while
/// another window is fullscreen over its window, and comes back with its
/// pixels when fullscreen ends. The client lets a picture go when its
/// window leaves the scene, so the server sends it whole again (it came
/// back blank). Before that the picture stayed in the scene and showed
/// over the fullscreen window (the owner, 2026-12-21).
#[test]
fn a_panes_picture_under_a_fullscreen_window_leaves_and_comes_back_whole() {
    let server = Server::start("picture", PICTURE);
    let mut viewer = server.connect();
    let is_picture = |window: &zydra_proto::scene::Window| window.flags & zydra_proto::scene::window_flags::OVERLAY != 0;
    let windows = |viewer: &Viewer| -> Vec<u32> { viewer.scene().map_or_else(Vec::new, |scene| scene.windows.iter().filter(|window| !is_picture(window)).map(|window| window.handle).collect()) };
    // Window `owner`'s pictures in the scene, each with whether the
    // client holds its pixels.
    let pictures = |viewer: &Viewer, owner: u32| -> Vec<bool> {
        let Some(scene) = viewer.scene() else { return Vec::new() };
        scene.windows.iter().filter(|window| is_picture(window) && window.place.column == owner).map(|window| viewer.session.mirror().tile(window.handle).and_then(|tile| tile.last_commit()).is_some()).collect()
    };
    viewer.until("one window", |viewer| windows(viewer).len() == 1);
    let first = windows(&viewer)[0];
    viewer.until("its picture, drawn", |viewer| pictures(viewer, first) == [true]);
    viewer.open_terminal();
    viewer.until("a second window", |viewer| windows(viewer).len() == 2);
    viewer.key("f", "KeyF", mods::ALT);
    viewer.until("no picture of the first under the fullscreen second", |viewer| pictures(viewer, first).is_empty());
    viewer.key("f", "KeyF", mods::ALT);
    viewer.until("the first's picture back, drawn", |viewer| pictures(viewer, first) == [true]);
    assert_eq!(viewer.resyncs, 0, "the mirror never resyncs");
}

/// Alt+Space's overview as the guest's: it opens on the focused window
/// (`Rich::overview`), the arrows move the selection, Enter focuses the
/// selected window and closes it, Escape and Alt+Space close it with the
/// focus where it was, a card's click focuses its window, and no key
/// reaches a program while it is open.
#[test]
fn alt_space_opens_the_overview_whose_keys_move_focus_and_close_it() {
    let server = Server::start("overview", ECHO);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.handles().len() == 1 && viewer.shows("ready"));
    let first = viewer.handles()[0];
    viewer.open_terminal();
    viewer.until("a second window", |viewer| viewer.handles().len() == 2);
    let second = viewer.scene().unwrap().focus.unwrap();
    let selected = |viewer: &Viewer| viewer.session.mirror().rich().and_then(|rich| rich.overview).map(|overview| overview.selected);
    let focus = |viewer: &Viewer| viewer.scene().unwrap().focus;
    viewer.key(" ", "Space", mods::ALT);
    viewer.until("the overview on the focused window", |viewer| selected(viewer) == Some(Some(second)));
    // Its key hint shows below the cards.
    let hint = viewer.scene().unwrap().panels.iter().find(|panel| panel.kind == zydra_proto::scene::PanelKind::OVERVIEW).cloned().unwrap();
    assert!(hint.rows[0].runs.iter().any(|run| run.text.contains("select")), "{hint:?}");
    viewer.key("ArrowLeft", "ArrowLeft", 0);
    viewer.until("the selection on the first", |viewer| selected(viewer) == Some(Some(first)));
    viewer.key("x", "KeyX", 0);
    viewer.key("Enter", "Enter", 0);
    viewer.until("the first focused, the overview closed", |viewer| selected(viewer).is_none() && focus(viewer) == Some(first));
    // Escape and Alt+Space close it and leave the focus.
    viewer.key(" ", "Space", mods::ALT);
    viewer.until("the overview again", |viewer| selected(viewer) == Some(Some(first)));
    viewer.key("l", "KeyL", 0);
    viewer.until("the selection on the second", |viewer| selected(viewer) == Some(Some(second)));
    viewer.key("Escape", "Escape", 0);
    viewer.until("closed by Escape", |viewer| selected(viewer).is_none());
    assert_eq!(focus(&viewer), Some(first));
    viewer.key(" ", "Space", mods::ALT);
    viewer.until("the overview a third time", |viewer| selected(viewer).is_some());
    viewer.key(" ", "Space", mods::ALT);
    viewer.until("closed by Alt+Space", |viewer| selected(viewer).is_none());
    // A card's click is a `Focus`: the window takes it and the overview closes.
    viewer.key(" ", "Space", mods::ALT);
    viewer.until("the overview a fourth time", |viewer| selected(viewer).is_some());
    viewer.send(InputEvent::Focus { window: second });
    viewer.until("the clicked window focused, the overview closed", |viewer| selected(viewer).is_none() && focus(viewer) == Some(second));
    // None of the overview's keys reached a program.
    viewer.type_line("after");
    viewer.until("typing reaches the program again", |viewer| viewer.pane_text(second).contains("got:after"));
    for handle in [first, second] {
        let text = viewer.pane_text(handle);
        assert!(!text.lines().any(|line| line == "got:" || line.starts_with("got:x") || line.starts_with("got:l")), "[{handle}] {text}");
    }
}

/// Alt+E renames the workspace as the guest's does: the status bar's
/// segment holds the name selected with the caret after it, typing
/// replaces it, Enter keeps it and Escape keeps the old one; the program
/// sees none of the keys.
#[test]
fn alt_e_renames_the_workspace_in_the_status_bar() {
    let server = Server::start("rename", ECHO);
    let mut viewer = server.connect();
    viewer.until("one window", |viewer| viewer.handles().len() == 1 && viewer.shows("ready"));
    let name = |viewer: &Viewer| viewer.scene().unwrap().workspaces[0].name.clone();
    let bar = |viewer: &Viewer| viewer.scene().unwrap().panels[0].clone();
    assert_eq!(name(&viewer), "main");
    viewer.key("e", "KeyE", mods::ALT);
    viewer.until("the editor's caret", |viewer| bar(viewer).caret.is_some());
    for letter in ["n", "o", "t", "e", "s"] {
        viewer.key(letter, &format!("Key{}", letter.to_uppercase()), 0);
    }
    viewer.until("the typed name in the bar", |viewer| bar(viewer).rows[0].runs.iter().any(|run| run.text.contains("notes")));
    assert_eq!(name(&viewer), "main", "kept only on Enter");
    viewer.key("Enter", "Enter", 0);
    viewer.until("the new name", |viewer| name(viewer) == "notes" && bar(viewer).caret.is_none());
    viewer.key("e", "KeyE", mods::ALT);
    viewer.until("the editor again", |viewer| bar(viewer).caret.is_some());
    viewer.key("x", "KeyX", 0);
    viewer.key("Escape", "Escape", 0);
    viewer.until("the editor closed", |viewer| bar(viewer).caret.is_none());
    assert_eq!(name(&viewer), "notes");
    viewer.type_line("after");
    viewer.until("typing reaches the program again", |viewer| viewer.pane_text(viewer.handles()[0]).contains("got:after"));
    assert!(!viewer.pane_text(viewer.handles()[0]).contains("notes"), "the program saw the name");
}

/// Stack mode as Kitty drives it: each key acts on its press only (a
/// release used to act again, moving the window two columns), and letting
/// go of Alt ends the mode, so the next keys reach the program.
#[test]
fn stack_mode_acts_once_per_key_and_ends_when_alt_is_let_go() {
    let server = Server::start("stack", ECHO);
    let mut viewer = server.connect();
    viewer.until("one window", |viewer| viewer.handles().len() == 1 && viewer.shows("ready"));
    viewer.open_terminal();
    viewer.until("a second window", |viewer| viewer.handles().len() == 2);
    viewer.open_terminal();
    viewer.until("a third window", |viewer| viewer.handles().len() == 3);
    let third = viewer.scene().unwrap().focus.unwrap();
    let place = |viewer: &Viewer, handle| viewer.scene().unwrap().windows.iter().find(|window| window.handle == handle).unwrap().place;
    assert_eq!(place(&viewer, third).column, 2);
    viewer.until("the third shell's prompt", |viewer| viewer.pane_text(third).contains("ready"));
    viewer.key("s", "KeyS", mods::ALT);
    viewer.key("h", "KeyH", 0);
    viewer.until("the third stacked under the second", |viewer| (place(viewer, third).column, place(viewer, third).stack) == (1, 1));
    // Alt+J while Alt is held is the mode's (the last member: nothing to
    // do), not Workspace down; the next redraw would also show a release
    // that had acted again.
    viewer.key("j", "KeyJ", mods::ALT);
    let settle = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle {
        viewer.pump();
    }
    assert_eq!((place(&viewer, third).column, place(&viewer, third).stack), (1, 1));
    assert_eq!(viewer.scene().unwrap().workspaces.len(), 1);
    assert_eq!(viewer.scene().unwrap().focus, Some(third));
    viewer.send_key("Alt", "AltLeft", 0, KeyAction::Release);
    viewer.type_line("after");
    viewer.until("typing after the mode", |viewer| viewer.pane_text(third).contains("got:after"));
}

/// Stack mode where no releases come (tmux): a key without Alt a second
/// after the last one is typed, not swallowed.
#[test]
fn stack_mode_without_releases_lets_typing_through_after_a_second() {
    let server = Server::start("stack-legacy", ECHO);
    let mut viewer = server.connect();
    viewer.until("one window", |viewer| viewer.handles().len() == 1 && viewer.shows("ready"));
    let only = viewer.handles()[0];
    viewer.press("s", "KeyS", mods::ALT);
    let quiet = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < quiet {
        viewer.pump();
    }
    for char in "late".chars() {
        viewer.press(&char.to_string(), &format!("Key{}", char.to_ascii_uppercase()), 0);
    }
    viewer.press("Enter", "Enter", 0);
    viewer.until("the typed line", |viewer| viewer.pane_text(only).contains("got:late"));
}

/// `zydra -s work` beside a saved `zydra` session starts with one shell of
/// its own: each session keeps its own `NAME.json`.
#[test]
fn a_second_session_starts_fresh_beside_a_saved_one() {
    let server = Server::start("sessions", ECHO);
    let mut viewer = server.connect();
    viewer.until("one window", |viewer| viewer.handles().len() == 1 && viewer.shows("ready"));
    viewer.open_terminal();
    viewer.until("a second window", |viewer| viewer.handles().len() == 2);
    let deadline = Instant::now() + WAIT;
    while !server.saved().is_some_and(|saved| saved["windows"].as_array().is_some_and(|windows| windows.len() == 2)) {
        assert!(Instant::now() < deadline, "test.json never had both windows: {:?}", server.saved());
        std::thread::sleep(Duration::from_millis(100));
    }
    let other = server.socket.with_file_name("other.sock");
    let mut child = Server::launch(&server.scratch.0, &other);
    let deadline = Instant::now() + WAIT;
    let stream = loop {
        match UnixStream::connect(&other) {
            Ok(stream) => break stream,
            Err(error) => {
                assert!(Instant::now() < deadline, "no server on {}: {error}", other.display());
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    let mut second = Viewer::new(stream, &[Capability::RICH_SCENE, Capability::CLIPBOARD]);
    second.until("the other session's shell", |viewer| viewer.shows("ready"));
    assert_eq!(second.handles().len(), 1, "the other session restored this one's layout");
    drop(second);
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(server.saved().unwrap()["windows"].as_array().map(Vec::len), Some(2), "the other session wrote test.json");
}

#[test]
fn detach_and_attach_keep_the_windows_and_their_screens() {
    let server = Server::start("detach", ECHO);
    let mut first = server.connect();
    first.until("ready", |viewer| viewer.shows("ready"));
    first.type_line("kept");
    first.until("the echo", |viewer| viewer.shows("got:kept"));
    let handles = first.handles();
    drop(first);
    let mut second = server.connect();
    second.until("the same screen", |viewer| viewer.shows("got:kept"));
    assert_eq!(second.handles(), handles);
}

#[test]
fn a_second_client_takes_over_and_the_first_is_told_it_left() {
    let server = Server::start("takeover", ECHO);
    let mut first = server.connect();
    first.until("ready", |viewer| viewer.shows("ready"));
    let mut second = server.connect();
    second.until("ready", |viewer| viewer.shows("ready"));
    first.until("the close", |viewer| viewer.close.is_some());
    let close = first.close.clone().unwrap();
    assert_eq!((close.code, close.reason.as_str()), (close::LEFT, "attached elsewhere"));
    // The new client drives the desktop.
    second.type_line("mine");
    second.until("the echo", |viewer| viewer.shows("got:mine"));
}

#[test]
fn the_last_window_closing_ends_the_server_with_left() {
    let mut server = Server::start("lifetime", "printf 'ready\\n'; read -r line; exit 0");
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.key("Enter", "Enter", 0);
    viewer.until("the close", |viewer| viewer.close.is_some());
    let close = viewer.close.clone().unwrap();
    assert_eq!((close.code, close.reason.as_str()), (close::LEFT, "the last window closed"));
    let status = server.wait_exit(WAIT).expect("the server ends");
    assert!(status.success(), "{status:?}");
    assert!(!server.socket.exists(), "the socket is removed");
    assert!(!server.socket.with_extension("info").exists(), "NAME.info is removed");
}

#[test]
fn sigterm_closes_every_window_and_ends_the_server() {
    // A program that ignores SIGHUP gets SIGKILL after the grace.
    let mut server = Server::start("sigterm", "trap '' HUP; printf 'ready\\n'; while :; do sleep 1; done");
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    let info = std::fs::read_to_string(server.socket.with_extension("info")).unwrap();
    let pid: i32 = info.split_whitespace().next().unwrap().parse().unwrap();
    assert_eq!(pid as u32, server.child.id());
    // SAFETY: a signal to the server this test started.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    viewer.until("the close", |viewer| viewer.close.is_some());
    assert_eq!(viewer.close.as_ref().unwrap().code, close::LEFT);
    assert!(server.wait_exit(WAIT).is_some_and(|status| status.success()));
}

#[test]
fn a_socket_directory_others_can_read_is_refused() {
    let mut server = Server::start_with("open-dir", ECHO, |runtime| {
        let dir = runtime.join("zydra");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    let status = server.wait_exit(WAIT).expect("the server refuses to start");
    assert!(!status.success());
    let log = server.log();
    let dir = server.socket.parent().unwrap().display().to_string();
    assert!(log.contains(&dir) && log.contains("755"), "{log}");
    assert!(!server.socket.exists());
}

#[test]
fn a_history_request_returns_the_rows_that_scrolled_off_in_order() {
    let server = Server::start("history", "seq 1 500; printf 'done\\n'; sleep 60");
    let mut viewer = server.connect();
    viewer.until("the end of the output", |viewer| viewer.shows("done"));
    let pane = viewer.handles()[0];
    let top = viewer.session.mirror().pane(pane).unwrap().top();
    assert!(top > 400, "500 lines scrolled the screen: top {top}");
    viewer.send(InputEvent::History(HistoryRequest { pane, start: 0, count: 100 }));
    viewer.until("the page", |viewer| viewer.session.mirror().pane(pane).unwrap().row(99).is_some());
    let mirror = viewer.session.mirror().pane(pane).unwrap();
    for index in 0..100u64 {
        let row = mirror.row(index).unwrap();
        let text: String = row.runs.iter().map(|run| run.text.as_str()).collect();
        assert_eq!(text.trim_end(), (index + 1).to_string(), "row {index}");
    }
    assert_eq!(viewer.resyncs, 0);
}

#[test]
fn osc_7_sets_the_cwd_133_marks_the_rows_and_9_notifies() {
    let body = r#"printf '\033]7;file://host/tmp/zydra%%20cwd\007'
printf '\033]133;A\007$ \033]133;C\007\n'
printf 'out\n'
printf '\033]133;D;3\007'
printf '\033]9;hello there\007'
printf 'ready\n'
sleep 60"#;
    let server = Server::start("osc", body);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.until("the notification", |viewer| {
        viewer.scene().is_some_and(|scene| scene.notifications.iter().any(|note| note.title == "hello there"))
    });
    let pane = viewer.handles()[0];
    let mirror = viewer.session.mirror().pane(pane).unwrap();
    assert_eq!(mirror.cwd(), Some("/tmp/zydra cwd"));
    let marks: Vec<(u64, MarkKind)> = mirror.marks().iter().map(|mark| (mark.row, mark.kind.clone())).collect();
    assert_eq!(
        marks,
        [(0, MarkKind::Prompt), (0, MarkKind::Command { command: String::new() }), (2, MarkKind::Finished { exit_code: 3 })]
    );
}

#[test]
fn a_killed_server_comes_back_with_its_rows_columns_widths_and_folders() {
    let body = r#"printf '\033]7;file://host%s\007' "$HOME"
printf 'pwd:%s\n' "$(pwd -P)"
stty -echo
while IFS= read -r line; do printf 'got:%s\n' "$line"; done"#;
    let mut server = Server::start("persist", body);
    let home = std::fs::canonicalize(&server.scratch.0).unwrap().display().to_string();
    let mut viewer = server.connect();
    viewer.until("the first window", |viewer| viewer.shows("pwd:"));
    viewer.open_terminal();
    viewer.until("a second window", |viewer| viewer.handles().len() == 2);
    viewer.key("n", "KeyN", mods::ALT);
    viewer.key("j", "KeyJ", mods::ALT | mods::SHIFT);
    viewer.until("two rows", |viewer| viewer.scene().is_some_and(|scene| scene.workspaces.len() == 2));
    let places = |viewer: &Viewer| {
        let mut places: Vec<_> = viewer
            .scene()
            .unwrap()
            .windows
            .iter()
            .map(|window| (window.handle, window.place.workspace, window.place.column, window.place.chrome.unwrap().tile))
            .collect();
        places.sort_by_key(|place| place.0);
        places
    };
    let before = places(&viewer);
    let deadline = Instant::now() + WAIT;
    while !server.saved().is_some_and(|saved| saved["rows"].as_array().is_some_and(|rows| rows.len() == 2)) {
        assert!(Instant::now() < deadline, "local.json never had both rows: {:?}", server.saved());
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(viewer);
    server.kill_and_start_again();
    let mut viewer = server.connect();
    viewer.until("both windows back", |viewer| viewer.handles().len() == 2);
    assert_eq!(places(&viewer), before);
    let [first, second] = [before[0].0, before[1].0];
    let started_home = format!("pwd:{home}");
    viewer.until("the second window in its folder", |viewer| viewer.pane_text(second).contains(&started_home));
    viewer.key("k", "KeyK", mods::ALT);
    viewer.until("the first window in its folder", |viewer| viewer.pane_text(first).contains(&started_home));
}

#[test]
fn osc_8_links_reach_the_pane_table_and_their_runs() {
    let body = r#"printf '\033]8;;https://zydra.sh/x\033\\link\033]8;;\033\\ plain\n'
sleep 60"#;
    let server = Server::start("links", body);
    let mut viewer = server.connect();
    viewer.until("the link text", |viewer| viewer.shows("link plain"));
    let pane = viewer.handles()[0];
    let mirror = viewer.session.mirror().pane(pane).unwrap();
    let link = mirror.links().iter().find(|link| link.uri == "https://zydra.sh/x").expect("the link is in the table");
    let row = mirror.row(mirror.top()).unwrap();
    let linked: String = row.runs.iter().filter(|run| run.link == link.id).map(|run| run.text.as_str()).collect();
    assert_eq!(linked, "link");
}

#[test]
fn a_program_that_asks_for_the_kitty_keyboard_gets_it_and_legacy_bytes_after() {
    // Flag 1 (disambiguate): Escape is `CSI 27 u` and its release is not
    // sent; after the program pops the flags Escape is one ESC byte.
    let body = r#"stty raw -echo
printf '\033[>1u'
printf 'ready\r\n'
a=$(dd bs=1 count=5 2>/dev/null | od -An -c | tr -s ' ')
printf '\033[<u'
printf 'a:%s\r\n' "$a"
b=$(dd bs=1 count=1 2>/dev/null | od -An -c | tr -s ' ')
printf 'b:%s\r\n' "$b"
sleep 60"#;
    let server = Server::start("kitty-keys", body);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.key("Escape", "Escape", 0);
    viewer.until("the Kitty bytes", |viewer| viewer.shows("a:"));
    assert!(viewer.shows("a: 033 [ 2 7 u"), "{}", viewer.screen());
    viewer.key("Escape", "Escape", 0);
    viewer.until("the legacy byte", |viewer| viewer.shows("b:"));
    assert!(viewer.shows("b: 033"), "{}", viewer.screen());
}

#[test]
fn a_paste_is_bracketed_when_the_program_asks() {
    let body = r#"stty raw -echo
printf '\033[?2004h'
printf 'ready\r\n'
p=$(dd bs=1 count=15 2>/dev/null | od -An -c | tr -s ' ')
printf 'paste:%s\r\n' "$p"
sleep 60"#;
    let server = Server::start("paste", body);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.send(InputEvent::Text { text: "a\nb".into(), paste: true });
    viewer.until("the pasted bytes", |viewer| viewer.shows("paste:"));
    assert!(viewer.shows("paste: 033 [ 2 0 0 ~ a \\n b 033 [ 2 0 1 ~"), "{}", viewer.screen());
}

#[test]
fn a_program_that_reads_the_mouse_gets_sgr_reports_at_its_own_cells() {
    let body = r#"stty raw -echo
printf '\033[?1000h\033[?1006h'
printf 'ready\r\n'
m=$(dd bs=1 count=18 2>/dev/null | od -An -c | tr -s ' \n' ' ')
printf 'mouse:%s\r\n' "$m"
sleep 60"#;
    let server = Server::start("mouse", body);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    let content = viewer.scene().unwrap().windows[0].place.rect;
    // The content's third column and second row: SGR's 3;2.
    let pos = PointerPos { col: (content.left + 2) as u16, row: (content.top + 1) as u16, px: None };
    for action in [PointerAction::Press, PointerAction::Release] {
        viewer.send(InputEvent::Pointer(Pointer { pos, button: Button::Left, action, mods: 0 }));
    }
    viewer.until("the reports", |viewer| viewer.shows("mouse:"));
    assert!(viewer.shows("mouse: 033 [ < 0 ; 3 ; 2 M 033 [ < 0 ; 3 ; 2 m"), "{}", viewer.screen());
}

#[test]
fn a_window_that_loses_the_focus_hears_it_when_it_asked() {
    // A focus in may come first (the window had the focus when the program
    // turned 1004 on); every report gets its own line.
    let body = r#"stty raw -echo
printf '\033[?1004h'
printf 'ready\r\n'
while :; do
  f=$(dd bs=1 count=3 2>/dev/null | od -An -c | tr -s ' ')
  printf 'focus:%s\r\n' "$f"
done"#;
    let server = Server::start("focus", body);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    let first = viewer.handles()[0];
    viewer.open_terminal();
    viewer.until("the focus out", |viewer| viewer.pane_text(first).contains("focus: 033 [ O"));
    viewer.key("h", "KeyH", mods::ALT);
    viewer.until("the focus back in", |viewer| {
        let text = viewer.pane_text(first);
        text.rfind("focus: 033 [ I") > text.find("focus: 033 [ O")
    });
}

#[test]
fn a_double_click_on_the_gap_between_two_columns_evens_them() {
    let server = Server::start("gap", ECHO);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    let first = viewer.handles()[0];
    viewer.open_terminal();
    viewer.until("a second window", |viewer| viewer.handles().len() == 2);
    let tile = |viewer: &Viewer, handle: u32| viewer.scene().unwrap().windows.iter().find(|window| window.handle == handle).unwrap().place.chrome.unwrap().tile;
    let left = tile(&viewer, first);
    // The gap starts right of the first (peeking) column's tile.
    let pos = PointerPos { col: (left.left + i32::from(left.width)) as u16, row: (left.top + 2) as u16, px: None };
    for _ in 0..2 {
        for action in [PointerAction::Press, PointerAction::Release] {
            viewer.send(InputEvent::Pointer(Pointer { pos, button: Button::Left, action, mods: 0 }));
        }
    }
    viewer.until("two even columns side by side", |viewer| {
        let handles = viewer.handles();
        let (a, b) = (tile(viewer, handles[0]), tile(viewer, handles[1]));
        a.width == b.width && a.width < 60 && a.left >= 0 && b.left + i32::from(b.width) <= 100
    });
}

#[test]
fn a_narrower_screen_rewraps_a_long_line() {
    let body = "printf '%s%s\\n' \"$(printf 'a%.0s' $(seq 30))\" \"$(printf 'b%.0s' $(seq 30))\"; printf 'ready\\n'; sleep 60";
    let server = Server::start("reflow", body);
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    let line = format!("{}{}", "a".repeat(30), "b".repeat(30));
    assert!(viewer.shows(&line), "{}", viewer.screen());
    viewer.send(InputEvent::Resize(Screen { cols: 50, rows: 30, cell_width: 10, cell_height: 20 }));
    // 50 columns leave the window 40: the line goes on in a second row.
    let rest = "b".repeat(20);
    viewer.until("the rewrapped line", |viewer| viewer.screen().lines().any(|row| row == rest));
    assert!(!viewer.shows(&line));
}

#[test]
fn alt_shift_c_brings_three_columns_over_side_by_side_and_back_as_the_guest_does() {
    let server = Server::start("cosmoja-switch", ECHO);
    let mut viewer = server.connect_cosmoja();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.open_terminal();
    viewer.open_terminal();
    viewer.until("three windows", |viewer| viewer.handles().len() == 3);
    let mut handles = viewer.handles();
    handles.sort_unstable();
    let column = |viewer: &Viewer, handle: u32| viewer.scene().unwrap().windows.iter().find(|window| window.handle == handle).unwrap().place.column;
    let columns: Vec<u32> = handles.iter().map(|handle| column(&viewer, *handle)).collect();
    viewer.switch_layout();
    viewer.until("Cosmoja with three floats", |viewer| viewer.is_cosmoja() && viewer.floats().len() == 3);
    // The guest's `cosmoja-three-floats` scene: three equal columns of the
    // work area in Tiling's order, full height.
    let mut shown: Vec<(u32, Geometry)> = viewer.floats().into_iter().map(|(handle, geometry, _)| (column(&viewer, handle), geometry)).collect();
    shown.sort_by_key(|(column, _)| *column);
    let geometry = |x, w| Geometry { x, y: 0, w, h: 1000 };
    assert_eq!(shown.into_iter().map(|(_, geometry)| geometry).collect::<Vec<_>>(), [geometry(0, 333), geometry(333, 333), geometry(666, 334)]);
    let scene = viewer.scene().unwrap();
    assert!(scene.windows.iter().all(|window| window.place.chrome.is_none()), "Cosmoja's frames are the client's to draw");
    assert!(scene.panels.iter().all(|panel| panel.id != 1), "the top bar replaces the status bar");
    let cosmoja = viewer.cosmoja().unwrap();
    assert_eq!(cosmoja.top_bar.items.first().map(|item| item.text.as_str()), Some("Cloud"));
    assert!(cosmoja.dock.items.len() >= 2, "{:?}", cosmoja.dock);
    viewer.switch_layout();
    viewer.until("Tiling again", |viewer| {
        viewer.cosmoja().is_some_and(|cosmoja| cosmoja.layout.mode == LayoutMode::TILING && cosmoja.windows.is_empty())
            && viewer.scene().unwrap().windows.iter().all(|window| window.place.chrome.is_some())
    });
    assert_eq!(handles.iter().map(|handle| column(&viewer, *handle)).collect::<Vec<_>>(), columns, "the columns by their floats' order");
}

#[test]
fn a_title_drag_to_the_left_edge_snaps_the_window_to_the_left_half() {
    let server = Server::start("cosmoja-snap", ECHO);
    let mut viewer = server.connect_cosmoja();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.switch_layout();
    viewer.open_terminal();
    viewer.until("two floats", |viewer| viewer.is_cosmoja() && viewer.floats().len() == 2);
    let (window, start, _) = *viewer.floats().last().unwrap();
    let origin = Point { x: start.x + 100, y: start.y + 5 };
    viewer.drag(window, start, origin, DragPhase::MOVING);
    let edge = Point { x: 0, y: 500 };
    let moved = zydra_proto::cosmoja::drag::shifted(start, origin, edge);
    viewer.drag(window, moved, edge, DragPhase::MOVING);
    let left = Geometry { x: 0, y: 0, w: 500, h: 1000 };
    viewer.until("the left half lit", |viewer| {
        viewer.cosmoja().and_then(|cosmoja| cosmoja.snap).is_some_and(|snap| snap.window == window && snap.zone == SnapZone::LEFT && snap.geometry == left)
    });
    viewer.drag(window, moved, edge, DragPhase::DONE);
    viewer.until("the window in the left half", |viewer| {
        viewer.floats().iter().any(|(handle, geometry, _)| *handle == window && *geometry == left) && viewer.cosmoja().unwrap().snap.is_none()
    });
}

#[test]
fn a_new_window_under_cosmoja_splits_the_largest() {
    let server = Server::start("cosmoja-split", ECHO);
    let mut viewer = server.connect_cosmoja();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.switch_layout();
    viewer.until("one float over the work area", |viewer| viewer.is_cosmoja() && viewer.floats().len() == 1);
    assert_eq!(viewer.floats()[0].1, Geometry { x: 0, y: 0, w: 1000, h: 1000 });
    viewer.open_terminal();
    viewer.until("two floats", |viewer| viewer.floats().len() == 2);
    let area = zydra_proto::cosmoja::work_area(100, 30);
    let (old, new) = zydra_proto::cosmoja::snap::split_for_new(Geometry { x: 0, y: 0, w: 1000, h: 1000 }, area.width, area.height).unwrap();
    let floats = viewer.floats();
    assert_eq!((floats[0].1, floats[1].1), (old, new));
    assert_eq!(viewer.scene().unwrap().focus, Some(floats[1].0), "the new window has the focus");
}

#[test]
fn a_killed_cosmoja_desktop_comes_back_with_its_mode_and_floats() {
    let mut server = Server::start("cosmoja-persist", ECHO);
    let mut viewer = server.connect_cosmoja();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    viewer.open_terminal();
    viewer.until("two windows", |viewer| viewer.handles().len() == 2);
    viewer.switch_layout();
    viewer.until("two floats", |viewer| viewer.is_cosmoja() && viewer.floats().len() == 2);
    let first = viewer.floats()[0].0;
    viewer.send(InputEvent::Cosmoja(CosmojaInput::Window { window: first, action: WindowAction::MAXIMISE }));
    viewer.until("the first maximised", |viewer| viewer.floats()[0].2 == WindowState::MAXIMISED);
    let before = viewer.floats();
    let deadline = Instant::now() + WAIT;
    while !server.saved().is_some_and(|saved| {
        saved["floats"]["mode"] == "cosmoja" && saved["floats"]["windows"].as_array().is_some_and(|windows| windows.iter().any(|window| window["state"] == "maximised"))
    }) {
        assert!(Instant::now() < deadline, "local.json never had the floats: {:?}", server.saved());
        std::thread::sleep(Duration::from_millis(100));
    }
    drop(viewer);
    server.kill_and_start_again();
    let mut viewer = server.connect_cosmoja();
    viewer.until("Cosmoja back with both windows", |viewer| viewer.is_cosmoja() && viewer.floats().len() == 2);
    assert_eq!(viewer.floats(), before);
}

/// A stand-in shell for the restart tests: `-c LINE` runs as sh does (the
/// line a resumed agent's window starts with); otherwise it prints its
/// folder and `eval`s each line it reads, so `cd DIR` moves it without
/// OSC 7, as bash does.
const SHELL: &str = r#"if [ "$1" = -c ]; then exec /bin/sh -c "$2" "$3"; fi
stty -echo
printf 'pwd:%s\n' "$(pwd -P)"
while IFS= read -r line; do printf 'got:%s\n' "$line"; eval "$line"; done"#;

fn write_file(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// `config.toml` for a server whose runtime directory is `runtime` (`Dirs`:
/// `XDG_CONFIG_HOME` on Linux, the home's Library on macOS).
fn config_file(runtime: &Path) -> PathBuf {
    let home = runtime.parent().unwrap();
    if cfg!(target_os = "macos") { home.join("Library/Application Support/sh.zydra.zydra/config.toml") } else { home.join("config/zydra/config.toml") }
}

/// The notice the server raised about the restore, if any.
fn restore_notice(viewer: &Viewer) -> Option<&zydra_proto::scene::Notification> {
    viewer.scene()?.notifications.iter().find(|note| note.app == "zydra" && note.title.contains("restart"))
}

/// The saved file's windows, once `done` holds for them.
fn until_saved(server: &Server, what: &str, done: impl Fn(&[serde_json::Value]) -> bool) {
    let deadline = Instant::now() + WAIT;
    while !server.saved().is_some_and(|saved| saved["windows"].as_array().is_some_and(|windows| done(windows))) {
        assert!(Instant::now() < deadline, "test.json never had {what}: {:?}", server.saved());
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Resurrect: a shell that moved with `cd` and reported no OSC 7 comes
/// back in its folder, and a known agent comes back resumed (on by
/// default), though neither changed the layout; a notice says what came
/// back.
#[test]
fn a_killed_server_brings_back_folders_without_osc_7_and_resumes_a_known_agent() {
    let work = PathBuf::from(format!("/tmp/zr{} w", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let mut server = Server::start_with("resurrect", SHELL, |runtime| {
        // Named claude as the real one is (its binary, or node running its
        // `claude` script): macOS names a shell script's process after the
        // shell, so the stand-in runs on as a bash whose argv[0] is claude.
        let bin = runtime.parent().unwrap().join("bin").join("claude");
        write_file(&bin, "#!/usr/bin/env bash\nprintf 'claude-args:[%s]\\n' \"$*\"\nexec -a claude bash -c 'while :; do sleep 1; done'\n");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    let work_text = std::fs::canonicalize(&work).unwrap().display().to_string();
    let mut viewer = server.connect();
    viewer.until("the first shell", |viewer| viewer.shows("pwd:/"));
    viewer.type_line(&format!("cd '{work_text}'"));
    viewer.until("the cd", |viewer| viewer.shows("got:cd"));
    viewer.open_terminal();
    viewer.until("a second shell", |viewer| viewer.handles().len() == 2 && viewer.pane_text(viewer.handles()[1]).contains("pwd:"));
    viewer.type_line("exec claude");
    viewer.until("the agent", |viewer| viewer.shows("claude-args:[]"));
    until_saved(&server, "the folder and the agent", |windows| {
        windows.iter().any(|window| window["cwd"] == work_text.as_str()) && windows.iter().any(|window| window["agent"] == "claude")
    });
    let handles = viewer.handles();
    drop(viewer);
    server.kill_and_start_again();
    let mut viewer = server.connect();
    viewer.until("both windows back", |viewer| viewer.handles().len() == 2);
    assert_eq!(viewer.handles(), handles);
    viewer.until("the shell in its folder", |viewer| viewer.pane_text(handles[0]).contains(&format!("pwd:{work_text}")));
    viewer.until("the agent resumed", |viewer| viewer.pane_text(handles[1]).contains("claude-args:[--continue]"));
    viewer.until("the notice", |viewer| restore_notice(viewer).is_some_and(|note| note.body.contains("2 windows") && note.body.contains("claude --continue")));
    // The resumed agent runs under `sh -c`: the next save still names it.
    until_saved(&server, "the agent after the restore", |windows| windows.iter().any(|window| window["agent"] == "claude"));
    let _ = std::fs::remove_dir_all(&work);
}

/// A plain shell comes back without the title its last program set: one
/// that ran Brain is not titled Brain after a restart.
#[test]
fn a_restored_shell_drops_the_title_its_last_program_set() {
    let mut server = Server::start("resurrect-title", SHELL);
    let mut viewer = server.connect();
    viewer.until("the first shell", |viewer| viewer.shows("pwd:/"));
    viewer.type_line("printf '\\033]2;Brain\\007'");
    viewer.until("the title", |viewer| viewer.scene().is_some_and(|scene| scene.windows.iter().any(|window| window.title == "Brain")));
    until_saved(&server, "the title", |windows| windows.iter().any(|window| window["title"] == "Brain"));
    drop(viewer);
    server.kill_and_start_again();
    let mut viewer = server.connect();
    viewer.until("the shell back", |viewer| viewer.handles().len() == 1 && viewer.shows("pwd:"));
    let title = viewer.scene().unwrap().windows[0].title.clone();
    assert_ne!(title, "Brain");
}

/// A saved session that does not parse is moved aside, the desktop starts
/// fresh, and the notice names where the file went.
#[test]
fn a_corrupt_saved_session_is_moved_aside_and_the_notice_says_so() {
    let server = Server::start_with("resurrect-bad", SHELL, |runtime| {
        write_file(&runtime.parent().unwrap().join("state/zydra/test.json"), "{\"version\": 2, \"rows\": [");
    });
    let mut viewer = server.connect();
    viewer.until("a fresh shell", |viewer| viewer.handles().len() == 1 && viewer.shows("pwd:"));
    viewer.until("the notice", |viewer| restore_notice(viewer).is_some_and(|note| note.body.contains("test.json.bad")));
    assert!(server.scratch.0.join("state/zydra/test.json.bad").exists());
}

/// A session a newer zydra saved is kept whole beside it (`NAME.json.vN`),
/// never overwritten or called broken, and the notice says so.
#[test]
fn a_session_saved_by_a_newer_version_is_kept_and_the_notice_says_so() {
    let newer = r#"{"version": 99, "rows": [], "active_row": 0, "focused": null, "windows": [], "something": "new"}"#;
    let server = Server::start_with("resurrect-newer", SHELL, |runtime| {
        write_file(&runtime.parent().unwrap().join("state/zydra/test.json"), newer);
    });
    let mut viewer = server.connect();
    viewer.until("a fresh shell", |viewer| viewer.handles().len() == 1 && viewer.shows("pwd:"));
    viewer.until("the notice", |viewer| restore_notice(viewer).is_some_and(|note| note.body.contains("newer") && note.body.contains("test.json.v99")));
    assert_eq!(std::fs::read_to_string(server.scratch.0.join("state/zydra/test.json.v99")).unwrap(), newer);
    assert!(!server.scratch.0.join("state/zydra/test.json.bad").exists());
}

/// Settings, "Restore my windows after a restart" off: a killed server
/// starts with one fresh shell, and keeps no saved session.
#[test]
fn with_restore_off_a_killed_server_starts_fresh() {
    let mut server = Server::start_with("resurrect-off", SHELL, |runtime| {
        write_file(&config_file(runtime), "restore = false\n");
    });
    let mut viewer = server.connect();
    viewer.until("the first shell", |viewer| viewer.shows("pwd:"));
    viewer.open_terminal();
    viewer.until("a second shell", |viewer| viewer.handles().len() == 2);
    std::thread::sleep(Duration::from_secs(3));
    assert!(server.saved().is_none(), "a session was saved with restore off: {:?}", server.saved());
    drop(viewer);
    server.kill_and_start_again();
    let mut viewer = server.connect();
    viewer.until("one fresh shell", |viewer| viewer.handles().len() == 1 && viewer.shows("pwd:"));
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(viewer.handles().len(), 1);
    assert!(restore_notice(&viewer).is_none());
}

/// "Keep terminal text" on: a window's text comes back above its new shell.
#[test]
fn kept_scrollback_comes_back_above_the_new_shell() {
    let mut server = Server::start_with("resurrect-text", SHELL, |runtime| {
        write_file(&config_file(runtime), "keep_text = true\n");
    });
    let mut viewer = server.connect();
    viewer.until("the first shell", |viewer| viewer.shows("pwd:"));
    viewer.type_line("echo kept-line");
    viewer.until("the echo", |viewer| viewer.shows("got:echo kept-line"));
    let text = server.scratch.0.join("state/zydra/test.scrollback.json");
    let deadline = Instant::now() + WAIT;
    while !std::fs::read_to_string(&text).is_ok_and(|text| text.contains("got:echo kept-line")) {
        assert!(Instant::now() < deadline, "the scrollback was never saved");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(std::fs::metadata(&text).unwrap().permissions().mode() & 0o777, 0o600);
    let handle = viewer.handles()[0];
    drop(viewer);
    server.kill_and_start_again();
    let mut viewer = server.connect();
    viewer.until("the old text above a new shell", |viewer| {
        let text = viewer.pane_text(handle);
        text.find("got:echo kept-line").zip(text.rfind("pwd:")).is_some_and(|(old, new)| old < new)
    });
}

/// One terminal API request (terminal-browser's JSON line) on the
/// server's socket (`terminal-browser-PID.sock` beside the desktop's), and
/// its answer.
fn term_api(server: &Server, request: serde_json::Value) -> serde_json::Value {
    let dir = server.socket.parent().unwrap();
    let deadline = Instant::now() + WAIT;
    let path = loop {
        let found = std::fs::read_dir(dir).unwrap().flatten().map(|entry| entry.path()).find(|path| path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("terminal-browser-")));
        if let Some(path) = found {
            break path;
        }
        assert!(Instant::now() < deadline, "no terminal API socket in {}", dir.display());
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stream = UnixStream::connect(&path).unwrap();
    stream.write_all(format!("{request}\n").as_bytes()).unwrap();
    let mut answer = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(stream), &mut answer).unwrap();
    serde_json::from_str(&answer).unwrap()
}

/// `terminal-browser open URL --split right` asks the desktop for a window
/// beside the pane it runs in. Typed in the pane (the shell's foreground
/// job asks), the new window takes the focus, as a terminal's split does.
/// Run by a coding agent's tool (Claude Code runs each command in a session
/// of its own with no terminal), the browser opens beside the agent and
/// the focus stays with the agent, so the user's next prompt still goes to
/// it instead of into the page.
#[test]
fn a_split_an_agent_asks_for_leaves_the_focus_with_it_and_a_typed_one_moves_it() {
    let server = Server::start("termapi-focus", "echo $$ > \"$HOME/shell.pid\"; printf 'ready\\n'; exec sleep 600");
    let mut viewer = server.connect();
    viewer.until("the agent's window", |viewer| viewer.handles().len() == 1 && viewer.shows("ready"));
    let agent = viewer.handles()[0];
    let shell: u32 = std::fs::read_to_string(server.scratch.0.join("shell.pid")).unwrap().trim().parse().unwrap();
    let split = |caller: u32| {
        serde_json::json!({
            "id": "1",
            "method": "split",
            "params": { "from": { "id": agent.to_string(), "tab": "0" }, "direction": "right", "command": ["/bin/sh", "-c", "exec sleep 600"] },
            "caller": { "pid": caller, "cwd": "/" },
        })
    };
    // The agent's tool: a process of another session (here the test itself).
    let answer = term_api(&server, split(std::process::id()));
    assert!(answer.get("error").is_none(), "{answer}");
    viewer.until("the browser beside the agent", |viewer| viewer.handles().len() == 2);
    let browser = *viewer.handles().iter().find(|handle| **handle != agent).unwrap();
    let column = |viewer: &Viewer, handle| viewer.scene().unwrap().windows.iter().find(|window| window.handle == handle).unwrap().place.column;
    assert_eq!((column(&viewer, agent), column(&viewer, browser)), (0, 1), "the browser opens right of the agent");
    // Give a late focus move its time to arrive before reading it.
    std::thread::sleep(Duration::from_millis(300));
    viewer.pump();
    assert_eq!(viewer.scene().unwrap().focus, Some(agent), "the agent keeps the focus");
    // Typed in the pane: its foreground job asks.
    let answer = term_api(&server, split(shell));
    assert!(answer.get("error").is_none(), "{answer}");
    viewer.until("a third window", |viewer| viewer.handles().len() == 3);
    let typed = *viewer.handles().iter().find(|handle| **handle != agent && **handle != browser).unwrap();
    viewer.until("the typed split's window focused", |viewer| viewer.scene().unwrap().focus == Some(typed));
}

/// A hosted pixel app at rest (terminal-browser on a page that does not
/// move) draws nothing more. A client that attached while its window was
/// off screen gets its last picture once the window comes on screen; the
/// window stayed blank there until the page moved or the terminal was
/// resized (seen in real Kitty 0.49.2).
#[cfg(target_os = "linux")]
#[test]
fn a_resting_pixel_apps_picture_comes_with_its_window_back_on_screen_after_an_attach() {
    let server = Server::start_with("embed-attach", ECHO, |runtime| {
        let bin = runtime.parent().unwrap().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let app = bin.join("terminal-browser");
        std::fs::write(&app, "#!/bin/sh\nprintf '<%s>\\n' \"$PIXEL_EMBED\"\nexec sleep 600\n").unwrap();
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(0o755)).unwrap();
    });
    let mut viewer = server.connect();
    viewer.until("ready", |viewer| viewer.shows("ready"));
    // Alt+P, an address, Enter: terminal-browser opens it in a window.
    viewer.key("p", "KeyP", mods::ALT);
    viewer.type_line("http://127.0.0.1:9/");
    viewer.until("the app's socket", |viewer| viewer.screen().replace('\n', "").contains(".sock>"));
    let text = viewer.screen().replace('\n', "");
    let path = text[text.find("</").unwrap() + 1..text.find(".sock>").unwrap() + 5].to_owned();
    let browser = *viewer.handles().last().unwrap();
    // The app joins and hands over one picture, then rests.
    let mut app = UnixStream::connect(&path).unwrap();
    app.write_all(b"{\"type\":\"join\"}\n").unwrap();
    let name = format!("zydra-embed-attach-{}", std::process::id());
    std::fs::write(Path::new("/dev/shm").join(&name), vec![200_u8; 40 * 20 * 4]).unwrap();
    app.write_all(format!("{{\"type\":\"frame\",\"shm\":\"/{name}\",\"width\":40,\"height\":20}}\n").as_bytes()).unwrap();
    viewer.until("the app's picture", |viewer| viewer.tiles.contains(&browser));
    // Terminals right of it until it is off screen.
    let off = |viewer: &Viewer| {
        let scene = viewer.scene().unwrap();
        let rect = scene.windows.iter().find(|window| window.handle == browser).unwrap().place.rect;
        i32::from(rect.left) + i32::from(rect.width) <= 0 || i32::from(rect.left) >= i32::from(scene.screen.cols)
    };
    for _ in 0..4 {
        viewer.open_terminal();
    }
    viewer.until("the browser off screen", |viewer| viewer.handles().len() == 6 && off(viewer));
    drop(viewer);
    // A new client: the browser's window is off screen, the app rests.
    let mut viewer = server.connect();
    viewer.until("the desktop", |viewer| viewer.handles().len() == 6 && off(viewer));
    std::thread::sleep(Duration::from_millis(300));
    viewer.pump();
    viewer.tiles.clear();
    // Focus walks left to the browser: on screen again.
    for _ in 0..4 {
        viewer.key("h", "KeyH", mods::ALT);
    }
    viewer.until("the browser on screen", |viewer| !off(viewer));
    viewer.until("its picture again", |viewer| viewer.tiles.contains(&browser));
    drop(app);
}
