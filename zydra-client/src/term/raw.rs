// SPDX-License-Identifier: AGPL-3.0-only
//! Raw mode, the alternate screen and the terminal modes the client sets,
//! with a restore that runs on every way out: drop, panic, a termination
//! signal (Unix) or console close (Windows). Also the stdin reader thread,
//! resize notifications and the terminal size.
//!
//! crossterm (without `events`) sets raw mode and reads the size on Unix.
//! On Windows the client sets the console modes itself: raw input with
//! `ENABLE_VIRTUAL_TERMINAL_INPUT`, so the same VT parser reads the same
//! bytes as on Unix, and VT output processing. It restores the modes it
//! found.

use std::io::{self, Write};
use std::sync::{Mutex, Once};

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use zydra_proto::Screen;
use zydra_proto::validate::{MAX_CELL_PX, MAX_COLS, MAX_ROWS};

use super::probe::Capabilities;

/// The Kitty keyboard flags the client pushes: disambiguate (1), event
/// types (2), alternate keys (4), all keys as escapes (8), associated text
/// (16).
pub const KITTY_FLAGS: u16 = 31;

const ALTERNATE_ENTER: &[u8] = b"\x1b[?1049h";
const ALTERNATE_LEAVE: &[u8] = b"\x1b[?1049l";
/// What the client's last restore also turns off, set by it or not: every
/// mouse mode (a terminal session's program may have set 1000 or 1002 and
/// ended without a reset), bracketed paste and focus reports. All of them
/// are off at a shell prompt.
const EXIT_OFF: &[u8] = b"\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\x1b[?2004l\x1b[?1004l";
/// The default background of the terminal's configuration (OSC 111).
const BACKGROUND_RESET: &[u8] = b"\x1b]111\x1b\\";

/// The default background as `colour` (OSC 11).
fn background(colour: [u8; 3]) -> Vec<u8> {
    let [r, g, b] = colour;
    format!("\x1b]11;rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\").into_bytes()
}

/// A default background the client set, and the one the probe found: the
/// colour to go back to. It need not be the configuration's (pywal,
/// `kitty @ set-colors`), so OSC 111 is only for a terminal that told none.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Background {
    set: [u8; 3],
    own: Option<[u8; 3]>,
}

impl Background {
    fn restore(&self) -> Vec<u8> {
        self.own.map_or_else(|| BACKGROUND_RESET.to_vec(), background)
    }
}
/// How long the app has to end by itself after a termination signal
/// before the signal thread restores the terminal and exits.
const SIGNAL_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// The terminal modes the client sets on the desktop screen, besides the
/// alternate screen.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modes {
    /// DEC 1003 any-motion tracking with DEC 1006 SGR reports.
    pub mouse: bool,
    /// DEC 1016 SGR pixel reports (with `mouse`).
    pub pixel_mouse: bool,
    /// DEC 2004.
    pub bracketed_paste: bool,
    /// DEC 1004 focus reports.
    pub focus: bool,
    /// Kitty keyboard flags pushed onto the alternate screen's stack.
    pub kitty_keyboard: Option<u16>,
    /// DEC 25 reset: the presenter shows the cursor where the focused pane
    /// has it (for IME placement) and hides it otherwise.
    pub hide_cursor: bool,
    /// DEC 2026: the presenter brackets frames; the restore ends one that a
    /// crash left open.
    pub sync_updates: bool,
    /// xterm DEC 1036 metaSendsEscape and DEC 1039 altSendsEscape, set
    /// only where the probe found them off, so Alt+x sends `ESC x`.
    pub meta_sends_escape: bool,
    pub alt_sends_escape: bool,
}

impl Modes {
    /// The modes for the desktop on a terminal with these capabilities.
    /// Pixel reports need the cell size to find the cell under the pointer.
    pub fn desktop(capabilities: &Capabilities) -> Self {
        Self {
            mouse: true,
            pixel_mouse: capabilities.pixel_mouse && capabilities.cell_pixels.is_some(),
            bracketed_paste: true,
            focus: true,
            kitty_keyboard: capabilities.kitty_keyboard.then_some(KITTY_FLAGS),
            hide_cursor: true,
            sync_updates: capabilities.sync_updates,
            meta_sends_escape: capabilities.meta_sends_escape_off,
            alt_sends_escape: capabilities.alt_sends_escape_off,
        }
    }

    /// The bytes that set these modes.
    pub fn enable_sequence(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        if self.hide_cursor {
            bytes.extend_from_slice(b"\x1b[?25l");
        }
        if self.mouse {
            bytes.extend_from_slice(b"\x1b[?1003h\x1b[?1006h");
            if self.pixel_mouse {
                bytes.extend_from_slice(b"\x1b[?1016h");
            }
        }
        if self.bracketed_paste {
            bytes.extend_from_slice(b"\x1b[?2004h");
        }
        if self.focus {
            bytes.extend_from_slice(b"\x1b[?1004h");
        }
        if self.meta_sends_escape {
            bytes.extend_from_slice(b"\x1b[?1036h");
        }
        if self.alt_sends_escape {
            bytes.extend_from_slice(b"\x1b[?1039h");
        }
        if let Some(flags) = self.kitty_keyboard {
            bytes.extend_from_slice(format!("\x1b[>{flags}u").as_bytes());
        }
        bytes
    }

    /// The bytes that undo every mode `enable_sequence` set, in reverse
    /// order, and reset the attributes and cursor the presenter may have
    /// changed.
    pub fn reset_sequence(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        if self.sync_updates {
            bytes.extend_from_slice(b"\x1b[?2026l");
        }
        if self.kitty_keyboard.is_some() {
            bytes.extend_from_slice(b"\x1b[<u");
        }
        if self.alt_sends_escape {
            bytes.extend_from_slice(b"\x1b[?1039l");
        }
        if self.meta_sends_escape {
            bytes.extend_from_slice(b"\x1b[?1036l");
        }
        if self.focus {
            bytes.extend_from_slice(b"\x1b[?1004l");
        }
        if self.bracketed_paste {
            bytes.extend_from_slice(b"\x1b[?2004l");
        }
        if self.mouse {
            if self.pixel_mouse {
                bytes.extend_from_slice(b"\x1b[?1016l");
            }
            bytes.extend_from_slice(b"\x1b[?1006l\x1b[?1003l");
        }
        bytes.extend_from_slice(b"\x1b[m\x1b[0 q\x1b[?25h");
        bytes
    }
}

/// What the restore undoes, shared with the panic hook and the signal
/// thread.
#[derive(Default)]
struct State {
    raw: bool,
    alternate: bool,
    modes: Option<Modes>,
    /// The default background the client set (OSC 11), until reset.
    background: Option<Background>,
    #[cfg(windows)]
    console: Option<console::Saved>,
}

impl State {
    /// The bytes that take the screen back to how the client found it.
    fn reset_sequence(&self) -> Vec<u8> {
        let mut bytes = self.modes.map(|modes| modes.reset_sequence()).unwrap_or_default();
        bytes.extend(self.background.iter().flat_map(Background::restore));
        if self.alternate {
            bytes.extend_from_slice(ALTERNATE_LEAVE);
        }
        bytes
    }

    /// The bytes of the last restore, as the client exits: the reset (the
    /// Kitty keyboard flags popped on the alternate screen's stack), every
    /// mouse mode, bracketed paste and focus reports off, then the
    /// alternate screen left. Nothing when the client never took the
    /// terminal.
    fn exit_sequence(&self) -> Vec<u8> {
        if !(self.raw || self.alternate || self.modes.is_some()) {
            return Vec::new();
        }
        let mut bytes = self.modes.map(|modes| modes.reset_sequence()).unwrap_or_default();
        bytes.extend(self.background.iter().flat_map(Background::restore));
        bytes.extend_from_slice(EXIT_OFF);
        if self.alternate {
            bytes.extend_from_slice(ALTERNATE_LEAVE);
        }
        bytes
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    raw: false,
    alternate: false,
    modes: None,
    background: None,
    #[cfg(windows)]
    console: None,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Writes the reset sequence for the screen modes and leaves raw mode as
/// it is (`full` false, for passthrough), or also leaves raw mode and gives
/// the console its modes back (`full` true).
fn restore_state(state: &mut State, full: bool) -> io::Result<()> {
    let bytes = if full { state.exit_sequence() } else { state.reset_sequence() };
    state.modes = None;
    state.alternate = false;
    state.background = None;
    let written = if bytes.is_empty() {
        Ok(())
    } else {
        let mut out = io::stdout();
        out.write_all(&bytes).and_then(|()| out.flush())
    };
    if full && state.raw {
        state.raw = false;
        #[cfg(unix)]
        crossterm::terminal::disable_raw_mode()?;
        #[cfg(windows)]
        if let Some(saved) = state.console.take() {
            saved.restore()?;
        }
    }
    written
}

/// Restores the terminal fully, from wherever: the panic hook and the
/// signal thread call this.
pub fn restore_now() {
    let _ = restore_state(&mut state(), true);
}

/// Why raw mode could not start.
#[derive(Debug)]
pub enum RawError {
    Io(io::Error),
    /// The Windows console refused `ENABLE_VIRTUAL_TERMINAL_INPUT`.
    NoVirtualTerminalInput,
}

impl std::fmt::Display for RawError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "cannot set the terminal to raw mode: {error}"),
            Self::NoVirtualTerminalInput => f.write_str(
                "this console does not take VT input (it needs Windows 10 version 1809 or later). \
                 Run zydra in Windows Terminal: https://aka.ms/terminal",
            ),
        }
    }
}

impl std::error::Error for RawError {}

impl From<io::Error> for RawError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The terminal in raw mode. Dropping it restores everything; so do a
/// panic and the signals `install_exit_restore` watches.
pub struct Terminal {
    _private: (),
}

impl Terminal {
    /// Raw mode (and on Windows the console modes), with the panic hook
    /// installed. Call before the probe, so replies are not echoed.
    pub fn raw() -> Result<Self, RawError> {
        install_panic_hook();
        let mut state = state();
        if !state.raw {
            #[cfg(unix)]
            crossterm::terminal::enable_raw_mode()?;
            #[cfg(windows)]
            {
                state.console = Some(console::enter()?);
            }
            state.raw = true;
        }
        Ok(Self { _private: () })
    }

    /// Enters the alternate screen, before the probe, so a terminal that
    /// prints an unknown query leaves nothing on the user's screen.
    pub fn enter_alternate(&mut self, out: &mut impl Write) -> io::Result<()> {
        let mut state = state();
        if !state.alternate {
            out.write_all(ALTERNATE_ENTER)?;
            out.flush()?;
            state.alternate = true;
        }
        Ok(())
    }

    /// Sets `modes` (replacing modes set earlier).
    pub fn enable(&mut self, modes: Modes, out: &mut impl Write) -> io::Result<()> {
        let mut state = state();
        let mut bytes = state.modes.map(|old| old.reset_sequence()).unwrap_or_default();
        bytes.extend_from_slice(&modes.enable_sequence());
        state.modes = Some(modes);
        out.write_all(&bytes)?;
        out.flush()
    }

    /// The terminal's default background as `colour` (OSC 11), or for None
    /// its own again: `own`, the one the probe found. The Kitty tier lets the terminal's
    /// background show under its pictures' clear parts (`DEFAULT_BG`), so
    /// a desktop drawn in other colours than the terminal's (Zydra
    /// colours) sets it to its canvas. Every restore puts it back. Writes
    /// nothing when it is so already.
    pub fn set_background(&mut self, colour: Option<[u8; 3]>, own: Option<[u8; 3]>, out: &mut impl Write) -> io::Result<()> {
        let mut state = state();
        if state.background.map(|background| background.set) == colour {
            return Ok(());
        }
        match (colour, state.background) {
            (Some(colour), _) => out.write_all(&background(colour))?,
            (None, Some(background)) => out.write_all(&background.restore())?,
            (None, None) => {}
        }
        state.background = colour.map(|set| Background { set, own });
        Ok(())
    }

    /// Back to the start state for a PTY passthrough session: every mode
    /// the client set is reset and the alternate screen left, while raw
    /// mode stays on (the remote PTY does the line discipline, as with
    /// `ssh`). After passthrough the client probes again and calls
    /// `enter_alternate` and `enable`.
    pub fn passthrough(&mut self) -> io::Result<()> {
        restore_state(&mut state(), false)
    }

    /// Restores everything now; dropping the terminal does the same.
    pub fn restore(self) -> io::Result<()> {
        let result = restore_state(&mut state(), true);
        std::mem::forget(self);
        result
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        restore_now();
    }
}

fn install_panic_hook() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_now();
            previous(info);
        }));
    });
}

/// Starts the stdin reader thread. It reads stdin from the start and hands
/// every chunk over the channel: first to the probe, then to the input
/// parser, and in passthrough to the PTY channel. The channel closes when
/// stdin ends.
pub fn spawn_reader() -> io::Result<UnboundedReceiver<Vec<u8>>> {
    let (sender, receiver) = unbounded_channel();
    std::thread::Builder::new().name("zydra-stdin".into()).spawn(move || read_loop(&sender))?;
    Ok(receiver)
}

#[cfg(not(windows))]
fn read_loop(sender: &UnboundedSender<Vec<u8>>) {
    use std::io::Read;
    let mut stdin = io::stdin().lock();
    let mut buffer = vec![0; 16 << 10];
    loop {
        match stdin.read(&mut buffer) {
            Ok(0) => return,
            Ok(length) => {
                if sender.send(buffer[..length].to_vec()).is_err() {
                    return;
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// On Windows the reader takes key records from the console input buffer:
/// with VT input each one carries a character of the VT byte stream.
/// (`std::io::Stdin` reads through `ReadConsoleW`, which ends the stream on
/// a Ctrl+Z.)
#[cfg(windows)]
fn read_loop(sender: &UnboundedSender<Vec<u8>>) {
    use crossterm_winapi::{Console, Handle, InputRecord};
    const VK_ESCAPE: u16 = 0x1b;
    let Ok(handle) = Handle::current_in_handle() else {
        return;
    };
    let console = Console::from(handle);
    let mut units: Vec<u16> = Vec::new();
    loop {
        let mut records = match console.read_single_input_event() {
            Ok(record) => vec![record],
            Err(_) => return,
        };
        if let Ok(more) = console.read_console_input() {
            records.extend(more);
        }
        for record in records {
            let InputRecord::KeyEvent(key) = record else {
                continue;
            };
            // wine's console reports the Escape key by its virtual key alone,
            // with no character (without this the key is lost there).
            let unit = match (key.u_char, key.virtual_key_code) {
                (0, VK_ESCAPE) => 0x1b,
                (unit, _) => unit,
            };
            if key.key_down && unit != 0 {
                for _ in 0..key.repeat_count.max(1) {
                    units.push(unit);
                }
            }
        }
        // A high surrogate waits for its pair.
        let keep = usize::from(units.last().is_some_and(|unit| (0xd800..0xdc00).contains(unit)));
        let ready = units.len() - keep;
        if ready == 0 {
            continue;
        }
        let text = String::from_utf16_lossy(&units[..ready]);
        units.drain(..ready);
        if sender.send(text.into_bytes()).is_err() {
            return;
        }
    }
}

/// Where a termination signal goes first, once the app asked
/// ([`take_signals`]).
static SIGNALS: Mutex<Option<UnboundedSender<u8>>> = Mutex::new(None);

/// From now on a termination signal goes to the returned channel as the
/// exit status, so the app ends as when the user quits: its pictures
/// deleted, the terminal restored, its line printed, the server told. If
/// the process is still there [`SIGNAL_GRACE`] later, or a second signal
/// comes, the signal thread restores the terminal and exits.
pub fn take_signals() -> UnboundedReceiver<u8> {
    let (sender, receiver) = unbounded_channel();
    *SIGNALS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
    receiver
}

/// Starts the thread that ends the process when it is told to (SIGTERM,
/// SIGHUP, SIGINT, SIGQUIT on Unix; console close, Ctrl+Break, log off
/// and shut down on Windows): through the app when it took the signals
/// ([`take_signals`]), else by restoring the terminal and exiting. It also
/// sends a unit on the returned channel when the terminal was resized
/// (SIGWINCH on Unix, polling the console size every 250 ms on Windows,
/// where no signal exists). Read the new size with `screen`.
pub fn spawn_watchers() -> io::Result<UnboundedReceiver<()>> {
    let (sender, receiver) = unbounded_channel();
    #[cfg(windows)]
    {
        let poll = sender.clone();
        std::thread::Builder::new().name("zydra-resize".into()).spawn(move || {
            let mut last = crossterm::terminal::size().ok();
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                let now = crossterm::terminal::size().ok();
                if now != last {
                    last = now;
                    if poll.send(()).is_err() {
                        return;
                    }
                }
            }
        })?;
    }
    std::thread::Builder::new().name("zydra-signals".into()).spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(_) => return,
        };
        let Some(code) = runtime.block_on(watch(&sender)) else { return };
        let app = SIGNALS.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        if app.is_some_and(|app| app.send(code).is_ok()) {
            runtime.block_on(async {
                tokio::select! {
                    () = tokio::time::sleep(SIGNAL_GRACE) => {}
                    _ = watch(&sender) => {}
                }
            });
        }
        restore_now();
        std::process::exit(i32::from(code));
    })?;
    Ok(receiver)
}

/// Waits for a signal that ends the process and returns its exit status.
#[cfg(unix)]
async fn watch(resized: &UnboundedSender<()>) -> Option<u8> {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut winch), Ok(mut term), Ok(mut hup), Ok(mut int), Ok(mut quit)) = (
        signal(SignalKind::window_change()),
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
        signal(SignalKind::interrupt()),
        signal(SignalKind::quit()),
    ) else {
        return None;
    };
    loop {
        tokio::select! {
            Some(()) = winch.recv() => {
                let _ = resized.send(());
            }
            Some(()) = term.recv() => return Some(128 + 15),
            Some(()) = hup.recv() => return Some(128 + 1),
            Some(()) = int.recv() => return Some(128 + 2),
            Some(()) = quit.recv() => return Some(128 + 3),
            else => return None,
        }
    }
}

#[cfg(windows)]
async fn watch(_resized: &UnboundedSender<()>) -> Option<u8> {
    use tokio::signal::windows::{ctrl_break, ctrl_close, ctrl_logoff, ctrl_shutdown};
    let (Ok(mut close), Ok(mut brk), Ok(mut logoff), Ok(mut shutdown)) =
        (ctrl_close(), ctrl_break(), ctrl_logoff(), ctrl_shutdown())
    else {
        return None;
    };
    tokio::select! {
        Some(()) = close.recv() => Some(1),
        Some(()) = brk.recv() => Some(1),
        Some(()) = logoff.recv() => Some(1),
        Some(()) = shutdown.recv() => Some(1),
        else => None,
    }
}

/// The terminal's size for `Resize` and `Hello`: cells from the terminal,
/// the cell size in device pixels from the window size's pixel fields
/// (`TIOCGWINSZ`), else from the probe's `CSI 16 t` reply, else 0 (the
/// guest then uses 8x16).
pub fn screen(probed_cell: Option<(u16, u16)>) -> io::Result<Screen> {
    let (cols, rows) = crossterm::terminal::size()?;
    let window = crossterm::terminal::window_size().ok();
    let pixels = window.map(|size| (size.width, size.height));
    Ok(fit_screen(cols, rows, cell_size(cols, rows, pixels, probed_cell)))
}

/// The cell size from the window's pixel size, else the probed one. Pixel
/// fields some terminals fill with garbage (fewer pixels than cells, or
/// more than `MAX_CELL_PX` per cell) count as none.
fn cell_size(cols: u16, rows: u16, pixels: Option<(u16, u16)>, probed: Option<(u16, u16)>) -> Option<(u16, u16)> {
    let usable = |(width, height): &(u16, u16)| (1..=MAX_CELL_PX).contains(width) && (1..=MAX_CELL_PX).contains(height);
    let measured = pixels
        .filter(|_| cols > 0 && rows > 0)
        .map(|(width, height)| (width / cols, height / rows))
        .filter(usable);
    measured.or(probed)
}

/// Clamps a size into the protocol's bounds; an unusable cell size is 0.
pub fn fit_screen(cols: u16, rows: u16, cell: Option<(u16, u16)>) -> Screen {
    let (cell_width, cell_height) = cell
        .filter(|(width, height)| (1..=MAX_CELL_PX).contains(width) && (1..=MAX_CELL_PX).contains(height))
        .unwrap_or((0, 0));
    Screen { cols: cols.clamp(1, MAX_COLS), rows: rows.clamp(1, MAX_ROWS), cell_width, cell_height }
}

#[cfg(windows)]
mod console {
    use crossterm_winapi::{ConsoleMode, Handle};

    use super::RawError;

    const ENABLE_PROCESSED_INPUT: u32 = 0x0001;
    const ENABLE_LINE_INPUT: u32 = 0x0002;
    const ENABLE_ECHO_INPUT: u32 = 0x0004;
    const ENABLE_WINDOW_INPUT: u32 = 0x0008;
    const ENABLE_MOUSE_INPUT: u32 = 0x0010;
    const ENABLE_QUICK_EDIT_MODE: u32 = 0x0040;
    const ENABLE_EXTENDED_FLAGS: u32 = 0x0080;
    const ENABLE_VIRTUAL_TERMINAL_INPUT: u32 = 0x0200;
    const ENABLE_PROCESSED_OUTPUT: u32 = 0x0001;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    /// The console modes the client found, given back on restore.
    pub(super) struct Saved {
        input: u32,
        output: u32,
    }

    impl Saved {
        pub(super) fn restore(&self) -> std::io::Result<()> {
            let input = ConsoleMode::from(Handle::current_in_handle()?);
            let output = ConsoleMode::from(Handle::current_out_handle()?);
            let first = input.set_mode(self.input);
            output.set_mode(self.output)?;
            first
        }
    }

    /// Raw VT input (no line editing, echo, Ctrl+C processing, quick edit or
    /// console input records) and VT output.
    pub(super) fn enter() -> Result<Saved, RawError> {
        let input = ConsoleMode::from(Handle::current_in_handle()?);
        let output = ConsoleMode::from(Handle::current_out_handle()?);
        let saved = Saved { input: input.mode()?, output: output.mode()? };
        let raw = (saved.input
            & !(ENABLE_PROCESSED_INPUT
                | ENABLE_LINE_INPUT
                | ENABLE_ECHO_INPUT
                | ENABLE_WINDOW_INPUT
                | ENABLE_MOUSE_INPUT
                | ENABLE_QUICK_EDIT_MODE))
            | ENABLE_EXTENDED_FLAGS
            | ENABLE_VIRTUAL_TERMINAL_INPUT;
        let accepted = input.set_mode(raw).is_ok()
            && input.mode().is_ok_and(|mode| mode & ENABLE_VIRTUAL_TERMINAL_INPUT != 0);
        if !accepted {
            let _ = input.set_mode(saved.input);
            return Err(RawError::NoVirtualTerminalInput);
        }
        if output.set_mode(saved.output | ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_err() {
            let _ = input.set_mode(saved.input);
            return Err(RawError::NoVirtualTerminalInput);
        }
        Ok(saved)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_modes() -> Modes {
        Modes {
            mouse: true,
            pixel_mouse: true,
            bracketed_paste: true,
            focus: true,
            kitty_keyboard: Some(KITTY_FLAGS),
            hide_cursor: true,
            sync_updates: true,
            meta_sends_escape: true,
            alt_sends_escape: true,
        }
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

    fn position(haystack: &[u8], needle: &[u8]) -> usize {
        haystack.windows(needle.len()).position(|window| window == needle).expect("present")
    }

    /// Each mode, set alone: what enabling writes and what the restore must
    /// write to undo it.
    fn each_mode() -> Vec<(Modes, &'static [u8], &'static [u8])> {
        let none = Modes::default();
        vec![
            (Modes { mouse: true, ..none }, b"\x1b[?1003h", b"\x1b[?1003l"),
            (Modes { mouse: true, ..none }, b"\x1b[?1006h", b"\x1b[?1006l"),
            (Modes { mouse: true, pixel_mouse: true, ..none }, b"\x1b[?1016h", b"\x1b[?1016l"),
            (Modes { bracketed_paste: true, ..none }, b"\x1b[?2004h", b"\x1b[?2004l"),
            (Modes { focus: true, ..none }, b"\x1b[?1004h", b"\x1b[?1004l"),
            (Modes { kitty_keyboard: Some(KITTY_FLAGS), ..none }, b"\x1b[>31u", b"\x1b[<u"),
            (Modes { hide_cursor: true, ..none }, b"\x1b[?25l", b"\x1b[?25h"),
            (Modes { meta_sends_escape: true, ..none }, b"\x1b[?1036h", b"\x1b[?1036l"),
            (Modes { alt_sends_escape: true, ..none }, b"\x1b[?1039h", b"\x1b[?1039l"),
        ]
    }

    #[test]
    fn the_restore_resets_every_mode_the_client_set() {
        for (modes, set, reset) in each_mode() {
            assert!(contains(&modes.enable_sequence(), set), "{modes:?}");
            assert!(contains(&modes.reset_sequence(), reset), "{modes:?}");
            // The Kitty stack is popped, and xterm's escape modes reset, only
            // when the client set them: a user who has them on keeps them.
            assert_eq!(contains(&modes.reset_sequence(), b"\x1b[<u"), modes.kitty_keyboard.is_some(), "{modes:?}");
            assert_eq!(contains(&modes.reset_sequence(), b"\x1b[?1036l"), modes.meta_sends_escape, "{modes:?}");
        }
        let all = all_modes();
        let enable = all.enable_sequence();
        let reset = all.reset_sequence();
        for (_, set, undo) in each_mode() {
            assert!(contains(&enable, set) && contains(&reset, undo), "{:?}", String::from_utf8_lossy(set));
        }
        // An open synchronized update is ended, attributes and the cursor
        // shape go back to the terminal's defaults.
        assert!(contains(&reset, b"\x1b[?2026l") && contains(&reset, b"\x1b[m") && contains(&reset, b"\x1b[0 q"));
        // Reverse order: the Kitty flags pop first, mouse tracking ends
        // with 1003 after its report formats.
        assert!(position(&reset, b"\x1b[<u") < position(&reset, b"\x1b[?1004l"));
        assert!(position(&reset, b"\x1b[?1016l") < position(&reset, b"\x1b[?1003l"));
    }

    /// A default background the client set (Zydra colours under Kitty's
    /// pictures) goes back to the one the probe found, at the passthrough
    /// reset and at the exit, before the alternate screen is left; one never
    /// set writes nothing.
    #[test]
    fn a_set_background_goes_back_at_every_restore() {
        let set = [26, 19, 16];
        for (own, back) in [(Some([0x11, 0x22, 0xa3]), &b"\x1b]11;rgb:11/22/a3\x1b\\"[..]), (None, BACKGROUND_RESET)] {
            let state = State { alternate: true, background: Some(Background { set, own }), ..State::default() };
            for bytes in [state.reset_sequence(), State { raw: true, ..state }.exit_sequence()] {
                assert!(position(&bytes, back) < position(&bytes, ALTERNATE_LEAVE), "{:?}", String::from_utf8_lossy(&bytes));
                assert_eq!(contains(&bytes, BACKGROUND_RESET), own.is_none(), "the configuration's only when the terminal told none");
            }
        }
        assert!(!contains(&State { alternate: true, ..State::default() }.reset_sequence(), BACKGROUND_RESET));
    }

    #[test]
    fn the_restore_leaves_the_alternate_screen_after_popping_its_kitty_flags() {
        // Kitty keeps one keyboard stack per screen: the pop must reach the
        // alternate screen's stack, so it comes before ?1049l.
        let state = State { alternate: true, modes: Some(all_modes()), ..State::default() };
        let reset = state.reset_sequence();
        assert!(reset.ends_with(ALTERNATE_LEAVE));
        assert!(position(&reset, b"\x1b[<u") < position(&reset, ALTERNATE_LEAVE));
        let state = State { alternate: true, ..State::default() };
        assert_eq!(state.reset_sequence(), ALTERNATE_LEAVE);
        assert!(State::default().reset_sequence().is_empty());
    }

    /// The last restore, in order: the frame bracket closed, the Kitty
    /// keyboard flags popped on the alternate screen, attributes, the
    /// cursor's shape and its visibility back, every mouse mode, bracketed
    /// paste and focus reports off, then the alternate screen left.
    #[test]
    fn the_exit_turns_every_mode_off_before_leaving_the_alternate_screen() {
        let state = State { raw: true, alternate: true, modes: Some(all_modes()), ..State::default() };
        let exit = state.exit_sequence();
        let order: [&[u8]; 8] = [b"\x1b[?2026l", b"\x1b[<u", b"\x1b[m", b"\x1b[0 q", b"\x1b[?25h", b"\x1b[?1000l", b"\x1b[?1002l", ALTERNATE_LEAVE];
        for pair in order.windows(2) {
            assert!(position(&exit, pair[0]) < position(&exit, pair[1]), "{:?} before {:?}", String::from_utf8_lossy(pair[0]), String::from_utf8_lossy(pair[1]));
        }
        for off in [&b"\x1b[?1003l"[..], b"\x1b[?1006l", b"\x1b[?1016l", b"\x1b[?2004l", b"\x1b[?1004l"] {
            assert!(position(&exit, off) < position(&exit, ALTERNATE_LEAVE), "{:?}", String::from_utf8_lossy(off));
        }
        assert!(exit.ends_with(ALTERNATE_LEAVE));
        // After a terminal session, which left the alternate screen and
        // the modes to the program there: the mouse modes still go off.
        let after_terminal = State { raw: true, ..State::default() }.exit_sequence();
        assert_eq!(after_terminal, EXIT_OFF);
        // A client that never took the terminal writes nothing.
        assert!(State::default().exit_sequence().is_empty());
    }

    #[test]
    fn desktop_modes_follow_the_capabilities() {
        let plain = Modes::desktop(&Capabilities::default());
        assert!(plain.mouse && plain.bracketed_paste && plain.focus && plain.hide_cursor);
        assert!(!plain.pixel_mouse && plain.kitty_keyboard.is_none() && !plain.sync_updates);
        let kitty = Capabilities {
            pixel_mouse: true,
            kitty_keyboard: true,
            sync_updates: true,
            meta_sends_escape_off: true,
            alt_sends_escape_off: true,
            cell_pixels: Some((9, 18)),
            ..Capabilities::default()
        };
        assert_eq!(Modes::desktop(&kitty), all_modes());
        // Pixel reports without a cell size could not name a cell.
        let no_cell_size = Capabilities { pixel_mouse: true, ..Capabilities::default() };
        assert!(!Modes::desktop(&no_cell_size).pixel_mouse);
    }

    #[test]
    fn screen_sizes_stay_in_the_protocol_bounds() {
        assert_eq!(fit_screen(80, 24, Some((9, 18))), Screen { cols: 80, rows: 24, cell_width: 9, cell_height: 18 });
        assert_eq!(fit_screen(0, 0, None), Screen { cols: 1, rows: 1, cell_width: 0, cell_height: 0 });
        assert_eq!(fit_screen(5000, 900, Some((300, 18))), Screen { cols: 1024, rows: 512, cell_width: 0, cell_height: 0 });
        assert_eq!(fit_screen(80, 24, Some((0, 18))).cell_width, 0);
    }

    #[test]
    fn unusable_window_pixels_fall_back_to_the_probed_cell() {
        let probed = Some((9, 18));
        assert_eq!(cell_size(80, 24, Some((800, 480)), probed), Some((10, 20)));
        assert_eq!(cell_size(80, 24, None, probed), probed);
        assert_eq!(cell_size(80, 24, Some((0, 0)), probed), probed);
        // Fewer pixels than cells (a cell of 0) or more than MAX_CELL_PX
        // per cell: the terminal's pixel fields are garbage.
        assert_eq!(cell_size(80, 24, Some((40, 480)), probed), probed);
        assert_eq!(cell_size(80, 24, Some((80 * (MAX_CELL_PX + 1), 480)), probed), probed);
        assert_eq!(cell_size(80, 24, Some((40, 480)), None), None);
    }
}
