// SPDX-License-Identifier: AGPL-3.0-only
//! GUI apps in the local desktop, by capture (Linux). The desktop has one
//! private display while they are on (Xvfb, `display.rs`, `xvfb.rs`) with
//! the user's looks and a clipboard bridge (`desk.rs`): the launcher's
//! Apps rows run there, its terminals get it as `DISPLAY`, and each app
//! window that maps there becomes a tile (`x11.rs`), its picture a pixel
//! window, the same tile family the cloud sends its browser in, its
//! pointer and keys sent back with XTEST. "Capture a window" takes a
//! window already on the user's Wayland desktop through the desktop portal
//! instead (`portal.rs`).
//! Nothing of the cloud's compositor: apps draw into an X server, a thread
//! per tile grabs what changed and the client draws it as it draws the
//! cloud's pixel windows. Wayland is the portal's ScreenCast and
//! RemoteDesktop over PipeWire; macOS (ScreenCaptureKit, CGEvent) and
//! Windows (Windows.Graphics.Capture, SendInput) are planned.
//!
//! A preview, off until Settings' "GUI apps in tiles (preview)" or
//! `ZYDRA_GUI=capture` turns it on ([`wanted`]). Apps also need `Xvfb` on
//! PATH (or `ZYDRA_XVFB` naming it); "Capture a window" needs a Wayland
//! session and `gst-launch-1.0` ([`gst`]). While it is off the launcher
//! shows one "GUI apps (preview)" row whose card says how to turn it on.

mod desk;
pub mod display;
mod portal;
mod scale;
mod x11;
mod xvfb;

pub use display::Private;
pub use portal::gst;

use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction, Scroll, mods};

use super::pixels::{Frame, Sink};
use super::server::Event;
use crate::settings::Settings;

/// At most 120 pictures a second. A picture goes as soon as the app drew
/// it and the client took the last (`consumed`), but taking is reading
/// from the socket, not showing: at 240 a full-tile animation outran the
/// client's presenter, which then showed 17 frames/s instead of 50.
const FRAME_INTERVAL: Duration = Duration::from_micros(8_333);

/// How long a picture written to a client that paces (`LOCAL_PACING`) may
/// wait for its `TileShown` before the next is taken anyway.
const SHOWN_TIMEOUT: Duration = Duration::from_millis(100);

/// When a pixel window's last picture may be followed: the server sent it
/// (`consumed`), or, for a client that says what it showed, the client
/// showed it, or [`SHOWN_TIMEOUT`] passed since it was written.
#[derive(Default)]
pub struct Pace {
    paced: AtomicBool,
    /// When the last picture was in the socket, microseconds after
    /// [`EPOCH`]; 0 while it is not yet.
    written: AtomicU64,
}

static EPOCH: std::sync::LazyLock<Instant> = std::sync::LazyLock::new(Instant::now);

/// Milliseconds on the trace's clock (`ZYDRA_GUI_TRACE=1` lines), to
/// line up a picture's steps.
pub fn stamp() -> f64 {
    EPOCH.elapsed().as_secs_f64() * 1000.0
}

fn micros() -> u64 {
    EPOCH.elapsed().as_micros() as u64 + 1
}

impl Pace {
    pub fn set(&self, paced: bool) {
        self.paced.store(paced, Ordering::Relaxed);
    }

    pub fn paced(&self) -> bool {
        self.paced.load(Ordering::Relaxed)
    }

    /// A picture goes out: nothing written yet.
    pub fn sending(&self) {
        self.written.store(0, Ordering::Relaxed);
    }

    /// The picture is in the socket.
    pub fn written(&self) {
        self.written.store(micros(), Ordering::Relaxed);
    }

    /// How long until the next may be taken without a `TileShown`: zero
    /// when it may now, None while the picture is not written yet (or the
    /// client does not pace).
    pub fn left(&self) -> Option<Duration> {
        self.left_at(micros())
    }

    fn left_at(&self, now: u64) -> Option<Duration> {
        let written = self.written.load(Ordering::Relaxed);
        if !self.paced() || written == 0 {
            return None;
        }
        Some(SHOWN_TIMEOUT.saturating_sub(Duration::from_micros(now.saturating_sub(written))))
    }
}

/// Wakes a grab thread at once: the server took a picture, wants a
/// keyframe, or the tile changed size. An eventfd on Linux; a non-blocking
/// pipe elsewhere (macOS and the BSDs have no eventfd).
pub struct Wake {
    /// What the thread polls: the eventfd, or the pipe's read end.
    read: std::os::fd::OwnedFd,
    /// The pipe's write end.
    #[cfg(not(target_os = "linux"))]
    write: std::os::fd::OwnedFd,
}

impl Wake {
    #[cfg(target_os = "linux")]
    fn new() -> Self {
        use std::os::fd::FromRawFd;
        // SAFETY: a new eventfd, owned here.
        let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        assert!(fd >= 0, "eventfd: {}", std::io::Error::last_os_error());
        // SAFETY: just made, owned by nothing else.
        Self { read: unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) } }
    }

    #[cfg(not(target_os = "linux"))]
    fn new() -> Self {
        use std::os::fd::AsRawFd;
        let (read, write) = std::io::pipe().expect("a pipe");
        let (read, write) = (std::os::fd::OwnedFd::from(read), std::os::fd::OwnedFd::from(write));
        for fd in [&read, &write] {
            // SAFETY: fcntl on a descriptor owned here.
            unsafe {
                let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
            }
        }
        Self { read, write }
    }

    pub fn fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.read)
    }

    pub fn signal(&self) {
        #[cfg(target_os = "linux")]
        let (fd, bytes) = (self.fd(), 1u64.to_ne_bytes());
        #[cfg(not(target_os = "linux"))]
        let (fd, bytes) = (std::os::fd::AsRawFd::as_raw_fd(&self.write), [1u8]);
        // SAFETY: bytes to the eventfd or the pipe; a full counter or pipe
        // only means it is signalled already.
        unsafe {
            libc::write(fd, bytes.as_ptr().cast(), bytes.len());
        }
    }

    pub fn clear(&self) {
        let mut buffer = [0u8; 64];
        loop {
            // SAFETY: a read from the non-blocking eventfd or pipe into
            // `buffer`.
            let read = unsafe { libc::read(self.fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            // An eventfd hands over its whole counter at once; a pipe is
            // read until it is empty.
            if cfg!(target_os = "linux") || read <= 0 {
                break;
            }
        }
    }
}

/// What the grab thread and the server share.
pub struct Shared {
    /// The tile's size in pixels, width in the high half.
    size: AtomicU64,
    /// The server sent the last picture: the thread may grab the next.
    consumed: AtomicBool,
    /// The next picture goes whole (a new client, a new size, a resync).
    keyframe: AtomicBool,
    stop: AtomicBool,
    /// The tile's window on the private display; 0 while its app starts.
    main: AtomicU32,
    /// Where keys go: the window's topmost dialog, else the window.
    focus: AtomicU32,
    /// The client takes raw squares (`TILE_RGBA`).
    raw: AtomicBool,
    /// The client takes pictures in shared memory (`TILE_SHM`).
    shm: AtomicBool,
    pace: Pace,
    wake: Wake,
}

impl Shared {
    fn new(width: u32, height: u32) -> Arc<Self> {
        Arc::new(Self {
            size: AtomicU64::new((u64::from(width) << 32) | u64::from(height)),
            consumed: AtomicBool::new(true),
            keyframe: AtomicBool::new(true),
            stop: AtomicBool::new(false),
            main: AtomicU32::new(0),
            focus: AtomicU32::new(0),
            raw: AtomicBool::new(false),
            shm: AtomicBool::new(false),
            pace: Pace::default(),
            wake: Wake::new(),
        })
    }

    fn size(&self) -> (u32, u32) {
        let size = self.size.load(Ordering::Relaxed);
        ((size >> 32) as u32, size as u32)
    }
}

/// What the tiles of the private display share: all their windows sit at
/// its top-left, the one with the last input on top.
#[derive(Default)]
pub struct Stack {
    /// The tile window raised last.
    top: AtomicU32,
    /// The window the keyboard was given last.
    focused: AtomicU32,
    /// The tile window that had the last input: its app's popups show in
    /// its tile.
    last_input: AtomicU32,
}

/// The private display's variables for the desktop's terminals, while it
/// runs (`Private::env`).
static PANE_ENV: Mutex<Vec<(String, Option<OsString>)>> = Mutex::new(Vec::new());

/// What a terminal of the desktop gets so GUI programs typed in it open
/// as tiles; empty while there is no private display.
pub fn pane_env() -> Vec<(String, Option<OsString>)> {
    PANE_ENV.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
}

/// Sets what [`pane_env`] gives, from the display that just started.
pub fn set_pane_env(env: Vec<(String, Option<OsString>)>) {
    *PANE_ENV.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = env;
}

/// What a capture tells the server.
pub enum Report {
    Frame(Frame),
    Title(String),
    /// The desktop shared a window; `input`: pointer and keys go to it.
    Started { input: bool },
    /// The capture could not start (the picker cancelled, the desktop
    /// refused), in words for a notification.
    Failed(String),
    /// The window went (or the capture ended): the tile closes.
    Exited,
}

/// `ZYDRA_GUI_TRACE=1`: the log gets a line per picture sent (the spike's
/// fps and cost numbers).
pub fn trace() -> bool {
    static TRACE: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("ZYDRA_GUI_TRACE").is_some_and(|value| value == "1"));
    *TRACE
}

/// Whether GUI apps open in tiles: the Settings switch, or
/// `ZYDRA_GUI=capture`.
pub fn wanted(settings: &Settings) -> bool {
    settings.gui_apps || std::env::var("ZYDRA_GUI").ok().as_deref() == Some("capture")
}

/// The command that starts an X server for one app, when capture is on.
pub fn xvfb(settings: &Settings) -> Option<PathBuf> {
    if wanted(settings) { find_xvfb() } else { None }
}

/// The X server apps run on, whether capture is on or not: `ZYDRA_XVFB`,
/// else `Xvfb` on PATH.
pub fn find_xvfb() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ZYDRA_XVFB").filter(|path| !path.is_empty()) {
        return Some(path.into());
    }
    super::ui::on_path("Xvfb")
}

/// A GUI app shown in a tile.
pub struct Capture {
    /// Its program, the dock's and the title's name for it.
    pub program: String,
    /// The app's window's title.
    pub title: String,
    pub accent: u8,
    shared: Arc<Shared>,
    backend: Backend,
    /// What the client holds of this window's pixels.
    pub sink: Sink,
    /// For the spike's numbers: pictures sent, their bytes, and the last
    /// input's time, so the next picture's lag can be logged.
    pub sent_frames: u64,
    pub sent_bytes: u64,
    pub last_input: Option<Instant>,
    started: Instant,
}

/// An app window on the private display.
struct Own {
    input: x11::Input,
    stack: Arc<Stack>,
    /// Pastes for the clipboard bridge.
    asks: Sender<desk::Ask>,
    /// The process the launcher started for it, ended by Alt+Shift+Q.
    pid: Option<u32>,
}

/// Where a tile's picture comes from.
enum Backend {
    /// An app window on the private display (`display.rs`, `x11.rs`).
    Own(Box<Own>),
    /// A window on the user's own Wayland desktop (`portal.rs`).
    Window(portal::Session),
}

/// The scale apps draw at: the user's screen's (`scale::host`).
pub fn scale_for(cell_height: u16) -> f32 {
    scale::host(cell_height)
}

impl Capture {
    /// A tile for the private display's window `xid`, or, with 0, for the
    /// window of an app still starting (`pid`, `name`), `width` x
    /// `height` pixels.
    #[allow(clippy::too_many_arguments)]
    pub fn own(handle: u32, private: &Private, xid: u32, pid: Option<u32>, name: &str, accent: u8, (width, height): (u32, u32), events: &Sender<Event>) -> std::io::Result<Self> {
        let input = x11::Input::new(private.address())?;
        let shared = Shared::new(width, height);
        shared.main.store(xid, Ordering::Relaxed);
        let grab = {
            let (shared, stack, events, address) = (shared.clone(), private.stack.clone(), events.clone(), private.address().clone());
            move || {
                let result = x11::run(&address, shared.clone(), stack, FRAME_INTERVAL, |grab| {
                    let report = match grab {
                        x11::Grab::Title(title) => Report::Title(title),
                        x11::Grab::Picture(frame) => Report::Frame(frame),
                    };
                    events.send(Event::Capture(handle, report)).is_ok()
                });
                if let Err(error) = result {
                    eprintln!("zydra --local-server: capture of window {handle} ended: {error}");
                }
                if !shared.stop.load(Ordering::Relaxed) {
                    let _ = events.send(Event::Capture(handle, Report::Exited));
                }
            }
        };
        std::thread::spawn(grab);
        Ok(Self {
            title: name.to_owned(),
            program: name.to_owned(),
            accent,
            shared,
            backend: Backend::Own(Box::new(Own { input, stack: private.stack.clone(), asks: private.paster(), pid })),
            sink: Sink::default(),
            sent_frames: 0,
            sent_bytes: 0,
            last_input: None,
            started: Instant::now(),
        })
    }

    /// The private display's window this tile shows, 0 while its app starts.
    /// The app window's picture now (RGBA), for an agent; none for a window
    /// shared from your own desktop.
    pub fn picture(&self, private: &Private) -> Option<(u32, u32, Vec<u8>)> {
        match &self.backend {
            Backend::Own(_) => x11::picture(private.address(), self.xid()).ok(),
            Backend::Window(_) => None,
        }
    }

    pub fn xid(&self) -> u32 {
        self.shared.main.load(Ordering::Relaxed)
    }

    /// The started app's window mapped: the tile shows it.
    pub fn attach(&mut self, xid: u32) {
        self.shared.main.store(xid, Ordering::Relaxed);
        self.shared.keyframe.store(true, Ordering::Relaxed);
        self.shared.wake.signal();
    }

    /// Puts this tile's window over the others and gives it the keyboard.
    fn take(&mut self) {
        if let Backend::Own(own) = &mut self.backend {
            let (main, focus) = (self.shared.main.load(Ordering::Relaxed), self.shared.focus.load(Ordering::Relaxed));
            own.input.take(main, if focus == 0 { main } else { focus }, &own.stack);
        }
    }

    /// "Capture a window": a window already on the user's Wayland desktop,
    /// which the desktop's own picker names (`portal.rs`). The tile shows
    /// its title until the first frame.
    pub fn window(handle: u32, accent: u8, (width, height): (u32, u32), gst: PathBuf, events: &Sender<Event>) -> Self {
        let shared = Shared::new(width, height);
        let session = portal::Session::start(handle, gst, shared.clone(), events.clone());
        Self {
            title: "Pick a window on your desktop".into(),
            program: "window".into(),
            accent,
            shared,
            backend: Backend::Window(session),
            sink: Sink::default(),
            sent_frames: 0,
            sent_bytes: 0,
            last_input: None,
            started: Instant::now(),
        }
    }

    /// Text pasted into the tile: the app's clipboard holds it and the app
    /// gets Ctrl+V; a captured window gets it typed.
    pub fn paste(&mut self, text: String) {
        self.last_input = Some(Instant::now());
        self.take();
        if let Backend::Own(own) = &mut self.backend {
            let _ = own.asks.send(desk::Ask::Paste(text));
            return;
        }
        self.text(&text);
    }

    /// The tile's new size in pixels: the app's window follows it; a
    /// captured window is scaled into it.
    pub fn resize(&mut self, width: u32, height: u32) {
        let (width, height) = (width.clamp(16, x11::MAX_WIDTH), height.clamp(16, x11::MAX_HEIGHT));
        self.shared.size.store((u64::from(width) << 32) | u64::from(height), Ordering::Relaxed);
        self.shared.wake.signal();
    }

    /// The server sent a picture (or dropped it): the next may come.
    pub fn consumed(&self) {
        self.shared.consumed.store(true, Ordering::Release);
        self.shared.wake.signal();
    }

    /// What tells the grab the server sent its picture, for the writer
    /// thread to run once the picture is in the socket.
    pub fn consumer(&self) -> Box<dyn FnOnce() + Send> {
        let shared = self.shared.clone();
        Box::new(move || {
            // A client that paces says when it showed the picture.
            if shared.pace.paced() {
                shared.pace.written();
            } else {
                shared.consumed.store(true, Ordering::Release);
            }
            shared.wake.signal();
        })
    }

    /// Whether the client says when it showed each picture (`LOCAL_PACING`).
    pub fn set_paced(&self, paced: bool) {
        self.shared.pace.set(paced);
        if !paced {
            self.consumed();
        }
    }

    /// The next picture goes whole, after a `Tile::Size`.
    pub fn resend(&mut self) {
        self.sink.size = None;
        self.shared.keyframe.store(true, Ordering::Relaxed);
        self.shared.wake.signal();
    }

    /// The next picture goes whole, at the size the client holds: a
    /// `Tile::Size` would drop the picture it shows until the keyframe lands.
    pub fn keyframe(&self) {
        self.shared.keyframe.store(true, Ordering::Relaxed);
        self.shared.wake.signal();
    }

    /// Whether the client takes raw squares (`TILE_RGBA`).
    pub fn set_raw(&self, raw: bool) {
        self.shared.raw.store(raw, Ordering::Relaxed);
    }

    /// Whether the client takes pictures in shared memory (`TILE_SHM`).
    pub fn set_shm(&self, shm: bool) {
        self.shared.shm.store(shm, Ordering::Relaxed);
    }

    /// A pointer event at `px` in the tile's pixels.
    pub fn pointer(&mut self, pointer: &Pointer, px: (u32, u32)) {
        self.last_input = Some(Instant::now());
        self.take();
        // X's button numbers, and Linux's codes for the portal.
        let (button, code) = match pointer.button {
            Button::Left => (1, 0x110),
            Button::Middle => (2, 0x112),
            Button::Right => (3, 0x111),
            Button::Back => (8, 0x113),
            Button::Forward => (9, 0x114),
            Button::None => (0, 0),
        };
        match &mut self.backend {
            Backend::Own(own) => {
                let input = &mut own.input;
                let (x, y) = (px.0.min(i16::MAX as u32) as i16, px.1.min(i16::MAX as u32) as i16);
                match pointer.action {
                    PointerAction::Press if button != 0 => input.button(x, y, button, true),
                    PointerAction::Release if button != 0 => input.button(x, y, button, false),
                    _ => input.motion(x, y),
                }
            }
            Backend::Window(session) => {
                session.ask(portal::Ask::Motion(px.0, px.1));
                match pointer.action {
                    PointerAction::Press if code != 0 => session.ask(portal::Ask::Button(code, true)),
                    PointerAction::Release if code != 0 => session.ask(portal::Ask::Button(code, false)),
                    _ => {}
                }
            }
        }
    }

    /// The wheel at `px`; `dy` counts up (older content) as positive: X's
    /// button 4, the portal's negative steps.
    pub fn scroll(&mut self, scroll: &Scroll, px: (u32, u32)) {
        self.last_input = Some(Instant::now());
        self.take();
        match &mut self.backend {
            Backend::Own(own) => {
                let input = &mut own.input;
                let (x, y) = (px.0.min(i16::MAX as u32) as i16, px.1.min(i16::MAX as u32) as i16);
                if scroll.dy != 0 {
                    input.wheel(x, y, if scroll.dy > 0 { 4 } else { 5 }, scroll.dy.unsigned_abs());
                }
                if scroll.dx != 0 {
                    input.wheel(x, y, if scroll.dx < 0 { 6 } else { 7 }, scroll.dx.unsigned_abs());
                }
            }
            Backend::Window(session) => {
                session.ask(portal::Ask::Motion(px.0, px.1));
                session.ask(portal::Ask::Axis { dx: i32::from(scroll.dx), dy: -i32::from(scroll.dy) });
            }
        }
    }

    /// A key the desktop did not take.
    pub fn key(&mut self, key: &Key) {
        if key.action == KeyAction::Release {
            return;
        }
        let Some((keysym, held)) = keysyms(key) else { return };
        self.last_input = Some(Instant::now());
        self.press(keysym, &held);
    }

    /// Typed text: each character as a key.
    pub fn text(&mut self, text: &str) {
        self.last_input = Some(Instant::now());
        for char in text.chars().filter(|char| !char.is_control()) {
            self.press(x11::char_keysym(char), &[]);
        }
    }

    /// One key press and release with `held` (keysyms) down around it.
    fn press(&mut self, keysym: u32, held: &[u32]) {
        self.take();
        match &mut self.backend {
            Backend::Own(own) => own.input.key(keysym, held),
            Backend::Window(session) => {
                for (sym, pressed) in held.iter().map(|sym| (*sym, true)).chain([(keysym, true), (keysym, false)]).chain(held.iter().rev().map(|sym| (*sym, false))) {
                    session.ask(portal::Ask::Keysym(sym, pressed));
                }
            }
        }
    }

    /// Alt+W: the window is asked to close, as a window manager asks; a
    /// captured window is the user's own, so the capture ends and the
    /// window stays.
    pub fn close(&mut self) {
        let main = self.xid();
        match &mut self.backend {
            Backend::Own(own) if main != 0 => own.input.close(main),
            Backend::Own(own) => own.end(libc::SIGTERM),
            Backend::Window(session) => session.ask(portal::Ask::Stop),
        }
    }

    /// Alt+Shift+Q: the app's connection to the display ends, and the
    /// process the launcher started for it.
    pub fn kill(&mut self) {
        let main = self.xid();
        match &mut self.backend {
            Backend::Own(own) => {
                if main != 0 {
                    own.input.kill(main);
                }
                own.end(libc::SIGKILL);
            }
            Backend::Window(session) => session.ask(portal::Ask::Stop),
        }
    }

    /// Seconds since it opened, for the log's rates.
    pub fn age(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

/// A key as an X keysym and the modifiers (keysyms) held around it.
fn keysyms(key: &Key) -> Option<(u32, Vec<u32>)> {
    let keysym = x11::named_keysym(&key.key).or_else(|| {
        let text = if key.text.is_empty() { key.key.as_str() } else { key.text.as_str() };
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(char), None) => Some(x11::char_keysym(if key.mods & mods::CTRL != 0 { char.to_ascii_lowercase() } else { char })),
            _ => None,
        }
    })?;
    let mut held = Vec::new();
    // Shift is in the character already when it came as text.
    if key.mods & mods::SHIFT != 0 && (key.text.is_empty() || x11::named_keysym(&key.key).is_some()) {
        held.push(x11::SHIFT_L);
    }
    for (bit, sym) in [(mods::CTRL, x11::CONTROL_L), (mods::ALT, x11::ALT_L), (mods::SUPER, x11::SUPER_L)] {
        if key.mods & bit != 0 {
            held.push(sym);
        }
    }
    Some((keysym, held))
}

impl Own {
    /// `signal` to the process group the launcher started, if any.
    fn end(&self, signal: i32) {
        if let Some(pid) = self.pid {
            // SAFETY: a signal to the group the launched app leads.
            unsafe {
                libc::kill(-(pid as i32), signal);
            }
        }
    }
}

impl Drop for Capture {
    /// The tile's thread stops; its window stays the app's to close (an
    /// app may have other tiles). A captured window's session closes
    /// (`portal::Session`'s drop).
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.signal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paced_picture_waits_for_its_shown_or_the_timeout() {
        let pace = Pace::default();
        pace.written();
        assert_eq!(pace.left(), None, "an unpaced client: the socket paces");
        pace.set(true);
        pace.sending();
        assert_eq!(pace.left(), None, "not in the socket yet");
        pace.written();
        assert!(pace.left().is_some_and(|left| left > Duration::from_millis(50) && left <= SHOWN_TIMEOUT));
        pace.written.store(1_000, Ordering::Relaxed);
        assert_eq!(pace.left_at(1_000 + 100_000), Some(Duration::ZERO), "100 ms on: taken anyway");
        assert_eq!(pace.left_at(1_000 + 40_000), Some(Duration::from_millis(60)));
    }

    #[test]
    fn a_wake_is_seen_once() {
        let wake = Wake::new();
        wake.signal();
        wake.signal();
        let mut fd = libc::pollfd { fd: wake.fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 1);
        wake.clear();
        // SAFETY: as above.
        assert_eq!(unsafe { libc::poll(&mut fd, 1, 0) }, 0);
    }
}
