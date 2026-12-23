// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra` in a pseudo-terminal, its output parsed by `vt100`, for the
//! tests that check what the client draws. It answers the client's
//! terminal probe as a plain xterm does with nothing else on: DA1 alone
//! ([`DA1_REPLY`]), so the probe ends at once and the client draws the
//! text tier with 256 colours.
#![allow(dead_code)]

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

use super::fake_server::{FakeServer, key, write_key};

/// Bounds a failure, never a measurement.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// The DA1 query, and a VT220's answer with ANSI colour (xterm's).
const DA1_QUERY: &[u8] = b"\x1b[c";
pub const DA1_REPLY: &[u8] = b"\x1b[?62;22c";

/// A program in a pseudo-terminal.
pub struct Pty {
    child: Box<dyn Child + Send + Sync>,
    /// Shared with the reader, which answers DA1.
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    master: Box<dyn MasterPty + Send>,
    parser: Arc<Mutex<vt100::Parser>>,
    /// Every byte the program wrote, for failure messages and checks on
    /// the raw stream.
    raw: Arc<Mutex<Vec<u8>>>,
    /// The thread that reads the terminal; it ends at the end of the
    /// program's output.
    reader: std::thread::JoinHandle<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Pty {
    /// Runs `program` with `args` in a `cols` by `rows` terminal, with an
    /// environment of `PATH`, `TERM=xterm-256color`, `HOME=home`, no update
    /// check (`ZYDRA_NO_UPDATE_CHECK=1`) and `env`, which may override them.
    pub fn spawn(program: &Path, args: &[&OsStr], home: &Path, env: &[(&str, &OsStr)], cols: u16, rows: u16) -> Self {
        Self::spawn_answering(program, args, home, env, cols, rows, DA1_REPLY)
    }

    /// [`Pty::spawn`] answering each DA1 query with `da1_answer`: other
    /// replies a terminal sends before its DA1 (a terminal answers in
    /// order, so the probe's DA1 fence comes after them), then DA1 itself.
    pub fn spawn_answering(program: &Path, args: &[&OsStr], home: &Path, env: &[(&str, &OsStr)], cols: u16, rows: u16, da1_answer: &'static [u8]) -> Self {
        let pair = native_pty_system().openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).expect("open a pseudo-terminal");
        let mut command = CommandBuilder::new(program);
        command.args(args);
        command.env_clear();
        command.env("PATH", std::env::var_os("PATH").unwrap_or_default());
        command.env("TERM", "xterm-256color");
        command.env("HOME", home);
        command.env("ZYDRA_NO_UPDATE_CHECK", "1");
        // One shell at start, not ZPKM's chat, Calendar and Brain.
        command.env("ZYDRA_START", "shell");
        for (name, value) in env {
            command.env(name, value);
        }
        command.cwd(home);
        let child = pair.slave.spawn_command(command).expect("start the program");
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader().expect("the terminal's reader");
        let writer = Arc::new(Mutex::new(pair.master.take_writer().expect("the terminal's writer")));
        let parser = Arc::new(Mutex::new(vt100::Parser::new(rows, cols, 0)));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let (into_parser, into_raw, answer) = (parser.clone(), raw.clone(), writer.clone());
        let reader = std::thread::spawn(move || {
            let mut buffer = [0; 16 * 1024];
            // The last bytes of the previous read, so a query split
            // between two reads is still seen.
            let mut tail: Vec<u8> = Vec::new();
            while let Ok(read @ 1..) = reader.read(&mut buffer) {
                lock(&into_parser).process(&buffer[..read]);
                lock(&into_raw).extend_from_slice(&buffer[..read]);
                tail.extend_from_slice(&buffer[..read]);
                let queries = tail.windows(DA1_QUERY.len()).filter(|window| *window == DA1_QUERY).count();
                for _ in 0..queries {
                    let mut writer = lock(&answer);
                    let _ = writer.write_all(da1_answer).and_then(|()| writer.flush());
                }
                // Answered queries go; otherwise the bytes that may start one stay.
                let done = if queries > 0 { tail.len() } else { tail.len().saturating_sub(DA1_QUERY.len() - 1) };
                tail.drain(..done);
            }
        });
        Self { child, writer, master: pair.master, parser, raw, reader }
    }

    /// The screen's text, rows joined with line feeds.
    pub fn contents(&self) -> String {
        lock(&self.parser).screen().contents()
    }

    /// Reads the parsed screen.
    pub fn screen<R>(&self, read: impl FnOnce(&vt100::Screen) -> R) -> R {
        read(lock(&self.parser).screen())
    }

    pub fn raw(&self) -> Vec<u8> {
        lock(&self.raw).clone()
    }

    /// Waits until `done` holds of the screen, at most [`DEADLINE`]; panics
    /// naming `what` with the screen after that.
    pub fn until(&self, what: &str, done: impl Fn(&vt100::Screen) -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !self.screen(&done) {
            assert!(Instant::now() < deadline, "no {what} within {DEADLINE:?}; the screen:\n{}", self.contents());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// The program's process id.
    pub fn pid(&self) -> u32 {
        self.child.process_id().expect("a running program")
    }

    /// Types `bytes` as the terminal would send them.
    pub fn write(&mut self, bytes: &[u8]) {
        let mut writer = lock(&self.writer);
        writer.write_all(bytes).expect("write to the terminal");
        writer.flush().expect("flush the terminal");
    }

    /// Resizes the terminal (the program gets SIGWINCH) and the parsed
    /// screen.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.master.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 }).expect("resize the terminal");
        lock(&self.parser).screen_mut().set_size(rows, cols);
    }

    /// Whether the program ended.
    #[allow(dead_code)]
    pub fn ended(&mut self) -> bool {
        self.child.try_wait().expect("the program's status").is_some()
    }

    /// Waits for the program to end and returns its exit code, once the
    /// screen holds everything it wrote: the reader may still be parsing
    /// its last output (leaving the alternate screen) when it exits.
    pub fn wait(&mut self) -> u32 {
        let deadline = Instant::now() + DEADLINE;
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("the program's status") {
                break status;
            }
            assert!(Instant::now() < deadline, "the program did not end within {DEADLINE:?}; the screen:\n{}", self.contents());
            std::thread::sleep(Duration::from_millis(20));
        };
        while !self.reader.is_finished() {
            assert!(Instant::now() < deadline, "the program's output did not end within {DEADLINE:?}; the screen:\n{}", self.contents());
            std::thread::sleep(Duration::from_millis(5));
        }
        status.exit_code()
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// A private home holding a key made from a seed and the fake server's
/// host key, from which `zydra` runs against the fake server.
pub struct Home(pub std::path::PathBuf);

impl Home {
    pub fn new(name: &str, server: &FakeServer, seed: u8) -> Self {
        let home = std::env::temp_dir().join(format!("zydra-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        write_key(&home, "identity", &key(seed));
        std::fs::write(home.join("known_hosts"), server.known_hosts()).unwrap();
        Self(home)
    }

    /// `zydra` against `server` with this home's key, in a `cols` by
    /// `rows` pseudo-terminal.
    pub fn zydra(&self, server: &FakeServer, extra: &[&str], cols: u16, rows: u16) -> Pty {
        let port = server.port().to_string();
        let (identity, known_hosts, log) = (self.0.join("identity"), self.0.join("known_hosts"), self.0.join("zydra.log"));
        let mut args: Vec<&OsStr> = ["--host", "127.0.0.1", "--port", &port, "--fallback-port", &port].map(OsStr::new).into();
        args.extend([OsStr::new("--identity"), identity.as_os_str(), OsStr::new("--known-hosts"), known_hosts.as_os_str()]);
        args.extend([OsStr::new("--log"), log.as_os_str()]);
        args.extend(extra.iter().map(OsStr::new));
        Pty::spawn(Path::new(env!("CARGO_BIN_EXE_zydra")), &args, &self.0, &[], cols, rows)
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.0.join("zydra.log")).unwrap_or_default()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The recordings' shell screen ends with the sequence's last number and
/// the prompt under it: `60` alone in its cells (a frame's line may sit
/// beside it) with `$` right below.
pub fn shows_the_shell(screen: &vt100::Screen) -> bool {
    let (rows, cols) = screen.size();
    let text = |row: u16, col: u16| screen.cell(row, col).map(|cell| cell.contents().to_string()).unwrap_or_default();
    let blank = |row: u16, col: u16| text(row, col).chars().all(|char| char.is_whitespace() || ('\u{2500}'..='\u{257f}').contains(&char));
    (0..rows.saturating_sub(1)).any(|row| {
        (0..cols.saturating_sub(2)).any(|col| {
            text(row, col) == "6" && text(row, col + 1) == "0" && blank(row, col + 2) && (col == 0 || blank(row, col - 1)) && text(row + 1, col) == "$"
        })
    })
}
