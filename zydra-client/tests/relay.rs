// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra relay`, what `zydra ssh` runs on the other machine, end to end
//! over its stdin and stdout: it starts the local desktop when none runs,
//! the desktop and its shells outlive a relay whose stdin ended (a dropped
//! SSH link), the next relay attaches to the same shell, and a desktop of
//! another version is attached to only when the client says so.
#![cfg(all(unix, feature = "local"))]

use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use zydra_proto::client::{Framing, Session};
use zydra_proto::control::{Capability, Control, DeviceKind, Hello};
use zydra_proto::input::{Input, InputEvent, Key, KeyAction};
use zydra_proto::{Message, Screen};

const ZYDRA: &str = env!("CARGO_BIN_EXE_zydra");
const WAIT: Duration = Duration::from_secs(15);

/// A machine's directories (in `/tmp`, short enough for a socket path)
/// and a stand-in shell.
struct Machine(PathBuf);

impl Machine {
    fn new(name: &str) -> Self {
        let dir = Path::new("/tmp").join(format!("zydra-relay-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["run", "state", "config"] {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir.join(sub)).unwrap();
        }
        // A shell that reads lines and evaluates them, so a variable set
        // through one relay is still there through the next.
        let shell = dir.join("shell");
        std::fs::write(&shell, "#!/bin/sh\necho relay-ready\nwhile read -r line; do eval \"$line\"; done\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self(dir)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(ZYDRA);
        command
            .current_dir("/")
            .args(args)
            .env("XDG_RUNTIME_DIR", self.0.join("run"))
            .env("XDG_STATE_HOME", self.0.join("state"))
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("HOME", &self.0)
            .env("ZYDRA_LOCAL_SHELL", self.0.join("shell"))
            .env_remove("ZYDRA_LOCAL_COLUMNS");
        command
    }

    fn socket(&self) -> PathBuf {
        self.0.join("run/zydra/local.sock")
    }

    /// The running desktop's pid, from `local.info`.
    fn server_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.socket().with_extension("info")).ok()?.split_whitespace().next()?.parse().ok()
    }
}

impl Drop for Machine {
    fn drop(&mut self) {
        // A stand-in info file may name this test process.
        if let Some(pid) = self.server_pid().filter(|pid| *pid != std::process::id()) {
            let _ = Command::new("kill").arg(pid.to_string()).status();
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A protocol client on a relay's stdin and stdout, as `zydra ssh` is on
/// ssh's.
struct Viewer {
    child: Child,
    stdin: Option<ChildStdin>,
    bytes: mpsc::Receiver<Vec<u8>>,
    session: Session,
    /// What the relay wrote to stderr, and the desktop's log: for a
    /// failure's message.
    stderr: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    log: PathBuf,
    received: usize,
}

impl Viewer {
    fn start(machine: &Machine, args: &[&str]) -> Self {
        let mut child = machine.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let mut errors = child.stderr.take().unwrap();
        let stderr = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = stderr.clone();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(count @ 1..) = errors.read(&mut buffer) {
                kept.lock().unwrap().extend_from_slice(&buffer[..count]);
            }
        });
        let (to, bytes) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buffer = vec![0; 1 << 16];
            while let Ok(count) = stdout.read(&mut buffer) {
                if count == 0 || to.send(buffer[..count].to_vec()).is_err() {
                    return;
                }
            }
        });
        let mut session = Session::new(Framing::Stream);
        let hello = Hello {
            protocol: 1,
            client: "relay-test".into(),
            version: "0".into(),
            device: DeviceKind::DESKTOP,
            viewer: Screen { cols: 100, rows: 30, cell_width: 10, cell_height: 20 },
            capabilities: vec![Capability::RICH_SCENE],
        };
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(&session.encode(Message::Control(Control::Hello(hello))).unwrap()).unwrap();
        let log = machine.0.join("state/zydra/local-server.log");
        Self { child, stdin: Some(stdin), bytes, session, stderr, log, received: 0 }
    }

    fn screen(&self) -> String {
        let Some(scene) = self.session.mirror().scene() else { return String::new() };
        let mut text = String::new();
        for window in &scene.windows {
            let Some(pane) = self.session.mirror().pane(window.handle) else { continue };
            for index in 0..u64::from(pane.size().rows) {
                if let Some(row) = pane.row(pane.top() + index) {
                    text.extend(row.runs.iter().map(|run| run.text.as_str()));
                    text.push('\n');
                }
            }
        }
        text
    }

    fn until_shown(&mut self, what: &str) {
        let deadline = Instant::now() + WAIT;
        while !self.screen().contains(what) {
            let left = deadline.saturating_duration_since(Instant::now());
            assert!(
                !left.is_zero(),
                "{what:?} never showed after {} bytes:\n{}\nrelay stderr: {}\ndesktop log: {}",
                self.received,
                self.screen(),
                String::from_utf8_lossy(&self.stderr.lock().unwrap()),
                std::fs::read_to_string(&self.log).unwrap_or_default()
            );
            match self.bytes.recv_timeout(left.min(Duration::from_millis(50))) {
                Ok(bytes) => {
                    self.received += bytes.len();
                    self.session.feed(&bytes).expect("the relay keeps the protocol");
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(Duration::from_millis(50)),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            {
                let outgoing = self.session.take_outgoing();
                if let Some(stdin) = &mut self.stdin {
                    for frame in outgoing {
                        let _ = stdin.write_all(&frame);
                    }
                }
            }
        }
    }

    fn type_line(&mut self, line: &str) {
        let scene = self.session.mirror().scene().map_or(0, |scene| scene.revision);
        for char in line.chars().map(String::from).chain(["Enter".to_owned()]) {
            let (text, code) = if char == "Enter" { (String::new(), "Enter".to_owned()) } else { (char.clone(), String::new()) };
            for action in [KeyAction::Press, KeyAction::Release] {
                let key = Key { key: char.clone(), code: code.clone(), mods: 0, text: text.clone(), action };
                let frame = self.session.encode(Message::Input(Input { scene, pane: 0, event: InputEvent::Key(key) })).unwrap();
                self.stdin.as_mut().unwrap().write_all(&frame).unwrap();
            }
        }
    }

    /// stdin closes, as when the SSH link drops; the relay's exit status.
    fn drop_link(mut self) -> std::process::ExitStatus {
        self.stdin = None;
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < deadline, "the relay outlived its stdin");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The first relay starts the desktop; once its stdin ends it exits and
/// the desktop keeps the shell; the next relay attaches to that shell.
#[test]
fn the_desktop_a_relay_started_outlives_it_and_the_next_relay_attaches() {
    let machine = Machine::new("outlives");
    assert!(!machine.socket().exists());
    let mut first = Viewer::start(&machine, &["relay"]);
    first.until_shown("relay-ready");
    first.type_line("X=persisted42; echo first-$((6*7))");
    first.until_shown("first-42");
    let pid = machine.server_pid().expect("the relay started a desktop");
    let status = first.drop_link();
    assert!(status.success(), "{status}");
    assert_eq!(machine.server_pid(), Some(pid), "the desktop still runs");
    let mut second = Viewer::start(&machine, &["relay", "-s", "local"]);
    second.until_shown("first-42");
    second.type_line("echo got=$X");
    second.until_shown("got=persisted42");
    assert_eq!(machine.server_pid(), Some(pid), "the same desktop, not a new one");
    assert!(second.drop_link().success());
}

/// A desktop that names another version: the relay exits with 98 and
/// says which, and `--other-version attach` relays to it as it is.
#[test]
fn a_desktop_of_another_version_is_attached_only_when_the_client_says_so() {
    let machine = Machine::new("other");
    let dir = machine.socket().parent().unwrap().to_owned();
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let listener = UnixListener::bind(machine.socket()).unwrap();
    // This test process stands in for a desktop of zydra 0.0.1.
    std::fs::write(machine.socket().with_extension("info"), format!("{} 0.0.1 1\n", std::process::id())).unwrap();
    let refused = machine.command(&["relay"]).stdin(Stdio::null()).output().unwrap();
    assert_eq!(refused.status.code(), Some(98));
    assert_eq!(String::from_utf8_lossy(&refused.stderr).trim_end(), "zydra relay: the desktop here runs zydra 0.0.1");
    let mut relay = machine.command(&["relay", "--other-version", "attach"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let (mut desktop, _) = listener.accept().unwrap();
    relay.stdin.as_mut().unwrap().write_all(b"up").unwrap();
    let mut got = [0; 2];
    desktop.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"up");
    desktop.write_all(b"down").unwrap();
    drop(desktop);
    let mut down = Vec::new();
    relay.stdout.take().unwrap().read_to_end(&mut down).unwrap();
    assert_eq!(down, b"down");
    assert!(relay.wait().unwrap().success(), "the desktop ended the connection: the relay ends");
}
