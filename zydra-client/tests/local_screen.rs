// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra` in a pseudo-terminal on the local desktop,
//! in `tests/screen.rs`'s style: a shell and the status bar show, Alt+M then
//! Detach ends the client, `zydra` again shows the same screen, Alt+M then
//! Quit Zydra ends the server.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::pty::{DEADLINE, Pty};

const COLS: u16 = 120;
const ROWS: u16 = 36;
/// The probe's last query is DA1; this answer ends it at once.
const DA1_REPLY: &[u8] = b"\x1b[?62;c";
const ALT_M: &[u8] = b"\x1bm";
const READY: &str = "zydra-local-ready";

struct Home(PathBuf);

impl Home {
    fn new(name: &str) -> Self {
        let home = std::env::temp_dir().join(format!("zydra-screen-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        for dir in ["run", "state", "config"] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        std::fs::set_permissions(home.join("run"), std::fs::Permissions::from_mode(0o700)).unwrap();
        // A shell that says it is there, then echoes what it is sent.
        let shell = home.join("shell");
        std::fs::write(&shell, format!("#!/bin/sh\necho {READY}\nexec cat\n")).unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(home)
    }

    fn zydra(&self) -> Pty {
        self.zydra_with(&self.0.join("shell"))
    }

    fn zydra_with(&self, shell: &Path) -> Pty {
        self.zydra_in(shell, &[])
    }

    fn zydra_in(&self, shell: &Path, more: &[(&str, &OsStr)]) -> Pty {
        let (run, state, config) = (self.0.join("run"), self.0.join("state"), self.0.join("config"));
        let mut env: Vec<(&str, &OsStr)> =
            vec![("XDG_RUNTIME_DIR", run.as_os_str()), ("XDG_STATE_HOME", state.as_os_str()), ("XDG_CONFIG_HOME", config.as_os_str()), ("ZYDRA_LOCAL_SHELL", shell.as_os_str())];
        env.extend(more);
        let log = self.0.join("zydra.log");
        let args = [OsStr::new("--tier"), OsStr::new("text"), OsStr::new("--log"), log.as_os_str()];
        let mut pty = Pty::spawn(Path::new(env!("CARGO_BIN_EXE_zydra")), &args, &self.0, &env, COLS, ROWS);
        until_raw(&pty, "the alternate screen", |raw| raw.windows(8).any(|window| window == b"\x1b[?1049h"));
        pty.write(DA1_REPLY);
        pty
    }

    fn log(&self) -> String {
        let client = std::fs::read_to_string(self.0.join("zydra.log")).unwrap_or_default();
        let server = std::fs::read_to_string(self.0.join("state").join("zydra").join("local-server.log")).unwrap_or_default();
        format!("client log:\n{client}\nserver log:\n{server}")
    }

    /// Writes the settings, where this system reads them.
    fn configure(&self, text: &str) {
        let config = if cfg!(target_os = "macos") { self.0.join("Library/Application Support/sh.zydra.zydra") } else { self.0.join("config/zydra") };
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("config.toml"), text).unwrap();
    }

    fn info(&self) -> PathBuf {
        self.0.join("run").join("zydra").join("local.info")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Some(pid) = std::fs::read_to_string(self.info()).ok().and_then(|text| text.split_whitespace().next().map(str::to_owned)) {
            let _ = std::process::Command::new("kill").arg(pid).status();
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn until_raw(pty: &Pty, what: &str, done: impl Fn(&[u8]) -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !done(&pty.raw()) {
        assert!(Instant::now() < deadline, "no {what}; the output:\n{:?}", String::from_utf8_lossy(&pty.raw()));
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn until(pty: &Pty, home: &Home, what: &str, done: impl Fn(&vt100::Screen) -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !pty.screen(&done) {
        assert!(Instant::now() < deadline, "no {what}; the screen:\n{}\n{}", pty.contents(), home.log());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The bottom row: the status bar.
fn status_row(screen: &vt100::Screen) -> String {
    screen.contents_between(ROWS - 1, 0, ROWS - 1, COLS)
}

fn desktop(screen: &vt100::Screen) -> bool {
    let bar = status_row(screen);
    screen.contents().contains(READY) && bar.contains("menu") && bar.contains("Cloud")
}

#[test]
fn zydra_shows_a_shell_detach_leaves_it_running_and_zydra_comes_back_to_it() {
    let home = Home::new("detach");
    let mut zydra = home.zydra();
    until(&zydra, &home, "the shell and the status bar", desktop);
    zydra.write(b"hello local\r");
    until(&zydra, &home, "the echo", |screen| screen.contents().contains("hello local"));
    let before = zydra.contents();

    // Alt+M, then Detach: the client ends; the server and its shell stay.
    zydra.write(ALT_M);
    until(&zydra, &home, "the menu", |screen| screen.contents().contains("Quit Zydra") && screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert!(home.info().exists(), "the server keeps running");

    // zydra again: the same shell, its screen as it was.
    let mut again = home.zydra();
    until(&again, &home, "the same desktop", |screen| desktop(screen) && screen.contents().contains("hello local"));
    assert!(before.contains("hello local") && again.contents().contains("hello local"));

    // Alt+M, then Quit Zydra: the client ends and so does the server.
    again.write(ALT_M);
    until(&again, &home, "the menu", |screen| screen.contents().contains("Quit Zydra"));
    again.write(b"q");
    assert_eq!(again.wait(), 0, "{}", home.log());
    let deadline = Instant::now() + Duration::from_secs(10);
    while home.info().exists() {
        assert!(Instant::now() < deadline, "the server removes its info on exit\n{}", home.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn alt_p_enter_opens_another_terminal() {
    let home = Home::new("launcher");
    let mut zydra = home.zydra();
    until(&zydra, &home, "the shell and the status bar", desktop);
    zydra.write(b"first window\r");
    until(&zydra, &home, "the echo", |screen| screen.contents().contains("first window"));
    zydra.write(b"\x1bp");
    until(&zydra, &home, "the launcher", |screen| screen.contents().contains("Terminal"));
    zydra.write(b"\r");
    // The new window takes the screen's width; the first one peeks.
    until(&zydra, &home, "a second shell", |screen| screen.contents().contains(READY) && !screen.contents().contains("first window"));
    zydra.write(ALT_M);
    until(&zydra, &home, "the menu", |screen| screen.contents().contains("Quit Zydra"));
    zydra.write(b"q");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}

#[test]
fn the_keys_page_rebinds_the_launcher_and_the_new_chord_opens_it() {
    let home = Home::new("keys");
    let mut zydra = home.zydra();
    until(&zydra, &home, "the shell and the status bar", desktop);
    // Alt+/: the Keys page, on its first command; down one is the launcher.
    zydra.write(b"\x1b/");
    until(&zydra, &home, "the Keys page", |screen| screen.contents().contains("Open the launcher") && screen.contents().contains("saved on this computer"));
    zydra.write(b"\x1b[B");
    zydra.write(b"\r");
    until(&zydra, &home, "the capture", |screen| screen.contents().contains("press the keys"));
    zydra.write(b"\x1by");
    until(&zydra, &home, "the saved chord", |screen| screen.contents().contains("alt+y saved."));
    // The server writes the file on its saver thread, a moment after the
    // screen shows the change.
    // XDG_CONFIG_HOME's zydra/, or on macOS (which ignores it) HOME's
    // Library/Application Support/sh.zydra.zydra/.
    let config = if cfg!(target_os = "macos") { home.0.join("Library").join("Application Support").join("sh.zydra.zydra") } else { home.0.join("config").join("zydra") };
    let path = config.join("config.toml");
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut saved = String::new();
    while !saved.contains("\nlauncher = [\"alt+y\"]") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        saved = std::fs::read_to_string(&path).unwrap_or_default();
    }
    assert!(saved.contains("\nlauncher = [\"alt+y\"]"), "{saved}");
    // Alt+M closes the page; Alt+Y opens the launcher now.
    zydra.write(ALT_M);
    until(&zydra, &home, "the page closed", |screen| !screen.contents().contains("saved on this computer"));
    zydra.write(b"\x1by");
    until(&zydra, &home, "the launcher", |screen| screen.contents().contains("Terminal") && screen.contents().contains("a new shell"));
    zydra.write(b"\r");
    until(&zydra, &home, "the launcher closed", |screen| !screen.contents().contains("a new shell"));
    zydra.write(ALT_M);
    until(&zydra, &home, "the menu", |screen| screen.contents().contains("Quit Zydra"));
    zydra.write(b"q");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}

/// What an older desktop with one shell is like when `zydra` comes to it.
#[derive(Default)]
struct Older {
    /// Its config.toml while it runs, and the one the new client finds.
    config: &'static str,
    edited: Option<&'static str>,
    /// Typed in its shell, printing `busy-42`.
    line: Option<&'static str>,
    /// The new client's environment has this too.
    env: Option<(&'static str, &'static str)>,
}

/// `zydra` on a desktop an older version left running, up to the first thing
/// the new client shows: whether that is the question. With it, `q` left the
/// desktop alone; without, its shell is back in its folder.
fn asks_about(name: &str, older: &Older) -> (bool, String) {
    let home = Home::new(name);
    let shell = home.0.join("sh");
    std::os::unix::fs::symlink("/bin/sh", &shell).unwrap();
    home.configure(older.config);
    let mut zydra = home.zydra_with(&shell);
    until(&zydra, &home, "the shell's prompt", |screen| screen.contents().contains('$') && status_row(screen).contains("menu"));
    zydra.write(b"cd state; echo old-$((6*7))\r");
    until(&zydra, &home, "the echo", |screen| screen.contents().contains("old-42"));
    if let Some(line) = older.line {
        zydra.write(format!("{line}\r").as_bytes());
        until(&zydra, &home, "the program", |screen| screen.contents().contains("busy-42"));
    }
    zydra.write(ALT_M);
    until(&zydra, &home, "the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    if let Some(edited) = older.edited {
        home.configure(edited);
    }
    let info = std::fs::read_to_string(home.info()).unwrap();
    let words: Vec<&str> = info.split_whitespace().collect();
    std::fs::write(home.info(), format!("{} 0.0.1 {}\n", words[0], words[2])).unwrap();
    let same = || std::fs::read_to_string(home.info()).is_ok_and(|info| info.split_whitespace().next() == Some(words[0]));

    let env: Vec<(&str, &OsStr)> = older.env.iter().map(|(name, value)| (*name, OsStr::new(*value))).collect();
    let mut again = home.zydra_in(&shell, &env);
    let question = |screen: &vt100::Screen| screen.contents().contains("runs zydra 0.0.1");
    until(&again, &home, "the question or the desktop", |screen| question(screen) || screen.contents().contains('$') && status_row(screen).contains("menu"));
    if again.screen(question) {
        again.write(b"q");
        until(&again, &home, "what q left", |screen| screen.contents().contains("nothing was changed"));
        again.write(b"q");
        again.wait();
        assert!(same(), "the desktop still runs");
        return (true, String::new());
    }
    assert!(!same(), "a new server");
    until(&again, &home, "the notice", |screen| screen.contents().contains("Zydra was updated and restarted"));
    let notice = again.contents();
    again.write(b"echo in-${PWD##*/}\r");
    until(&again, &home, "the shell in its folder", |screen| screen.contents().contains("in-state"));
    (false, notice)
}

/// With only a shell at its prompt it restarts without a question, and says
/// so once: what is back, what isn't and where to change that.
#[test]
fn an_older_desktop_with_nothing_running_restarts_and_says_so() {
    let (asked, notice) = asks_about("older-idle", &Older::default());
    assert!(!asked);
    assert!(notice.contains("Windows and folders are back, earlier text") && notice.contains("isn't. Keep terminal text: Alt+M, Settings."), "{notice}");
    let (asked, notice) = asks_about("older-text", &Older { config: "keep_text = true\n", ..Older::default() });
    assert!(!asked);
    assert!(notice.contains("Windows and folders are back.") && !notice.contains("earlier text"), "{notice}");
}

/// Two terminals run `zydra` on an older idle desktop at the same moment:
/// one of them has the restarted desktop, and the other has it too or let go
/// of it once.
#[test]
fn two_clients_updating_at_once_leave_one_attached() {
    for round in 0..4 {
        let home = Home::new(&format!("older-two-{round}"));
        let shell = home.0.join("sh");
        std::os::unix::fs::symlink("/bin/sh", &shell).unwrap();
        let mut zydra = home.zydra_with(&shell);
        until(&zydra, &home, "the shell's prompt", |screen| screen.contents().contains('$') && status_row(screen).contains("menu"));
        zydra.write(ALT_M);
        until(&zydra, &home, "the menu", |screen| screen.contents().contains("Detach"));
        zydra.write(b"d");
        assert_eq!(zydra.wait(), 0, "{}", home.log());
        let info = std::fs::read_to_string(home.info()).unwrap();
        let words: Vec<&str> = info.split_whitespace().collect();
        std::fs::write(home.info(), format!("{} 0.0.1 {}\n", words[0], words[2])).unwrap();

        let mut both = std::thread::scope(|scope| {
            let clients = [(); 2].map(|()| scope.spawn(|| home.zydra_with(&shell)));
            clients.map(|client| client.join().unwrap())
        });
        let desktop = |pty: &Pty| pty.screen(|screen| screen.contents().contains('$') && status_row(screen).contains("menu"));
        let deadline = Instant::now() + DEADLINE;
        // Each has the desktop, or had it and ended.
        loop {
            let ended = both.each_mut().map(Pty::ended);
            assert_ne!(ended, [true, true], "round {round}: both ended\n{}\n{}\n{}", both[0].contents(), both[1].contents(), home.log());
            if (0..2).all(|index| ended[index] || desktop(&both[index])) && ended != [false, false] {
                break;
            }
            assert!(Instant::now() < deadline, "round {round}: no desktop\n{}\n{}\n{}", both[0].contents(), both[1].contents(), home.log());
            std::thread::sleep(Duration::from_millis(20));
        }
        // And it stays that way.
        std::thread::sleep(Duration::from_millis(700));
        let left = usize::from(both[0].ended());
        assert!(both[1 - left].ended() && !both[left].ended(), "round {round}: one client stays\n{}", home.log());
        assert!(both[1 - left].contents().contains("Opened in another terminal"), "{}", both[1 - left].contents());
        both[left].write(b"echo mine-$((6*7))\r");
        until(&both[left], &home, "the desktop answering", |screen| screen.contents().contains("mine-42"));
    }
}

/// Restarted with nothing saved to bring back, it says that too.
#[test]
fn an_older_desktop_that_saved_nothing_says_so_after_a_restart() {
    let home = Home::new("older-unsaved");
    let mut zydra = home.zydra();
    until(&zydra, &home, "the desktop", desktop);
    zydra.write(ALT_M);
    until(&zydra, &home, "the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    let info = std::fs::read_to_string(home.info()).unwrap();
    let words: Vec<&str> = info.split_whitespace().collect();
    std::fs::write(home.info(), format!("{} 0.0.1 {}\n", words[0], words[2])).unwrap();
    // The new client keeps its state elsewhere.
    let state = home.0.join("elsewhere");
    let mut again = home.zydra_in(&home.0.join("shell"), &[("XDG_STATE_HOME", state.as_os_str())]);
    until(&again, &home, "the question", |screen| screen.contents().contains("runs zydra 0.0.1"));
    again.write(b"r");
    until(&again, &home, "the notice", |screen| screen.contents().contains("Zydra was updated and restarted") && screen.contents().contains("No saved windows were found."));
}

/// Anything that a restart could lose or change is asked about.
#[test]
fn an_older_desktop_is_asked_about_when_a_restart_could_cost_something() {
    let cases = [
        ("older-busy", Older { line: Some("echo busy-$((6*7)); sleep 300"), ..Older::default() }),
        ("older-job", Older { line: Some("sleep 300 & echo busy-$((6*7))"), ..Older::default() }),
        ("older-off", Older { config: "restore = false\n", ..Older::default() }),
        ("older-broken", Older { config: "restore = false\n", edited: Some("restore = \n"), ..Older::default() }),
        ("older-ssh", Older { env: Some(("SSH_CONNECTION", "192.0.2.1 50000 192.0.2.2 22")), ..Older::default() }),
    ];
    for (name, older) in cases {
        assert!(asks_about(name, &older).0, "{name}");
    }
}
