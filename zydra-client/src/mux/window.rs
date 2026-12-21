// SPDX-License-Identifier: AGPL-3.0-only
//! One window: its PTY, child, reader thread, emulator, title, size and
//! restart, the OSC 7, 9, 99, 777 and 133 it printed, its Kitty pictures
//! (`graphics`, shown by `overlay`), and what the client holds of its pane
//! (the rows sent, the revision, the history count), so a flush sends a
//! scroll, then only the lines the emulator marked damaged that differ
//! from what was sent.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Instant;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use zydra_proto::common::GridSize;
use zydra_proto::control::TerminalColors;
use zydra_proto::pane::{Cursor, HistoryPage, Mark, MarkKind, Modes, Pane, PaneDelta, PaneOp, PaneSnapshot};
use zydra_proto::{ClipboardTarget, Row};

use super::embed::{self, Embed};
use super::emu::{Emu, Links, MAX_LINKS, Scrolled, Setup};
use super::graphics::{At, Graphics};
use super::ended::{self, Status};
use super::osc::{Osc, Piece, Scanner};
use super::overlay::{self, Group, Overlays};
use super::server::Event;

/// OSC 133 marks a window keeps, the newest (as the guest and the mirror).
const MAX_MARKS: usize = 256;

/// What the terminal the desktop runs in tells its own programs: a pane
/// gets none of it (its own `TERM` and `TERM_PROGRAM` instead).
const OUTER_TERMINAL_ENV: [&str; 22] = [
    "KITTY_WINDOW_ID",
    "KITTY_LISTEN_ON",
    "KITTY_PID",
    "KITTY_PUBLIC_KEY",
    "KITTY_INSTALLATION_DIR",
    "TMUX",
    "TMUX_PANE",
    "STY",
    "ZELLIJ",
    "ZELLIJ_SESSION_NAME",
    "HERDR_PANE_ID",
    "WEZTERM_PANE",
    "WEZTERM_UNIX_SOCKET",
    "WEZTERM_EXECUTABLE",
    "GHOSTTY_RESOURCES_DIR",
    "ITERM_SESSION_ID",
    "TERM_SESSION_ID",
    "TERM_PROGRAM_VERSION",
    "WT_SESSION",
    "VTE_VERSION",
    "KONSOLE_DBUS_WINDOW",
    "ALACRITTY_WINDOW_ID",
];

/// What a hosted pixel app (terminal-browser, tode) does without: any
/// display, so its Chromium runs headless.
const HOSTED_UNSET: [&str; 3] = ["DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET"];

/// What a window runs and where.
#[derive(Clone, Debug, Default)]
pub struct Launch {
    /// None: the user's shell (`ZYDRA_LOCAL_SHELL`, else `$SHELL`, else
    /// the system's default).
    pub program: Option<OsString>,
    pub args: Vec<OsString>,
    pub cwd: Option<PathBuf>,
    /// The window's name until its program sets a title, when it is not
    /// the program's (a launcher command runs through the shell).
    pub name: Option<String>,
    /// Its program is a pixel app (terminal-browser, tode): the window
    /// hosts it (`embed`), and shows its pixels while it runs.
    pub embed: bool,
    /// The window only shows this text (a GUI app that could not start:
    /// its output and how it ended) and stays when its no-op program ends.
    pub note: Option<String>,
    /// Alt+Shift+R opens this GUI app again instead of rerunning the
    /// window's program (a note's).
    pub relaunch: Option<(String, String)>,
    /// The command line as the launcher ran it (`htop`, `terminal-browser
    /// URL`): what a restart runs again (`persist::Kind::Command`).
    pub line: Option<String>,
}

impl Launch {
    /// The user's shell in `cwd`.
    pub fn shell(cwd: Option<PathBuf>) -> Self {
        Self { program: None, args: Vec::new(), cwd, name: None, embed: false, note: None, relaunch: None, line: None }
    }

    /// A window that shows `text` and stays (`note`), named `name`; Alt+Shift+R
    /// opens `relaunch` (the GUI app's name and command) again.
    pub fn note(name: String, text: String, relaunch: Option<(String, String)>) -> Self {
        Self { program: Some("/bin/sh".into()), args: vec!["-c".into(), ":".into()], cwd: None, name: Some(name), embed: false, note: Some(text), relaunch, line: None }
    }

    /// A command the launcher ran, not the user's own shell: ending at
    /// once holds its window (`ended::holds`).
    pub fn launched(&self) -> bool {
        self.program.is_some() && self.note.is_none()
    }

    fn command(&self) -> CommandBuilder {
        let program = self.program.clone().or_else(|| std::env::var_os("ZYDRA_LOCAL_SHELL")).or_else(|| std::env::var_os("SHELL"));
        let mut command = match program {
            Some(program) => {
                let mut command = CommandBuilder::new(program);
                command.args(&self.args);
                command
            }
            None => CommandBuilder::new_default_prog(),
        };
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        command.env("TERM_PROGRAM", "zydra");
        command.env("ZYDRA_LOCAL", "1");
        // A pane is a terminal of its own, not the one the desktop runs in:
        // programs that drive their terminal (tode's and terminal-browser's
        // splits, Kitty kittens) would split or script the outer Kitty,
        // and with TMUX set terminal-browser ignores the desktop's socket.
        for name in OUTER_TERMINAL_ENV {
            command.env_remove(name);
        }
        // terminal-browser and tode open panes here (`termapi`).
        if let Some(path) = super::termapi::path() {
            command.env("TERMINAL_BROWSER_TERMINAL_SOCKET", path);
        }
        // tode on NixOS: nixpkgs' code-server in place of the one it fetches.
        if let Some(code_server) = super::ui::tode_code_server() {
            command.env("TODE_CODE_SERVER", code_server);
        }
        // terminal-browser and tode typed here run through `zydra
        // compat-run` on NixOS (`compat`): scripts first on PATH.
        if let Some(shims) = super::compat::shim_dir() {
            let rest = std::env::var_os("PATH").unwrap_or_default();
            let mut path = shims.into_os_string();
            if !rest.is_empty() {
                path.push(":");
                path.push(rest);
            }
            command.env("PATH", path);
        }
        // With nix-ld, the libraries `compat` kept fill the gaps in the
        // user's nix-ld list: terminal-browser typed here loads even when an
        // rc file puts `~/.local/bin` before the scripts above.
        if let Some(path) = super::compat::pane_library_path() {
            command.env("NIX_LD_LIBRARY_PATH", path);
        }
        // GUI programs started here open as tiles (`capture`): the
        // desktop's private display while GUI apps in tiles are on.
        if !self.embed {
            for (name, value) in super::capture::pane_env() {
                match value {
                    Some(value) => command.env(name, value),
                    None => command.env_remove(name),
                }
            }
        } else {
            // A hosted pixel app draws offscreen and needs no display: with
            // none, terminal-browser runs its Chromium headless (as over
            // SSH). With the session's, Chromium's auto platform went for
            // Wayland and exited where that session's socket was gone (a
            // desktop that outlived it, `XDG_SESSION_TYPE` with no socket).
            for name in HOSTED_UNSET {
                command.env_remove(name);
            }
        }
        if let Some(dir) = self.cwd.clone().or_else(|| std::env::current_dir().ok()) {
            command.cwd(dir);
        }
        command
    }

    /// The program's name, the window's title until it sets one.
    fn name(&self) -> String {
        if let Some(name) = &self.name {
            return name.clone();
        }
        let program = self.program.clone().or_else(|| std::env::var_os("ZYDRA_LOCAL_SHELL")).or_else(|| std::env::var_os("SHELL"));
        program
            .map(PathBuf::from)
            .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "shell".into())
    }
}

/// What one chunk of output changed besides the screen.
#[derive(Default)]
pub struct Fed {
    pub title: bool,
    /// OSC 52 stores, oldest first.
    pub clipboard: Vec<(ClipboardTarget, String)>,
    /// OSC 9, 99 and 777: title and body, cut to the proto's limits.
    pub notifications: Vec<(String, String)>,
    /// OSC 7 changed the working directory.
    pub cwd: bool,
}

pub struct Window {
    pub handle: u32,
    /// Bumped by a restart, so the old PTY's reader cannot close the new one.
    pub generation: u32,
    launch: Launch,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    emu: Emu,
    scanner: Scanner,
    /// What the program set (OSC 0 and 2); empty when it set none.
    pub title: String,
    /// The program's name.
    pub program: String,
    pub accent: u8,
    pub size: GridSize,
    /// The shell's working directory (OSC 7).
    pub cwd: Option<String>,
    /// OSC 133 marks, oldest first.
    marks: Vec<Mark>,
    /// OSC 8 hyperlinks the rows refer to.
    links: Links,
    revision: u64,
    sent: Vec<Row>,
    cursor: Cursor,
    modes: Modes,
    /// The history count the client holds.
    history_sent: u32,
    /// Marks the client holds: the first `marks_sent` of `marks`.
    marks_sent: usize,
    cwd_sent: Option<String>,
    /// The client holds nothing current of this pane: the next update is
    /// a snapshot.
    fresh: bool,
    /// The pixel app this window hosts (`Launch::embed`).
    pub embed: Option<Embed>,
    /// The PTY's terminal device (`/dev/pts/N`), for the terminal API.
    pub tty: Option<PathBuf>,
    /// A cell's size in pixels.
    cell: (u16, u16),
    /// The Kitty pictures the program sent.
    pub graphics: Graphics,
    /// Bumped whenever the pictures changed.
    graphics_generation: u64,
    /// The pictures as pixel windows over the pane, from the first one.
    pub overlays: Option<Overlays>,
    /// The program asked for SGR pixel mouse reports (DEC 1016).
    pixel_mouse: bool,
    /// How its program is ending, or ended (`ended`).
    pub end: End,
    /// Bumped by each chunk of output: the kept text is taken again only
    /// after it moved (`kept_text`).
    pub output: u64,
}

/// A window's program as it ends: the PTY's end of output and the exit
/// status come apart, and a program that ended at once holds its window
/// (`ended::holds`).
pub struct End {
    pub started: Instant,
    /// The PTY reached its end of output.
    pub eof: bool,
    pub status: Option<Status>,
    /// The desktop or the user ended it (Alt+W, Alt+Shift+Q, quit).
    pub closing: std::cell::Cell<bool>,
    /// The window stays open with its output and the notice.
    pub held: bool,
    /// The output's last bytes, for the log and the hints.
    pub tail: Vec<u8>,
}

impl End {
    fn new() -> Self {
        Self { started: Instant::now(), eof: false, status: None, closing: std::cell::Cell::new(false), held: false, tail: Vec::new() }
    }
}

struct Spawned {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn Child + Send + Sync>,
    embed: Option<Embed>,
    tty: Option<PathBuf>,
}

/// The PTY's size, its pixels too (programs that draw pictures read them).
fn pty_size(size: GridSize, cell: (u16, u16)) -> PtySize {
    PtySize { rows: size.rows, cols: size.cols, pixel_width: size.cols.saturating_mul(cell.0), pixel_height: size.rows.saturating_mul(cell.1) }
}

fn spawn(handle: u32, generation: u32, size: GridSize, cell: (u16, u16), launch: &Launch, events: &Sender<Event>) -> io::Result<Spawned> {
    let pty = native_pty_system().openpty(pty_size(size, cell)).map_err(io::Error::other)?;
    let mut command = launch.command();
    let tty = pty.master.tty_name();
    // A pixel app joins the window's own socket and draws through it.
    let embed = if launch.embed {
        let embed = Embed::listen(embed::socket_path(handle, generation), handle, events)?;
        command.env("PIXEL_EMBED", &embed.path);
        if let Some(tty) = pty.master.tty_name() {
            command.env("PIXEL_TTY", tty);
        }
        Some(embed)
    } else {
        None
    };
    let child = pty.slave.spawn_command(command).map_err(io::Error::other)?;
    drop(pty.slave);
    let mut reader = pty.master.try_clone_reader().map_err(io::Error::other)?;
    let writer = pty.master.take_writer().map_err(io::Error::other)?;
    let output = events.clone();
    thread::spawn(move || {
        let mut buffer = vec![0; 64 << 10];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if output.send(Event::Output(handle, generation, buffer[..read].to_vec())).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = output.send(Event::Exited(handle, generation));
    });
    // The window closes when its program exits, even while a background
    // job it left keeps the PTY open (as a terminal emulator closes).
    if let Some(pid) = child.process_id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        let exited = events.clone();
        thread::spawn(move || {
            let mut status = 0;
            // SAFETY: waits for this window's own child; the status is a
            // valid out pointer.
            while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {}
            let _ = exited.send(Event::Status(handle, generation, ended::Status::of_wait(status)));
        });
    }
    Ok(Spawned { master: pty.master, writer, child, embed, tty })
}

impl Window {
    pub fn open(handle: u32, size: GridSize, cell: (u16, u16), launch: Launch, accent: u8, setup: Setup, events: &Sender<Event>) -> io::Result<Self> {
        let Spawned { master, writer, child, embed, tty } = spawn(handle, 0, size, cell, &launch, events)?;
        let program = launch.name();
        let mut emu = Emu::new(size.cols, size.rows, setup);
        emu.set_cell(cell);
        if let Some(note) = &launch.note {
            emu.feed(note.replace('\n', "\r\n").as_bytes());
        }
        Ok(Self {
            handle,
            generation: 0,
            launch,
            master,
            writer,
            child,
            emu,
            scanner: Scanner::default(),
            title: String::new(),
            program,
            accent,
            size,
            cwd: None,
            marks: Vec::new(),
            links: Links::default(),
            revision: 0,
            sent: Vec::new(),
            cursor: Cursor::default(),
            modes: Modes::default(),
            history_sent: 0,
            marks_sent: 0,
            cwd_sent: None,
            fresh: true,
            embed,
            tty,
            cell,
            graphics: Graphics::default(),
            graphics_generation: 0,
            overlays: None,
            pixel_mouse: false,
            end: End::new(),
            output: 0,
        })
    }

    pub fn launch(&self) -> &Launch {
        &self.launch
    }

    /// Whether the window stays now that its program ended: a note always,
    /// a launched program that ended at once or crashed (`ended::holds`).
    pub fn holds(&self) -> bool {
        let Some(status) = self.end.status else { return false };
        self.launch.note.is_some() || ended::holds(self.launch.launched(), status, self.end.started.elapsed(), self.end.closing.get())
    }

    /// Keeps the window open after its program ended: the notice under its
    /// output (a note has its own), and the log line with the output's end.
    pub fn hold(&mut self) {
        self.end.held = true;
        let Some(status) = self.end.status else { return };
        if self.launch.note.is_some() {
            return;
        }
        let ran = self.end.started.elapsed();
        let output = ended::plain(&self.end.tail);
        let program = self.program.clone();
        let hint = ended::hint(&program, status, &output);
        let command = self.launch.args.last().map_or_else(|| program.clone(), |line| line.to_string_lossy().trim_start_matches("exec ").to_owned());
        eprintln!("{}", ended::log_line(&format!("window {}", self.handle), &command, status, ran, &output));
        if let Some(hint) = &hint {
            eprintln!("zydra --local-server: window {}: {hint}", self.handle);
        }
        self.emu.feed(ended::notice(&program, status, ran, hint.as_deref()).as_bytes());
    }

    /// Alt+Shift+R: the same command again in a new PTY of the same size.
    pub fn restart(&mut self, events: &Sender<Event>) -> io::Result<()> {
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.generation += 1;
        self.end = End::new();
        let Spawned { master, writer, child, embed, tty } = spawn(self.handle, self.generation, self.size, self.cell, &self.launch, events)?;
        (self.master, self.writer, self.child, self.embed, self.tty) = (master, writer, child, embed, tty);
        // Stable indices go on past everything the old screen had.
        let top = self.emu.top() + u64::from(self.emu.history()) + u64::from(self.size.rows) + 1;
        self.emu = Emu::new(self.size.cols, self.size.rows, self.emu.setup());
        self.emu.set_cell(self.cell);
        self.emu.start_at(top);
        self.scanner = Scanner::default();
        self.graphics = Graphics::default();
        self.graphics_generation += 1;
        self.pixel_mouse = false;
        self.marks.clear();
        self.links.clear();
        self.title.clear();
        self.fresh = true;
        Ok(())
    }

    /// The title the bars show: the program's own, else its name.
    pub fn shown_title(&self) -> &str {
        let title = self.title.trim();
        if title.is_empty() { &self.program } else { title }
    }

    pub fn resize(&mut self, size: GridSize, cell: (u16, u16)) {
        if (size == self.size && cell == self.cell) || size.cols == 0 || size.rows == 0 {
            return;
        }
        let _ = self.master.resize(pty_size(size, cell));
        self.cell = cell;
        self.emu.set_cell(cell);
        if size != self.size {
            self.size = size;
            self.emu.resize(size.cols, size.rows);
            self.fresh = true;
        }
    }

    /// Takes the program's output: the screen, answers to its queries
    /// (written back at once), its title, clipboard stores, working
    /// directory, notifications and prompt marks.
    pub fn feed(&mut self, bytes: &[u8]) -> Fed {
        ended::keep(&mut self.end.tail, bytes);
        self.output += 1;
        let mut fed = Fed::default();
        let Self { scanner, emu, marks, cwd, graphics, cell, pixel_mouse, .. } = self;
        scanner.scan(bytes, |piece| match piece {
            Piece::Bytes(bytes) => {
                let (alternate, jumps) = (emu.alternate(), emu.jumps());
                emu.feed(bytes);
                // Kitty clears the alternate screen's pictures as the
                // program enters or leaves it, and the main screen's with
                // its history (`clear`): those lines are gone.
                if alternate != emu.alternate() {
                    graphics.alternate_left();
                } else if jumps != emu.jumps() && !alternate {
                    graphics.lines_lost();
                }
            }
            Piece::Erased => graphics.erased(emu.alternate()),
            Piece::PixelMouse(on) => *pixel_mouse = on,
            Piece::Graphics(command) => {
                let cursor = emu.cursor();
                let size = emu.size();
                let at = At { col: cursor.col, row: cursor.row, top: emu.top(), alternate: emu.alternate(), cols: size.0, rows: size.1, cell: *cell };
                let applied = graphics.apply(&command, at);
                // In order with the emulator's own answers (a probe waits
                // for the picture's answer before the DA1 after it).
                emu.push_reply(&applied.reply);
                if !applied.cursor.is_empty() {
                    emu.feed(&applied.cursor);
                }
            }
            Piece::Osc(Osc::Cwd(path)) => {
                fed.cwd |= cwd.as_deref() != Some(path.as_str());
                *cwd = Some(path);
            }
            Piece::Osc(Osc::Notify { title, body }) => fed.notifications.push((title, body)),
            Piece::Osc(osc) => {
                // The mark lands on the cursor's row as it is right now.
                let row = emu.top() + u64::from(emu.cursor().row);
                let kind = match osc {
                    Osc::Prompt => MarkKind::Prompt,
                    Osc::Command(command) => MarkKind::Command { command },
                    Osc::Finished(exit_code) => MarkKind::Finished { exit_code },
                    Osc::Cwd(_) | Osc::Notify { .. } => return,
                };
                marks.push(Mark { row, kind });
            }
        });
        self.trim_marks();
        let mut replies = self.emu.take_replies();
        // DECRQM for pixel mouse reports: alacritty does not know the mode.
        const UNKNOWN: &[u8] = b"\x1b[?1016;0$y";
        if let Some(at) = replies.windows(UNKNOWN.len()).position(|window| window == UNKNOWN) {
            replies[at + UNKNOWN.len() - 3] = if self.pixel_mouse { b'1' } else { b'2' };
        }
        if !replies.is_empty() {
            self.write(&replies);
        }
        fed.clipboard = self.emu.take_clipboard();
        if let Some(title) = self.emu.take_title() {
            // A program's title is untrusted text: no controls, bounded.
            let title = super::osc::clean(&title, super::osc::MAX_TITLE);
            fed.title = title != self.title;
            self.title = title;
        }
        fed
    }

    /// Drops marks on rows the history no longer holds, then the oldest
    /// past [`MAX_MARKS`].
    fn trim_marks(&mut self) {
        let first = self.emu.top().saturating_sub(u64::from(self.emu.history()));
        let gone = self.marks.iter().take_while(|mark| mark.row < first).count();
        let extra = (self.marks.len() - gone).saturating_sub(MAX_MARKS);
        let drop = gone + extra;
        if drop > 0 {
            self.marks.drain(..drop);
            self.marks_sent = self.marks_sent.saturating_sub(drop);
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        let _ = self.writer.write_all(bytes);
        let _ = self.writer.flush();
    }

    /// Hands the overlay worker the pictures on the screen when what shows
    /// changed since the last job: the pictures, the scroll, the size or
    /// the placeholders. A new overlay takes its handle from `next`.
    pub fn refresh_overlays(&mut self, events: &Sender<Event>, next: &mut u32, raw: bool) {
        if self.graphics.take_changed() {
            self.graphics_generation += 1;
        }
        if self.graphics.is_empty() && self.overlays.as_ref().is_none_or(|overlays| overlays.shown.is_empty() && overlays.drawn_state.is_none()) {
            return;
        }
        let placeholders = if self.graphics.has_virtual() { self.emu.placeholders() } else { Vec::new() };
        let alternate = self.emu.alternate();
        let state = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            (self.graphics_generation, self.emu.top(), alternate, self.size.cols, self.size.rows, self.cell).hash(&mut hasher);
            for cell in &placeholders {
                (cell.row, cell.col, cell.image, cell.placement, cell.image_row, cell.image_col).hash(&mut hasher);
            }
            hasher.finish()
        };
        let handle = self.handle;
        let overlays = self.overlays.get_or_insert_with(|| Overlays::new(handle, events, raw));
        if overlays.drawn_state == Some(state) {
            return;
        }
        overlays.drawn_state = Some(state);
        let cursor = self.emu.cursor();
        let at = At { col: cursor.col, row: cursor.row, top: self.emu.top(), alternate, cols: self.size.cols, rows: self.size.rows, cell: self.cell };
        let layers = self.graphics.layers(at, &placeholders);
        let mut taken = Vec::new();
        let groups = overlay::groups(layers, self.cell, (self.size.cols, self.size.rows))
            .into_iter()
            .map(|(rect, layers)| {
                let handle = overlays.match_handle(rect, &taken).unwrap_or_else(|| {
                    *next = next.wrapping_add(1);
                    *next
                });
                taken.push(handle);
                Group { handle, rect, layers }
            })
            .collect();
        overlays.draw(groups, self.cell, self.emu.colors().background);
    }

    /// The modes zydra-term-input encodes the program's input by: the
    /// emulator's, and pixel mouse reports, which it does not keep.
    pub fn input_modes(&self) -> zydra_term_input::Modes {
        zydra_term_input::Modes { pixels: self.pixel_mouse, ..self.emu.input_modes() }
    }

    /// Where a pointer report at pane cell `cell` points, in the pane's
    /// pixels: `surface` is the pixel in the picture over it (an overlay,
    /// as the client reports a pixel window's), else the cell's centre.
    pub fn pane_pixel(&self, cell: (u32, u32), surface: Option<(u32, u32)>) -> (u32, u32) {
        let (cw, ch) = (u32::from(self.cell.0.max(1)), u32::from(self.cell.1.max(1)));
        let over = self.overlays.as_ref().and_then(|overlays| {
            overlays.shown.iter().find(|shown| {
                let (left, top, width, height) = shown.rect;
                (u32::from(left)..u32::from(left) + u32::from(width)).contains(&cell.0) && (u32::from(top)..u32::from(top) + u32::from(height)).contains(&cell.1)
            })
        });
        match (over, surface) {
            (Some(shown), Some((x, y))) => (u32::from(shown.rect.0) * cw + x, u32::from(shown.rect.1) * ch + y),
            _ => (cell.0 * cw + cw / 2, cell.1 * ch + ch / 2),
        }
    }

    pub fn emu(&self) -> &Emu {
        &self.emu
    }

    /// The process group in the PTY's foreground.
    pub fn foreground(&self) -> Option<u32> {
        self.master.process_group_leader().and_then(|pid| u32::try_from(pid).ok())
    }

    /// The folder the window's program is in: the one it reported (OSC 7),
    /// else its foreground process's, for a shell that reports none (bash
    /// as installed).
    pub fn folder(&self) -> Option<String> {
        self.cwd.clone().or_else(|| super::process::cwd(self.foreground()?)?.to_str().map(str::to_owned))
    }

    /// The known coding agent in the window's foreground, to reopen after
    /// a restart.
    pub fn agent(&self) -> Option<String> {
        let leader = u32::try_from(self.master.process_group_leader()?).ok()?;
        super::persist::foreground_agent(leader).map(str::to_owned)
    }

    /// Whether terminal-browser runs in the window's foreground (typed in
    /// its shell): a restart reopens it at its page.
    pub fn runs_browser(&self) -> bool {
        self.master.process_group_leader().and_then(|pid| u32::try_from(pid).ok()).is_some_and(super::persist::foreground_browser)
    }

    /// The terminal's text to keep over a restart (`persist::TEXT_LINES`);
    /// None while a full-screen program shows.
    pub fn kept_text(&self) -> Option<String> {
        self.emu.text_tail(super::persist::TEXT_LINES, super::persist::TEXT_BYTES)
    }

    /// A restored window's kept text above its new program, then a dim
    /// rule. Only printable text and line breaks reach the emulator.
    pub fn show_kept_text(&mut self, text: &str) {
        let clean: String = text.chars().filter(|char| *char == '\n' || !char.is_control()).collect();
        if clean.is_empty() {
            return;
        }
        let mut bytes = clean.replace('\n', "\r\n").into_bytes();
        bytes.extend_from_slice("\r\n\x1b[2m── before the restart ──\x1b[0m\r\n".as_bytes());
        self.emu.feed(&bytes);
    }

    /// Sends the program `signal` (SIGHUP to close it, SIGKILL to end it).
    pub fn signal(&self, signal: i32) {
        self.end.closing.set(true);
        if let Some(pid) = self.child.process_id().and_then(|pid| i32::try_from(pid).ok()) {
            // SAFETY: kill has no memory preconditions.
            unsafe {
                libc::kill(pid, signal);
            }
        }
    }

    /// Ends and reaps the child once its window closes. One the waiter
    /// thread already reaped (`try_wait` fails) is not signalled: its pid
    /// may belong to another process by now.
    pub fn reap(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// The client must get a snapshot next (a new client, a resync, the
    /// window coming on screen).
    pub fn invalidate(&mut self) {
        self.fresh = true;
    }

    /// The desktop's colours changed: the screen goes again in them.
    pub fn set_colors(&mut self, colors: TerminalColors) {
        if colors != self.emu.colors() {
            self.emu.set_colors(colors);
            self.invalidate();
        }
    }

    /// The answer to a history request: up to `count` rows from `start`,
    /// from the oldest row still held. Links those rows bring that the
    /// client lacks come first, in a delta.
    pub fn history_page(&mut self, start: u64, count: u16) -> Vec<Pane> {
        let first_existing = self.emu.top().saturating_sub(u64::from(self.emu.history()));
        let start = start.max(first_existing);
        let end = start.saturating_add(u64::from(count)).min(self.emu.top());
        let rows = (start..end).filter_map(|index| self.emu.history_row(index, &mut self.links)).collect();
        let mut panes = Vec::new();
        let links = self.links.take_new();
        if !links.is_empty() {
            self.revision += 1;
            let ops = links.into_iter().map(PaneOp::Link).collect();
            panes.push(Pane::Delta(PaneDelta { pane: self.handle, revision: self.revision, ops }));
        }
        panes.push(Pane::History(HistoryPage { pane: self.handle, revision: self.revision, start, first_existing, rows }));
        panes
    }

    fn snapshot(&mut self) -> Pane {
        self.fresh = false;
        let _ = self.emu.take_scroll();
        self.emu.clear_damage();
        self.revision += 1;
        if self.links.len() > MAX_LINKS {
            self.links.clear();
        }
        self.sent = self.emu.rows(&mut self.links);
        self.cursor = self.emu.cursor();
        self.modes = self.emu.modes();
        self.history_sent = self.emu.history();
        self.marks_sent = self.marks.len();
        self.cwd_sent = self.cwd.clone();
        Pane::Snapshot(PaneSnapshot {
            pane: self.handle,
            revision: self.revision,
            size: self.size,
            top: self.emu.top(),
            history: self.history_sent,
            rows: self.sent.clone(),
            cursor: self.cursor,
            selection: None,
            links: self.links.all(),
            marks: self.marks.clone(),
            modes: self.modes,
            cwd: self.cwd.clone(),
        })
    }

    /// What the client lacks of this pane: a snapshot when it holds nothing
    /// current, else a delta: the scroll, the damaged lines that changed,
    /// the cursor, the modes, new marks and the working directory. None
    /// when nothing changed.
    pub fn update(&mut self) -> Option<Pane> {
        if self.fresh || self.links.len() > MAX_LINKS {
            return Some(self.snapshot());
        }
        let mut ops = Vec::new();
        let lines = self.emu.screen_lines().min(self.sent.len());
        match self.emu.take_scroll() {
            Scrolled::Jump => return Some(self.snapshot()),
            Scrolled::Lines(0) => {}
            Scrolled::Lines(scrolled) => {
                let Ok(count) = i16::try_from(scrolled) else { return Some(self.snapshot()) };
                let top = self.emu.top() - scrolled;
                let moved = (scrolled as usize).min(lines);
                // The rows leaving the client's screen become its history
                // rows: first make them what the history holds, since a
                // line printed and scrolled away in one burst was never sent.
                let leaving: Vec<Row> = (0..moved).map(|offset| self.emu.history_row(top + offset as u64, &mut self.links).unwrap_or_default()).collect();
                if leaving[..] != self.sent[..moved] {
                    ops.push(PaneOp::Rows { first: 0, rows: leaving });
                }
                ops.push(PaneOp::Scroll { top: 0, bottom: lines as u16, lines: count, history: true });
                self.sent.drain(..moved);
                self.sent.resize(lines, Row::default());
                let expected = self.history_sent.saturating_add(scrolled as u32);
                self.history_sent = self.emu.history();
                if expected != self.history_sent {
                    ops.push(PaneOp::History(self.history_sent));
                }
            }
        }
        // Runs of changed lines, each sent as one `Rows`.
        let mut start = None;
        for line in 0..lines {
            let changed = self.emu.damaged(line) && {
                let row = self.emu.row(line, &mut self.links);
                let changed = row != self.sent[line];
                if changed {
                    self.sent[line] = row;
                }
                changed
            };
            match (changed, start) {
                (true, None) => start = Some(line),
                (false, Some(first)) => {
                    ops.push(PaneOp::Rows { first: first as u16, rows: self.sent[first..line].to_vec() });
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(first) = start {
            ops.push(PaneOp::Rows { first: first as u16, rows: self.sent[first..lines].to_vec() });
        }
        self.emu.clear_damage();
        let cursor = self.emu.cursor();
        if cursor != self.cursor {
            self.cursor = cursor;
            ops.push(PaneOp::Cursor(cursor));
        }
        let modes = self.emu.modes();
        if modes != self.modes {
            self.modes = modes;
            ops.push(PaneOp::Modes(modes));
        }
        for mark in &self.marks[self.marks_sent..] {
            ops.push(PaneOp::Mark(mark.clone()));
        }
        self.marks_sent = self.marks.len();
        if self.cwd != self.cwd_sent {
            self.cwd_sent = self.cwd.clone();
            ops.push(PaneOp::Cwd(self.cwd.clone()));
        }
        // The links the new rows refer to go before them.
        let links = self.links.take_new();
        if !links.is_empty() {
            ops.splice(0..0, links.into_iter().map(PaneOp::Link));
        }
        if ops.is_empty() {
            return None;
        }
        self.revision += 1;
        Some(Pane::Delta(PaneDelta { pane: self.handle, revision: self.revision, ops }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hosted_pixel_app_gets_no_display_so_its_chromium_runs_headless() {
        let hosted = Launch { program: Some("terminal-browser".into()), args: vec!["open".into()], embed: true, ..Launch::default() };
        let command = hosted.command();
        for name in HOSTED_UNSET {
            assert_eq!(command.get_env(name), None, "{name}");
        }
        assert_eq!(command.get_env("TERM").and_then(|term| term.to_str()), Some("xterm-256color"));
    }
}
