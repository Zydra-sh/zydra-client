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
        let dir = std::env::temp_dir().join(format!("zydra-ui-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("run")).unwrap();
        std::fs::set_permissions(dir.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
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

impl Desktop {
    /// The settings file the server writes (`Dirs`: `XDG_CONFIG_HOME` on
    /// Linux, the home's Library on macOS) once it says `done`: the server
    /// writes it on its saver thread, a moment after the screen shows the
    /// change.
    fn settings_when(&self, done: impl Fn(&str) -> bool) -> String {
        let path = if cfg!(target_os = "macos") {
            self.dir.join("Library/Application Support/sh.zydra.zydra/local-settings.json")
        } else {
            self.dir.join("config/zydra/local-settings.json")
        };
        let deadline = Instant::now() + DEADLINE;
        loop {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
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
    let saved = desktop.settings_when(|saved| saved.contains("\"focus-left\"") && saved.contains("\"alt+y\""));
    assert!(saved.contains("\"focus-left\"") && saved.contains("\"alt+y\""), "{saved}");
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
    let saved = desktop.settings_when(|saved| saved.contains("\"wallpaper\": \"lavender\""));
    assert!(saved.contains("\"wallpaper\": \"lavender\""), "{saved}");
    // Transparency off greys Frosted out: no target on its row any more.
    let frosted = row_target(client.session.mirror(), "Frosted");
    let transparency = row_target(client.session.mirror(), "Transparency");
    client.click(MENU_PANEL, transparency);
    client.until("solid glass", |mirror| panel(mirror, MENU_PANEL).is_some_and(|menu| !menu.targets.iter().any(|target| target.action == frosted)));
    let saved = desktop.settings_when(|saved| saved.contains("\"transparency\": 0"));
    assert!(saved.contains("\"transparency\": 0"), "{saved}");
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
    client.until("the Settings page", |mirror| shows(mirror, MENU_PANEL, "Reopen my commands after a restart"));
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
