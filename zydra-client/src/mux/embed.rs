// SPDX-License-Identifier: AGPL-3.0-only
//! Pixel apps hosted in a window: terminal-browser and terminal-code
//! (`tode`) draw a real Chromium into the window as a pixel window, the
//! way the cloud shows its browser. Both are built on zenbu's `pixel`
//! engine, which an existing terminal program can host ("embedded mode",
//! terminal-browser's `examples/embedded`): the window's program gets
//! `PIXEL_EMBED` (a socket of the window's own) and `PIXEL_TTY` (its PTY),
//! joins the socket with `{"type":"join"}`, and the host answers `init`
//! with the size and `"transport":"host"`. From then on every frame comes
//! as `{"type":"frame","shm":NAME,"width","height",...}`, its RGBA rows in
//! a POSIX shared memory object the host reads and unlinks; keys, the
//! pointer, the wheel, pastes, focus and size go back as JSON lines.
//!
//! A worker thread reads each frame, compares it with the last one sent
//! and encodes what changed (`pixels::Frame`); only the newest frame waits
//! while the server sends one, older ones are dropped unread. The window
//! shows pixels from its first frame until the app leaves, then its cells
//! again (the shell it ran from).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction, Scroll, mods};

use super::pixels::{Frame, Sink};
use super::server::Event;

/// Programs that run hosted: the window gets `PIXEL_EMBED`.
pub const HOSTED: [&str; 2] = ["terminal-browser", "tode"];

/// The largest frame taken, in pixels (8K).
const MAX_PIXELS: u64 = 7680 * 4320;

/// What a hosted app tells the server.
pub enum Report {
    /// It joined: the server answers `init`.
    Joined,
    Frame(Frame),
    Title(String),
    Clipboard(String),
    /// It closed the connection.
    Left,
}

/// A frame the app handed over, waiting to be read.
struct Job {
    shm: String,
    width: u32,
    height: u32,
    /// Three bytes a pixel (`"format":"rgb"`) instead of four.
    rgb: bool,
}

struct Shared {
    /// The newest frame not read yet.
    job: Mutex<Option<Job>>,
    wake: Condvar,
    /// The server sent the last picture: the worker may read the next.
    consumed: AtomicBool,
    /// The next picture goes whole.
    keyframe: AtomicBool,
    /// The client holds no picture (a new client): the last one goes
    /// again, whole, when the app hands over none (a page at rest draws
    /// nothing more).
    again: AtomicBool,
    /// The app left: its last picture is no new app's.
    forget: AtomicBool,
    /// The client takes raw squares (`TILE_RGBA`).
    raw: AtomicBool,
    /// The client takes pictures in shared memory (`TILE_SHM`).
    shm: AtomicBool,
    /// The client says when it showed each picture (`LOCAL_PACING`).
    pace: super::capture::Pace,
    stop: AtomicBool,
    /// The joined app's connection, for what the server sends it.
    app: Mutex<Option<UnixStream>>,
}

/// One window's host side.
pub struct Embed {
    pub path: PathBuf,
    shared: Arc<Shared>,
    /// The app joined and has not left.
    pub joined: bool,
    /// What the client holds of the window's pixels.
    pub sink: Sink,
    /// A picture went unsent while the window was off screen: the last one
    /// goes again once it is back ([`Self::again`]).
    pub missed: bool,
}

impl Embed {
    /// Listens at `path` for window `handle`'s app.
    pub fn listen(path: PathBuf, handle: u32, events: &Sender<Event>) -> std::io::Result<Self> {
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        let shared = Arc::new(Shared {
            job: Mutex::new(None),
            wake: Condvar::new(),
            consumed: AtomicBool::new(true),
            keyframe: AtomicBool::new(true),
            again: AtomicBool::new(false),
            forget: AtomicBool::new(false),
            raw: AtomicBool::new(false),
            shm: AtomicBool::new(false),
            pace: super::capture::Pace::default(),
            stop: AtomicBool::new(false),
            app: Mutex::new(None),
        });
        {
            let (shared, events) = (shared.clone(), events.clone());
            thread::spawn(move || accept(listener, handle, &shared, &events));
        }
        {
            let (shared, events) = (shared.clone(), events.clone());
            thread::spawn(move || work(handle, &shared, &events));
        }
        Ok(Self { path, shared, joined: false, sink: Sink::default(), missed: false })
    }

    /// Showing pixels: joined and a picture went.
    pub fn shown(&self) -> bool {
        self.joined && self.sink.size.is_some()
    }

    /// The server sent a picture or dropped it: the next may be read.
    pub fn consumed(&self) {
        self.shared.consumed.store(true, Ordering::Release);
        self.shared.wake.notify_all();
    }

    /// [`Self::consumed`], for the writer thread to run once the picture
    /// is in the socket.
    pub fn consumer(&self) -> Box<dyn FnOnce() + Send> {
        let shared = self.shared.clone();
        Box::new(move || {
            if shared.pace.paced() {
                shared.pace.written();
            } else {
                shared.consumed.store(true, Ordering::Release);
            }
            shared.wake.notify_all();
        })
    }

    /// Whether the client says when it showed each picture (`LOCAL_PACING`).
    pub fn set_paced(&self, paced: bool) {
        self.shared.pace.set(paced);
        if !paced {
            self.consumed();
        }
    }

    /// The next picture goes whole (a new client, a resync); an app at
    /// rest hands over none, so the last one goes again.
    pub fn resend(&mut self) {
        self.sink.size = None;
        self.again();
    }

    /// The last picture goes again, whole, unless the app hands over a
    /// newer one first.
    pub fn again(&self) {
        self.shared.keyframe.store(true, Ordering::Relaxed);
        self.shared.again.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
    }

    /// The next picture goes whole, at the size the client holds (a resync:
    /// a `Tile::Size` would drop the picture it shows meanwhile).
    pub fn keyframe(&self) {
        self.shared.keyframe.store(true, Ordering::Relaxed);
    }

    /// Whether the client takes raw squares (`TILE_RGBA`).
    pub fn set_raw(&self, raw: bool) {
        self.shared.raw.store(raw, Ordering::Relaxed);
    }

    /// Whether the client takes pictures in shared memory (`TILE_SHM`).
    pub fn set_shm(&self, shm: bool) {
        self.shared.shm.store(shm, Ordering::Relaxed);
    }

    /// The app left: the window shows its cells again.
    pub fn left(&mut self) {
        self.joined = false;
        self.missed = false;
        self.sink = Sink::default();
        self.shared.keyframe.store(true, Ordering::Relaxed);
        self.shared.forget.store(true, Ordering::Relaxed);
    }

    fn send(&self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        if let Some(app) = self.shared.app.lock().unwrap_or_else(|poison| poison.into_inner()).as_mut() {
            let _ = app.write_all(line.as_bytes());
        }
    }

    /// `init` or `size`: the window's content in cells and pixels.
    pub fn size(&self, kind: &str, cols: u16, rows: u16, cell: (u16, u16), extra: Option<(bool, [u8; 3], [u8; 3])>) {
        let (cw, ch) = (u32::from(cell.0.max(1)), u32::from(cell.1.max(1)));
        let mut message = json!({
            "type": kind,
            "cols": cols,
            "rows": rows,
            "width": u32::from(cols) * cw,
            "height": u32::from(rows) * ch,
            "cell": [cw, ch],
        });
        if let Some((focused, foreground, background)) = extra {
            message["transport"] = json!("host");
            message["focused"] = json!(focused);
            let rgba = |color: [u8; 3]| json!([color[0], color[1], color[2], 255]);
            message["colors"] = json!({ "foreground": rgba(foreground), "background": rgba(background) });
        }
        self.send(&message);
    }

    pub fn focus(&self, focused: bool) {
        self.send(&json!({ "type": "focus", "focused": focused }));
    }

    pub fn key(&self, key: &Key) {
        let Some(name) = key_name(key) else { return };
        let kind = match key.action {
            KeyAction::Press => "press",
            KeyAction::Repeat => "repeat",
            KeyAction::Release => "release",
        };
        let mut message = json!({ "type": "key", "key": name, "kind": kind, "mods": mods_json(key.mods) });
        let mut chars = key.text.chars();
        if let (Some(char), None) = (chars.next(), chars.next())
            && !char.is_control()
        {
            message["text"] = json!(key.text);
        }
        self.send(&message);
    }

    /// Typed text with no key report: each character as a key; a paste
    /// as one paste.
    pub fn text(&self, text: &str, paste: bool) {
        if paste {
            self.send(&json!({ "type": "paste", "text": text }));
            return;
        }
        for char in text.chars().filter(|char| !char.is_control()) {
            let text = char.to_string();
            let mods = json!({ "shift": char.is_uppercase(), "alt": false, "ctrl": false, "super": false });
            self.send(&json!({ "type": "key", "key": text, "kind": "press", "mods": mods, "text": text }));
        }
    }

    /// A pointer event at `px`, in the window's pixels.
    pub fn pointer(&self, pointer: &Pointer, px: (u32, u32)) {
        let kind = match pointer.action {
            PointerAction::Press => "down",
            PointerAction::Release => "up",
            PointerAction::Move => "move",
        };
        let button = match pointer.button {
            Button::Left => "left",
            Button::Middle => "middle",
            Button::Right => "right",
            _ => "none",
        };
        self.send(&json!({ "type": "mouse", "kind": kind, "button": button, "mods": mods_json(pointer.mods), "x": px.0, "y": px.1 }));
    }

    /// The wheel at `px`: one scroll event per notch (`dy` positive is up).
    pub fn scroll(&self, scroll: &Scroll, px: (u32, u32)) {
        let notches = [(scroll.dy, "scrollup", "scrolldown"), (scroll.dx, "scrollleft", "scrollright")];
        for (delta, positive, negative) in notches {
            for _ in 0..delta.unsigned_abs().min(20) {
                let kind = if delta > 0 { positive } else { negative };
                self.send(&json!({ "type": "mouse", "kind": kind, "button": "none", "mods": mods_json(scroll.mods), "x": px.0, "y": px.1 }));
            }
        }
    }
}

impl Drop for Embed {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.shared.wake.notify_all();
        if let Some(app) = self.shared.app.lock().unwrap_or_else(|poison| poison.into_inner()).take() {
            let _ = app.shutdown(std::net::Shutdown::Both);
        }
        // The accept loop wakes on a connection and sees the stop.
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
    }
}

fn mods_json(bits: u8) -> Value {
    json!({ "shift": bits & mods::SHIFT != 0, "alt": bits & mods::ALT != 0, "ctrl": bits & mods::CTRL != 0, "super": bits & mods::SUPER != 0 })
}

/// The engine's name for a key (`pixel-terminal`'s `key_named`): a single
/// character as itself, named keys in lower case.
fn key_name(key: &Key) -> Option<String> {
    let named = match key.key.as_str() {
        "Enter" => "enter",
        "Backspace" => "backspace",
        "Tab" => "tab",
        "Escape" => "escape",
        "Delete" => "delete",
        "Insert" => "insert",
        "Home" => "home",
        "End" => "end",
        "PageUp" => "pageup",
        "PageDown" => "pagedown",
        "ArrowUp" => "up",
        "ArrowDown" => "down",
        "ArrowLeft" => "left",
        "ArrowRight" => "right",
        "Shift" => "leftshift",
        "Control" => "leftcontrol",
        "Alt" => "leftalt",
        "Super" | "Meta" => "leftsuper",
        " " | "Space" => " ",
        name if name.len() >= 2 && name.starts_with('F') && name[1..].chars().all(|char| char.is_ascii_digit()) => return Some(name.to_ascii_lowercase()),
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_owned());
    }
    let mut text = key.text.chars();
    match (text.next(), text.next()) {
        (Some(char), None) if !char.is_control() && key.mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0 => Some(char.to_string()),
        _ => {
            let mut chars = key.key.chars();
            match (chars.next(), chars.next()) {
                (Some(char), None) => Some(char.to_string()),
                _ => None,
            }
        }
    }
}

/// Accepts the window's app (one at a time; a new one takes over) from the
/// same user, and reads its lines.
fn accept(listener: UnixListener, handle: u32, shared: &Arc<Shared>, events: &Sender<Event>) {
    let own = super::socket::own_uid();
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(stream) = stream else { continue };
        if !super::socket::admit(super::socket::peer_uid(&stream), own) {
            continue;
        }
        let Ok(writer) = stream.try_clone() else { continue };
        *shared.app.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(writer);
        let (shared, events) = (shared.clone(), events.clone());
        thread::spawn(move || read(stream, handle, &shared, &events));
    }
}

fn read(stream: UnixStream, handle: u32, shared: &Shared, events: &Sender<Event>) {
    let report = |report: Report| events.send(Event::Embed(handle, report)).is_ok();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
        let text = |key: &str| message[key].as_str().map(str::to_owned);
        let sent = match message["type"].as_str() {
            Some("join") => report(Report::Joined),
            Some("frame") => {
                let (Some(shm), Some(width), Some(height)) = (text("shm"), message["width"].as_u64(), message["height"].as_u64()) else { continue };
                let job = Job { shm, width: width as u32, height: height as u32, rgb: message["format"].as_str() == Some("rgb") };
                if let Some(old) = shared.job.lock().unwrap_or_else(|poison| poison.into_inner()).replace(job) {
                    unlink(&old.shm);
                }
                shared.wake.notify_all();
                true
            }
            Some("title") => text("text").is_none_or(|title| report(Report::Title(title))),
            Some("clipboard") => text("text").is_none_or(|copied| report(Report::Clipboard(copied))),
            _ => true,
        };
        if !sent {
            return;
        }
    }
    let _ = report(Report::Left);
}

/// Reads the newest frame as soon as the app hands it over and compares
/// it with the last one sent, while the client still shows that one; the
/// result goes once the server took the last (`consumed`). A newer frame
/// before then replaces it. The frame is read where the app wrote it (its
/// shared memory stays mapped until it is no longer the last sent or the
/// next): only the changed squares are copied.
///
/// Comparing only after `consumed` put the comparison (4 to 5 ms for a
/// full window) into every picture's round trip: terminal-browser's
/// animation took a picture every 21 ms or so (2026-12-19).
fn work(handle: u32, shared: &Shared, events: &Sender<Event>) {
    let mut before: Option<(u32, u32, Pixels)> = None;
    // The next picture, compared with `before`, with its pixels.
    let mut next: Option<(Frame, (u32, u32, Pixels))> = None;
    // The pictures in shared memory, while the client takes them.
    let mut ring: Option<Arc<crate::shared::Ring>> = None;
    loop {
        let (job, send) = {
            let mut job = shared.job.lock().unwrap_or_else(|poison| poison.into_inner());
            loop {
                if shared.stop.load(Ordering::Relaxed) {
                    if let Some(job) = job.take() {
                        unlink(&job.shm);
                    }
                    return;
                }
                if shared.forget.swap(false, Ordering::Relaxed) {
                    before = None;
                    next = None;
                }
                let left = shared.pace.left();
                let may = shared.consumed.load(Ordering::Acquire) || left.is_some_and(|left| left.is_zero());
                let again = before.is_some() && shared.again.load(Ordering::Relaxed);
                if job.is_some() || ((next.is_some() || again) && may) {
                    break (job.take(), may);
                }
                let timeout = left.filter(|_| next.is_some()).map_or(Duration::from_millis(50), |left| left.clamp(Duration::from_millis(1), Duration::from_millis(50)));
                job = shared.wake.wait_timeout(job, timeout).unwrap_or_else(|poison| poison.into_inner()).0;
            }
        };
        if let Some(job) = job {
            let grabbed = Instant::now();
            let Some(now) = take_shm(&job.shm, job.width, job.height, job.rgb) else { continue };
            // A keyframe the replaced picture was stays one.
            let whole = shared.keyframe.swap(false, Ordering::Relaxed)
                || next.as_ref().is_some_and(|(frame, _)| frame.keyframe)
                || before.as_ref().is_none_or(|(w, h, _)| (*w, *h) != (job.width, job.height));
            // The replaced picture's slot is free for this one.
            drop(next.take());
            let previous = if whole { None } else { before.as_ref().map(|(_, _, pixels)| pixels.bytes()) };
            let mapped = Instant::now();
            let carry = super::pixels::carry(&mut ring, shared.shm.load(Ordering::Relaxed), shared.raw.load(Ordering::Relaxed), (job.width, job.height));
            let frame = Frame::of(previous, now.bytes(), job.width, job.height, grabbed, carry);
            if super::capture::trace() {
                eprintln!(
                    "embed {handle}: {}x{} frame at {:.3}, map {:.2} ms, compare and squares {:.2} ms, {} rects {} B",
                    job.width,
                    job.height,
                    super::capture::stamp(),
                    mapped.duration_since(grabbed).as_secs_f64() * 1000.0,
                    mapped.elapsed().as_secs_f64() * 1000.0,
                    frame.as_ref().map_or(0, |frame| frame.rects.len()),
                    frame.as_ref().map_or(0, Frame::bytes)
                );
            }
            match frame {
                Some(frame) => next = Some((frame, (job.width, job.height, now))),
                // As the client shows it: nothing goes.
                None => {
                    next = None;
                    before = Some((job.width, job.height, now));
                }
            }
            if !send {
                continue;
            }
        }
        let Some((mut frame, (width, height, pixels))) = next.take() else {
            // A new client, and nothing new from the app: the last
            // picture, whole.
            if send
                && shared.again.swap(false, Ordering::Relaxed)
                && let Some((width, height, pixels)) = &before
            {
                let (raw, shm) = (shared.raw.load(Ordering::Relaxed), shared.shm.load(Ordering::Relaxed));
                shared.keyframe.store(false, Ordering::Relaxed);
                let Some(whole) = Frame::of(None, pixels.bytes(), *width, *height, Instant::now(), super::pixels::carry(&mut ring, shm, raw, (*width, *height))) else { continue };
                shared.consumed.store(false, Ordering::Release);
                shared.pace.sending();
                if events.send(Event::Embed(handle, Report::Frame(whole))).is_err() {
                    return;
                }
            }
            continue;
        };
        // A keyframe asked for (or a client that reads other rects) since
        // it was compared: the whole picture.
        let (raw, shm) = (shared.raw.load(Ordering::Relaxed), shared.shm.load(Ordering::Relaxed));
        if (shared.keyframe.swap(false, Ordering::Relaxed) && !frame.keyframe) || !frame.readable(raw, shm) {
            let grabbed = frame.grabbed;
            // Its slot is free for the whole picture.
            drop(frame);
            match Frame::of(None, pixels.bytes(), width, height, grabbed, super::pixels::carry(&mut ring, shm, raw, (width, height))) {
                Some(whole) => frame = whole,
                None => continue,
            }
        }
        before = Some((width, height, pixels));
        // Whole or not, this picture is the client's now.
        shared.again.store(false, Ordering::Relaxed);
        shared.consumed.store(false, Ordering::Release);
        shared.pace.sending();
        if events.send(Event::Embed(handle, Report::Frame(frame))).is_err() {
            return;
        }
    }
}

/// The shared memory object's name as `shm_open` takes it.
fn shm_name(name: &str) -> Option<std::ffi::CString> {
    let name = if name.starts_with('/') { name.to_owned() } else { format!("/{name}") };
    if name[1..].contains('/') {
        return None;
    }
    std::ffi::CString::new(name).ok()
}

fn unlink(name: &str) {
    if let Some(name) = shm_name(name) {
        // SAFETY: a valid C string.
        unsafe {
            libc::shm_unlink(name.as_ptr());
        }
    }
}

/// A frame's RGBA rows: where the app wrote them (mapped), or converted
/// from RGB.
enum Pixels {
    Mapped { address: *mut libc::c_void, length: usize },
    Owned(Vec<u8>),
}

// SAFETY: the mapping is private to this value, read-only, and unmapped
// once, by its drop.
unsafe impl Send for Pixels {}

impl Pixels {
    fn bytes(&self) -> &[u8] {
        match self {
            // SAFETY: `length` bytes mapped while self lives.
            Self::Mapped { address, length } => unsafe { std::slice::from_raw_parts(address.cast::<u8>(), *length) },
            Self::Owned(bytes) => bytes,
        }
    }
}

impl Drop for Pixels {
    fn drop(&mut self) {
        if let Self::Mapped { address, length } = self {
            // SAFETY: mapped by `take_shm`, unmapped only here.
            unsafe {
                libc::munmap(*address, *length);
            }
        }
    }
}

/// The RGBA rows of a `width` x `height` frame in shared memory `name`
/// (RGB rows when `rgb`), which is unlinked at once: the mapping keeps the
/// pixels until it goes.
fn take_shm(name: &str, width: u32, height: u32, rgb: bool) -> Option<Pixels> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > MAX_PIXELS {
        unlink(name);
        return None;
    }
    let length = pixels as usize * if rgb { 3 } else { 4 };
    let c_name = shm_name(name)?;
    // SAFETY: opens, checks the object holds `length` bytes and maps them
    // read-only; the fd closes, the mapping stays with the `Pixels`.
    let mapped = unsafe {
        let fd = libc::shm_open(c_name.as_ptr(), libc::O_RDONLY, 0);
        libc::shm_unlink(c_name.as_ptr());
        if fd < 0 {
            return None;
        }
        let mut stat: libc::stat = std::mem::zeroed();
        let fits = libc::fstat(fd, &mut stat) == 0 && stat.st_size as u64 >= length as u64;
        let map = if fits { libc::mmap(std::ptr::null_mut(), length, libc::PROT_READ, libc::MAP_SHARED, fd, 0) } else { libc::MAP_FAILED };
        libc::close(fd);
        if map == libc::MAP_FAILED {
            return None;
        }
        Pixels::Mapped { address: map, length }
    };
    if !rgb {
        return Some(mapped);
    }
    let mut rgba = Vec::with_capacity(pixels as usize * 4);
    for pixel in mapped.bytes().chunks_exact(3) {
        rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], u8::MAX]);
    }
    Some(Pixels::Owned(rgba))
}

/// Where the windows' sockets go: beside the server's own ([`set_dir`]).
static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// The server's socket directory, once at its start.
pub fn set_dir(dir: &Path) {
    let _ = DIR.set(dir.to_path_buf());
}

/// The socket path for window `handle` of this server, generation
/// `generation`, beside the server's own socket.
pub fn socket_path(handle: u32, generation: u32) -> PathBuf {
    DIR.get().cloned().unwrap_or_else(std::env::temp_dir).join(format!("embed-{}-{handle}-{generation}.sock", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(name: &str, text: &str, mods: u8) -> Key {
        Key { key: name.into(), code: String::new(), mods, text: text.into(), action: KeyAction::Press }
    }

    #[test]
    fn keys_take_the_engines_names() {
        assert_eq!(key_name(&key("Enter", "", 0)).as_deref(), Some("enter"));
        assert_eq!(key_name(&key("ArrowLeft", "", 0)).as_deref(), Some("left"));
        assert_eq!(key_name(&key("F12", "", 0)).as_deref(), Some("f12"));
        assert_eq!(key_name(&key("a", "A", mods::SHIFT)).as_deref(), Some("A"));
        assert_eq!(key_name(&key("l", "", mods::CTRL)).as_deref(), Some("l"));
        assert_eq!(key_name(&key("Unidentified", "", 0)), None);
    }

    #[test]
    fn a_frame_in_shared_memory_is_read_once_and_unlinked() {
        let name = format!("/zydra-embed-test-{}", std::process::id());
        let c_name = shm_name(&name).unwrap();
        let pixels: Vec<u8> = (0..2 * 3 * 4).map(|byte| byte as u8).collect();
        // SAFETY: creates, sizes and fills a test object through a mapping
        // (macOS's shared memory takes no write()).
        let make = |bytes: &[u8]| unsafe {
            let fd = libc::shm_open(c_name.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600);
            assert!(fd >= 0);
            assert_eq!(libc::ftruncate(fd, bytes.len() as libc::off_t), 0);
            let map = libc::mmap(std::ptr::null_mut(), bytes.len(), libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
            assert_ne!(map, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), map.cast::<u8>(), bytes.len());
            libc::munmap(map, bytes.len());
            libc::close(fd);
        };
        make(&pixels);
        let taken = take_shm(&name, 2, 3, false).unwrap();
        assert!(matches!(taken, Pixels::Mapped { .. }), "read where the app wrote it");
        assert_eq!(taken.bytes(), pixels);
        assert!(take_shm(&name, 2, 3, false).is_none(), "unlinked");
        assert!(take_shm("/a/b", 1, 1, false).is_none());
        // RGB rows come as RGBA.
        make(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(take_shm(&name, 2, 1, true).unwrap().bytes(), [1, 2, 3, 255, 4, 5, 6, 255]);
    }

    /// A hosted app at rest (terminal-browser on a page that does not
    /// move) draws nothing more. A client that attaches later (a detach and
    /// attach, a resurrect) holds no picture of its window: the last one
    /// goes again, whole, or the window stayed blank until the page moved
    /// or the terminal was resized (real Kitty, p46/KittyEd2 shots).
    #[test]
    fn the_last_picture_goes_again_whole_to_a_new_client() {
        let (events, received) = std::sync::mpsc::channel();
        let path = std::env::temp_dir().join(format!("zydra-embed-again-{}.sock", std::process::id()));
        let mut embed = Embed::listen(path.clone(), 3, &events).unwrap();
        let mut app = UnixStream::connect(&path).unwrap();
        app.write_all(b"{\"type\":\"join\"}\n").unwrap();
        let name = format!("/zydra-embed-again-{}", std::process::id());
        let c_name = shm_name(&name).unwrap();
        let pixels: Vec<u8> = (0..4 * 2 * 4).map(|byte| byte as u8 | 1).collect();
        // SAFETY: creates, sizes and fills a test object through a mapping.
        unsafe {
            let fd = libc::shm_open(c_name.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600);
            assert!(fd >= 0);
            assert_eq!(libc::ftruncate(fd, pixels.len() as libc::off_t), 0);
            let map = libc::mmap(std::ptr::null_mut(), pixels.len(), libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0);
            assert_ne!(map, libc::MAP_FAILED);
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), map.cast::<u8>(), pixels.len());
            libc::munmap(map, pixels.len());
            libc::close(fd);
        }
        app.write_all(format!("{{\"type\":\"frame\",\"shm\":\"{name}\",\"width\":4,\"height\":2}}\n").as_bytes()).unwrap();
        let frame = |received: &std::sync::mpsc::Receiver<Event>| loop {
            match received.recv_timeout(Duration::from_secs(2)) {
                Ok(Event::Embed(3, Report::Frame(frame))) => break Some(frame),
                Ok(_) => {}
                Err(_) => break None,
            }
        };
        let first = frame(&received).expect("the app's picture");
        assert!(first.keyframe);
        // The server sent it; the client went.
        embed.consumed();
        // A new client holds nothing; the app draws nothing more.
        embed.resend();
        let again = frame(&received).expect("the last picture again, with nothing new from the app");
        assert!(again.keyframe, "whole");
        assert_eq!((again.width, again.height), (4, 2));
        drop(app);
        let _ = std::fs::remove_file(&path);
    }
}
