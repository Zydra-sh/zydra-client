// SPDX-License-Identifier: AGPL-3.0-only
//! The local desktop's surfaces through the server: the
//! menu and launcher by keys and pointer, each `Action`, the status bar's
//! targets. A protocol client on `zydra_proto::client::Session` drives
//! `zydra --local-server` in a temporary directory with a stand-in shell.
//! Model-level cases live as unit tests in `src/mux/ui/`.
#![cfg(unix)]

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use zydra_proto::client::{Framing, Session};
use zydra_proto::control::{DeviceKind, Hello, close};
use zydra_proto::input::{Input, InputEvent, Key, KeyAction, mods};
use zydra_proto::mirror::Mirror;
use zydra_proto::scene::{Panel, PanelKind};
use zydra_proto::{Capability, Control, Message, PROTOCOL_VERSION, Screen};

const DEADLINE: Duration = Duration::from_secs(20);
/// The panel ids `mux::ui` gives its surfaces.
const STATUS_PANEL: u32 = 1;
const MENU_PANEL: u32 = 2;
const LAUNCHER_PANEL: u32 = 3;
/// The status bar's Cloud target (`mux::ui::status`'s action numbers).
const CLOUD_ACTION: u32 = 4;
/// The stand-in GUI app's name.
const GUI_APP: &str = "zydra-test-gui";

struct Desktop {
    dir: PathBuf,
    server: Child,
}

impl Desktop {
    fn start(name: &str) -> Self {
        Self::start_with(name, None)
    }

    /// The server, started over `config` as its `config.toml` (none: the
    /// first run, which writes the template).
    fn start_with(name: &str, config: Option<&str>) -> Self {
        let dir = std::env::temp_dir().join(format!("zydra-ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("run")).unwrap();
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        if let Some(config) = config {
            let path = config_path(&dir);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, config).unwrap();
        }
        let shell = dir.join("shell");
        std::fs::write(&shell, "#!/bin/sh\necho ready\nexec cat\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A stand-in GUI app: a program on PATH that a desktop entry runs
        // outside a terminal.
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("data").join("applications")).unwrap();
        let gui = dir.join("bin").join(GUI_APP);
        std::fs::write(&gui, "#!/bin/sh\nexec cat\n").unwrap();
        std::fs::set_permissions(&gui, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("data").join("applications").join(format!("{GUI_APP}.desktop")), format!("[Desktop Entry]\nType=Application\nName=Stand-in\nExec={GUI_APP} %U\n")).unwrap();
        let path = std::env::join_paths(std::iter::once(dir.join("bin")).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()))).unwrap();
        let server = Command::new(env!("CARGO_BIN_EXE_zydra"))
            .arg("--local-server")
            .arg(dir.join("run").join("zydra").join("local.sock"))
            .env("ZYDRA_LOCAL_SHELL", &shell)
            .env("XDG_STATE_HOME", dir.join("state"))
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_DATA_HOME", dir.join("data"))
            .env("XDG_DATA_DIRS", dir.join("no-shared-data"))
            .env("PATH", path)
            .env("HOME", &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        Self { dir, server }
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("run").join("zydra").join("local.sock")
    }

    fn connect(&self) -> Client {
        let deadline = Instant::now() + DEADLINE;
        let stream = loop {
            match UnixStream::connect(self.socket()) {
                Ok(stream) => break stream,
                Err(error) => assert!(Instant::now() < deadline, "the server never listened: {error}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        stream.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let mut client = Client { stream, session: Session::new(Framing::Stream), closed: None };
        let hello = Hello {
            protocol: PROTOCOL_VERSION,
            client: "local-ui-test".into(),
            version: "0".into(),
            device: DeviceKind::DESKTOP,
            viewer: Screen { cols: 120, rows: 40, cell_width: 10, cell_height: 20 },
            capabilities: vec![Capability::RICH_SCENE, Capability::PANEL_MODEL],
        };
        client.send(Message::Control(Control::Hello(hello)));
        client.until("the first scene", |mirror| panel(mirror, STATUS_PANEL).is_some());
        client
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

struct Client {
    stream: UnixStream,
    session: Session,
    /// The server's Close: its code and reason.
    closed: Option<(u16, String)>,
}

impl Client {
    fn send(&mut self, message: Message) {
        let bytes = self.session.encode(message).unwrap();
        self.stream.write_all(&bytes).unwrap();
    }

    fn input(&mut self, event: InputEvent) {
        let scene = self.session.mirror().scene().map_or(0, |scene| scene.revision);
        self.send(Message::Input(Input { scene, pane: 0, event }));
    }

    fn key(&mut self, name: &str, mods: u8) {
        let key = Key { key: name.into(), code: String::new(), mods, text: if mods == 0 && name.chars().count() == 1 { name.into() } else { String::new() }, action: KeyAction::Press };
        self.input(InputEvent::Key(key));
    }

    fn click(&mut self, panel: u32, action: u32) {
        self.input(InputEvent::PanelAction { panel, action });
    }

    /// Reads until `done` holds for the mirror, or the server closed.
    fn until(&mut self, what: &str, done: impl Fn(&Mirror) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        let mut buffer = vec![0; 64 << 10];
        while !done(self.session.mirror()) {
            assert!(Instant::now() < deadline, "no {what}; panels: {:#?}", self.session.mirror().scene().map(|scene| &scene.panels));
            match self.stream.read(&mut buffer) {
                Ok(0) => panic!("the server hung up before {what}"),
                Ok(count) => {
                    let events = self.session.feed(&buffer[..count]).expect("a well-formed stream");
                    if let Some(close) = events.close {
                        self.closed = Some((close.code, close.reason));
                        return;
                    }
                    // A server that just closed refuses writes; what it sent
                    // before (its Close) is still read.
                    for frame in self.session.take_outgoing() {
                        if self.stream.write_all(&frame).is_err() {
                            break;
                        }
                    }
                }
                Err(error) if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(error) => panic!("reading the server: {error}"),
            }
        }
    }
}

fn panel(mirror: &Mirror, id: u32) -> Option<&Panel> {
    mirror.scene()?.panels.iter().find(|panel| panel.id == id)
}

fn text(panel: &Panel) -> String {
    panel.rows.iter().map(|row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>()).collect::<Vec<_>>().join("\n")
}

fn shows(mirror: &Mirror, id: u32, words: &str) -> bool {
    panel(mirror, id).is_some_and(|panel| text(panel).contains(words))
}

/// The target on the open menu's row showing `words`.
fn row_target(mirror: &Mirror, words: &str) -> u32 {
    let menu = panel(mirror, MENU_PANEL).expect("the menu");
    let row = menu.rows.iter().position(|row| row.runs.iter().map(|run| run.text.as_str()).collect::<String>().contains(words)).unwrap_or_else(|| panic!("no row {words}: {}", text(menu)));
    menu.targets.iter().find(|target| target.rect.top == row as i32).unwrap_or_else(|| panic!("no target on {words}")).action
}

/// `config.toml` (`Dirs`: `XDG_CONFIG_HOME` on Linux, the home's Library on
/// macOS) of a desktop started in `dir`.
fn config_path(dir: &std::path::Path) -> PathBuf {
    if cfg!(target_os = "macos") { dir.join("Library/Application Support/sh.zydra.zydra/config.toml") } else { dir.join("config/zydra/config.toml") }
}

impl Desktop {
    /// The settings file once it says `done`: the server writes it on its
    /// saver thread, a moment after the screen shows the change.
    fn settings_when(&self, done: impl Fn(&str) -> bool) -> String {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let text = std::fs::read_to_string(config_path(&self.dir)).unwrap_or_default();
            if done(&text) || Instant::now() > deadline {
                return text;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Client {
    fn scene_focus(&self) -> Option<u32> {
        self.session.mirror().scene().and_then(|scene| scene.focus)
    }

    /// Alt+P, Enter: another terminal, focused.
    fn open_terminal(&mut self) {
        let windows = self.session.mirror().scene().unwrap().windows.len();
        self.key("p", mods::ALT);
        self.until("the launcher", |mirror| shows(mirror, LAUNCHER_PANEL, "Terminal"));
        self.key("Enter", 0);
        self.until("a new window", |mirror| mirror.scene().is_some_and(|scene| scene.windows.len() == windows + 1) && panel(mirror, LAUNCHER_PANEL).is_none());
    }
}

#[test]
fn the_keys_page_rebinds_a_command_saves_it_and_the_new_chord_works_at_once() {
    let desktop = Desktop::start("keys");
    let mut client = desktop.connect();
    client.open_terminal();
    let right = client.scene_focus().expect("a focused window");
    // Alt+/ opens the Keys page; a click selects a command, a second one
    // waits for its new chord.
    client.key("/", mods::ALT);
    client.until("the Keys page", |mirror| shows(mirror, MENU_PANEL, "Focus the window to the left"));
    let focus_left = row_target(client.session.mirror(), "Focus the window to the left");
    client.click(MENU_PANEL, focus_left);
    client.click(MENU_PANEL, focus_left);
    client.until("the capture", |mirror| shows(mirror, MENU_PANEL, "press the keys"));
    client.key("y", mods::ALT);
    client.until("the saved chord", |mirror| shows(mirror, MENU_PANEL, "alt+y saved."));
    let saved = desktop.settings_when(|saved| saved.lines().any(|line| line.starts_with("focus-left = [\"alt+y\"]")));
    assert!(saved.lines().any(|line| line.starts_with("focus-left = [\"alt+y\"]")), "{saved}");
    // A chord another command holds asks first; Esc keeps it there.
    client.key("Enter", 0);
    client.until("the capture", |mirror| shows(mirror, MENU_PANEL, "press the keys"));
    client.key("l", mods::ALT);
    client.until("the conflict", |mirror| shows(mirror, MENU_PANEL, "already does") && shows(mirror, MENU_PANEL, "Focus the window to the right"));
    client.key("Escape", 0);
    client.until("kept", |mirror| shows(mirror, MENU_PANEL, "Kept."));
    client.key("Escape", 0);
    client.until("the Main page", |mirror| shows(mirror, MENU_PANEL, "Quit Zydra"));
    client.key("Escape", 0);
    client.until("the menu closed", |mirror| panel(mirror, MENU_PANEL).is_none());
    // The server took the new chord without a restart.
    client.key("y", mods::ALT);
    client.until("focus moving left", |mirror| mirror.scene().and_then(|scene| scene.focus).is_some_and(|focus| focus != right));
}

#[test]
fn the_settings_page_changes_the_look_and_saves_it() {
    let desktop = Desktop::start("settings");
    let mut client = desktop.connect();
    client.key("m", mods::ALT);
    client.until("the menu", |mirror| shows(mirror, MENU_PANEL, "Settings"));
    client.key(",", 0);
    client.until("the Settings page", |mirror| shows(mirror, MENU_PANEL, "Desktop look") && shows(mirror, MENU_PANEL, "Jacaranda"));
    let wallpaper = row_target(client.session.mirror(), "Wallpaper");
    client.click(MENU_PANEL, wallpaper);
    client.until("the next wallpaper", |mirror| shows(mirror, MENU_PANEL, "Lavender"));
    let saved = desktop.settings_when(|saved| saved.contains("\nwallpaper = \"lavender\"\n"));
    assert!(saved.contains("\nwallpaper = \"lavender\"\n"), "{saved}");
    // Transparency off greys Frosted out: no target on its row any more.
    let frosted = row_target(client.session.mirror(), "Frosted");
    let transparency = row_target(client.session.mirror(), "Transparency");
    client.click(MENU_PANEL, transparency);
    client.until("solid glass", |mirror| panel(mirror, MENU_PANEL).is_some_and(|menu| !menu.targets.iter().any(|target| target.action == frosted)));
    let saved = desktop.settings_when(|saved| saved.contains("\ntransparency = 0\n"));
    assert!(saved.contains("\ntransparency = 0\n"), "{saved}");
    // The first run's commented template is still around them.
    assert!(saved.contains("\n# layout = \"tiling\"\n") && saved.contains("\n# scrollback = 10000\n"), "{saved}");
}

/// What the menu changes and what the user wrote live in one file: the
/// server starts from the user's lines, says which one it skipped, and a
/// change made in the menu rewrites only its own line.
#[test]
fn a_config_file_written_by_hand_sets_the_desktop_and_a_menu_change_keeps_the_rest() {
    let config = "# my own note\nwallpaper = \"dunes\"   # mine\nbogus = 1\nscrollback = 7\n\n[theme]\nbackground = \"#102030\"\n";
    let desktop = Desktop::start_with("handmade", Some(config));
    let mut client = desktop.connect();
    client.until("the theme's background", |mirror| mirror.scene().is_some_and(|scene| scene.theme.background == [0x10, 0x20, 0x30]));
    let warned = |mirror: &Mirror| mirror.scene().is_some_and(|scene| scene.notifications.iter().any(|note| note.body.contains("line 3: bogus is not a setting")));
    client.until("the warning about bogus", warned);
    client.key("m", mods::ALT);
    client.until("the menu", |mirror| shows(mirror, MENU_PANEL, "Settings"));
    client.key(",", 0);
    client.until("the Settings page", |mirror| shows(mirror, MENU_PANEL, "Dunes"));
    let wallpaper = row_target(client.session.mirror(), "Wallpaper");
    client.click(MENU_PANEL, wallpaper);
    client.until("the next wallpaper", |mirror| shows(mirror, MENU_PANEL, "Grid"));
    let saved = desktop.settings_when(|saved| saved.contains("grid"));
    assert_eq!(saved, config.replace("\"dunes\"", "\"grid\""));
}

/// The file is read again when a terminal attaches: an edit made while
/// the desktop runs shows on the next attach, without a restart.
#[test]
fn an_edit_to_the_file_applies_when_a_terminal_attaches() {
    let desktop = Desktop::start("reattach");
    let first = desktop.connect();
    let written = desktop.settings_when(|saved| saved.contains("# wallpaper = \"\""));
    let edited = written.replace("# wallpaper = \"\"", "wallpaper = \"grid\"").replace("[theme]\n", "[theme]\nbackground = \"#203040\"\n");
    assert_ne!(edited, written, "{written}");
    std::fs::write(config_path(&desktop.dir), &edited).unwrap();
    let mut client = desktop.connect();
    drop(first);
    client.until("the edited background", |mirror| mirror.scene().is_some_and(|scene| scene.theme.background == [0x20, 0x30, 0x40]));
    client.key("m", mods::ALT);
    client.until("the menu", |mirror| shows(mirror, MENU_PANEL, "Settings"));
    client.key(",", 0);
    client.until("the edited wallpaper", |mirror| shows(mirror, MENU_PANEL, "Grid"));
    assert_eq!(std::fs::read_to_string(config_path(&desktop.dir)).unwrap(), edited, "reading it wrote nothing");
}

/// Not on macOS: there `cloud::gui_program` reads no desktop entries (a Mac
/// has none), so a command is never a GUI app (GitHub macos-15, 2026-12-14).
#[cfg(not(target_os = "macos"))]
#[test]
fn starting_a_gui_app_points_to_the_cloud_once() {
    let desktop = Desktop::start("gui");
    let mut client = desktop.connect();
    let pointer = "GUI apps open on a cloud desktop";
    for round in 0..2 {
        let windows = client.session.mirror().scene().unwrap().windows.len();
        client.key("p", mods::ALT);
        client.until("the launcher", |mirror| shows(mirror, LAUNCHER_PANEL, "Terminal"));
        for letter in GUI_APP.chars() {
            client.key(&letter.to_string(), 0);
        }
        client.until("the GUI app listed", |mirror| shows(mirror, LAUNCHER_PANEL, &format!("/  {GUI_APP}")) && shows(mirror, LAUNCHER_PANEL, "Commands"));
        client.key("Enter", 0);
        client.until("its window", |mirror| mirror.scene().is_some_and(|scene| scene.windows.len() == windows + 1));
        let shown = client.session.mirror().scene().unwrap().notifications.iter().filter(|notification| notification.body.starts_with(pointer)).count();
        assert_eq!(shown, 1, "round {round}: the pointer shows once per session");
    }
}

#[test]
fn the_status_bar_sits_on_the_last_row_and_its_cloud_item_opens_the_cloud_page() {
    let desktop = Desktop::start("bar");
    let mut client = desktop.connect();
    let bar = panel(client.session.mirror(), STATUS_PANEL).unwrap().clone();
    assert_eq!((bar.kind, bar.rect.top, bar.rect.width), (PanelKind::STATUS_BAR, 39, 120));
    let shown = text(&bar);
    assert!(shown.contains("Cloud") && shown.contains("menu") && shown.contains("apps"), "{shown}");
    assert!(bar.targets.iter().any(|target| target.action == CLOUD_ACTION));
    client.click(STATUS_PANEL, CLOUD_ACTION);
    client.until("the Cloud page", |mirror| shows(mirror, MENU_PANEL, "Try a cloud desktop"));
    let model = client.session.mirror().model(MENU_PANEL).expect("the page's model").clone();
    assert!(model.entries.iter().any(|entry| entry.label == "Plans: $20, $40"));
    client.key("Escape", 0);
    client.until("the Main page", |mirror| shows(mirror, MENU_PANEL, "Quit Zydra"));
    client.key("Escape", 0);
    client.until("the menu closed", |mirror| panel(mirror, MENU_PANEL).is_none());
}

#[test]
fn the_menu_moves_by_keys_and_picks_by_click() {
    let desktop = Desktop::start("menu");
    let mut client = desktop.connect();
    client.key("m", mods::ALT);
    client.until("the menu", |mirror| shows(mirror, MENU_PANEL, "Detach"));
    let before = panel(client.session.mirror(), MENU_PANEL).unwrap().selected;
    client.key("ArrowDown", 0);
    client.until("the selection moving", |mirror| panel(mirror, MENU_PANEL).is_some_and(|panel| panel.selected != before));
    // A click on the Settings row opens its page.
    let menu = panel(client.session.mirror(), MENU_PANEL).unwrap().clone();
    let row = menu.rows.iter().position(|row| row.runs.iter().any(|run| run.text.contains("Settings"))).unwrap();
    let target = menu.targets.iter().find(|target| target.rect.top == row as i32).unwrap();
    client.click(MENU_PANEL, target.action);
    client.until("the Settings page", |mirror| shows(mirror, MENU_PANEL, "Restore my windows after a restart") && shows(mirror, MENU_PANEL, "Keep terminal text"));
    client.key("Escape", 0);
    client.until("the Main page", |mirror| shows(mirror, MENU_PANEL, "Quit Zydra"));
}

#[test]
fn detach_and_quit_end_the_connection_as_planned() {
    let desktop = Desktop::start("quit");
    let mut client = desktop.connect();
    let windows = client.session.mirror().scene().unwrap().windows.len();
    client.key("m", mods::ALT);
    client.until("the menu", |mirror| shows(mirror, MENU_PANEL, "Detach"));
    client.key("d", 0);
    client.until("the Close", |_| false);
    let (code, reason) = client.closed.clone().expect("a Close");
    assert_eq!((code, reason.as_str()), (close::LEFT, "detached"));
    // The desktop kept running: a new client sees the same windows.
    let mut again = desktop.connect();
    assert_eq!(again.session.mirror().scene().unwrap().windows.len(), windows);
    again.key("m", mods::ALT);
    again.until("the menu", |mirror| shows(mirror, MENU_PANEL, "Quit Zydra"));
    again.key("q", 0);
    again.until("the Close", |_| false);
    assert_eq!(again.closed.as_ref().map(|(code, _)| *code), Some(close::LEFT));
    let mut server = desktop;
    let deadline = Instant::now() + DEADLINE;
    while server.server.try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "Quit ends the server");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn alt_p_lists_terminal_first_and_enter_opens_another_window() {
    let desktop = Desktop::start("launcher");
    let mut client = desktop.connect();
    let windows = client.session.mirror().scene().unwrap().windows.len();
    client.key("p", mods::ALT);
    client.until("the launcher", |mirror| shows(mirror, LAUNCHER_PANEL, "Terminal"));
    client.key("Enter", 0);
    client.until("a new window", |mirror| mirror.scene().is_some_and(|scene| scene.windows.len() == windows + 1) && panel(mirror, LAUNCHER_PANEL).is_none());
    // The launcher's search finds a command on PATH; Escape closes it.
    client.key("p", mods::ALT);
    client.until("the launcher", |mirror| shows(mirror, LAUNCHER_PANEL, "Terminal"));
    for letter in ["s", "h"] {
        client.key(letter, 0);
    }
    client.until("the query", |mirror| shows(mirror, LAUNCHER_PANEL, "/  sh"));
    client.key("Escape", 0);
    client.until("the launcher closed", |mirror| panel(mirror, LAUNCHER_PANEL).is_none());
}

/// Boxy tiles (owner, 2026-12-20): Settings turns it on, the desktop's two
/// windows meet edge to edge, square, the line between them drawn by one
/// of them only, and the setting is saved.
#[test]
fn boxy_tiles_meet_edge_to_edge_with_one_line_and_is_saved() {
    use zydra_proto::scene::{Chrome, corner_bits};
    let desktop = Desktop::start("boxy");
    let mut client = desktop.connect();
    client.open_terminal();
    let chromes = |mirror: &Mirror| -> Vec<Chrome> {
        let mut chromes: Vec<Chrome> = mirror.scene().map(|scene| scene.windows.iter().filter_map(|window| window.place.chrome).collect()).unwrap_or_default();
        chromes.sort_by_key(|chrome| chrome.tile.left);
        chromes
    };
    let boxy = |mirror: &Mirror| {
        let chromes = chromes(mirror);
        chromes.len() == 2 && chromes[0].tile.left + i32::from(chromes[0].tile.width) == chromes[1].tile.left
    };
    assert!(!boxy(client.session.mirror()), "gaps by default: {:?}", chromes(client.session.mirror()));
    client.key("m", mods::ALT);
    client.until("the menu", |mirror| shows(mirror, MENU_PANEL, "Settings"));
    client.key(",", 0);
    client.until("the Settings page", |mirror| shows(mirror, MENU_PANEL, "Boxy tiles"));
    let target = row_target(client.session.mirror(), "Boxy tiles");
    client.click(MENU_PANEL, target);
    client.until("Boxy tiles", boxy);
    let chromes = chromes(client.session.mirror());
    let (left, right) = (chromes[0], chromes[1]);
    // The focused (new) window fills the screen down to the status bar,
    // its neighbour just past the left edge.
    assert_eq!((right.tile.left, right.tile.top, right.tile.width, right.tile.height), (0, 0, 120, 39), "no margins: {right:?}");
    assert_eq!(right.corners >> 4, 0x0f, "the focused window draws its whole frame: {right:?}");
    for chrome in [left, right] {
        assert_eq!(chrome.corners & 0x0f, 0, "square: {chrome:?}");
        assert!(!chrome.separator);
    }
    let draws = |chrome: Chrome, bit: u8| chrome.corners & bit != 0;
    assert!(draws(left, corner_bits::DRAW_RIGHT) ^ draws(right, corner_bits::DRAW_LEFT), "one line between them: {left:?} {right:?}");
    // In config.toml, the one settings file: the template's line, set.
    let saved = desktop.settings_when(|saved| saved.lines().any(|line| line.starts_with("boxy = true")));
    assert!(saved.lines().any(|line| line.starts_with("boxy = true")), "{saved}");
}

/// Boxy written into config.toml while the desktop runs: the next attach
/// shows the tiles edge to edge, as the Settings switch does.
#[test]
fn boxy_written_in_the_file_applies_when_a_terminal_attaches() {
    let desktop = Desktop::start("boxy-file");
    let mut first = desktop.connect();
    first.open_terminal();
    let edge_to_edge = |mirror: &Mirror| {
        let mut tiles: Vec<_> = mirror.scene().map(|scene| scene.windows.iter().filter_map(|window| window.place.chrome).map(|chrome| chrome.tile).collect()).unwrap_or_default();
        tiles.sort_by_key(|tile| tile.left);
        tiles.len() == 2 && tiles[0].left + i32::from(tiles[0].width) == tiles[1].left
    };
    first.until("two windows", |mirror| mirror.scene().is_some_and(|scene| scene.windows.iter().filter(|window| window.place.chrome.is_some()).count() == 2));
    assert!(!edge_to_edge(first.session.mirror()), "gaps by default");
    let written = desktop.settings_when(|saved| saved.contains("# boxy = false"));
    let edited = written.replace("# boxy = false", "boxy = true");
    std::fs::write(config_path(&desktop.dir), &edited).unwrap();
    let mut client = desktop.connect();
    drop(first);
    client.until("Boxy tiles from the file", edge_to_edge);
}
