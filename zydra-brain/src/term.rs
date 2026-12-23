// SPDX-License-Identifier: AGPL-3.0-only
//! The terminal: raw mode on the alternate screen, the mouse (SGR, in
//! pixels where the terminal reports them, mode 1016), focus reports, and
//! each picture as a Kitty graphics image covering the window. A terminal on
//! this computer that reads POSIX shared memory (Kitty, the local desktop's
//! windows) gets the raw rows there; others (the guest desktop's terminals)
//! get a PNG in the escape sequence.
//!
//! At start one batch of questions goes out and the answers are read until
//! the primary device attributes answer, which every terminal sends: the
//! text area and cell sizes in pixels, whether 1016 is there, the colours
//! (background, text, palette 0 to 7) and whether shared memory works.

use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use crate::scene::Palette;

/// How long the start's questions may take.
const ANSWER_WAIT: Duration = Duration::from_millis(800);
/// A direct transfer's chunk of base64 (the protocol's limit).
const CHUNK: usize = 4096;
/// The image number the shared-memory question uses.
const PROBE: u32 = 31;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Press(Button, f32, f32),
    Release(f32, f32),
    /// The pointer moved, a button held or not.
    Move(f32, f32, bool),
    Wheel(f32, f32, i32),
    Key(Key),
    Focus(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Escape,
    Up,
    Down,
    Left,
    Right,
    CtrlC,
}

/// What the start's questions found.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Answers {
    pub text_area: Option<(u32, u32)>,
    pub cell: Option<(u32, u32)>,
    pub pixel_mouse: bool,
    pub shm: bool,
    pub bg: Option<[u8; 3]>,
    pub fg: Option<[u8; 3]>,
    pub ansi: [Option<[u8; 3]>; 8],
    /// The device attributes came back: the rest is final.
    pub done: bool,
}

impl Answers {
    pub fn palette(&self) -> Palette {
        let mut palette = Palette::DARK;
        if let (Some(bg), Some(fg)) = (self.bg, self.fg) {
            palette.bg = bg;
            palette.fg = fg;
            for (slot, color) in palette.ansi.iter_mut().zip(self.ansi) {
                if let Some(color) = color {
                    *slot = color;
                }
            }
        }
        palette
    }
}

/// An `rgb:RRRR/GGGG/BBBB` colour (1 to 4 hex digits each).
fn parse_rgb(text: &str) -> Option<[u8; 3]> {
    let mut parts = text.strip_prefix("rgb:")?.split('/');
    let mut out = [0u8; 3];
    for slot in &mut out {
        let part = parts.next()?;
        let value = u32::from_str_radix(part, 16).ok()?;
        let max = (1u32 << (4 * part.len().clamp(1, 4))) - 1;
        *slot = (value * 255 / max) as u8;
    }
    Some(out)
}

/// Reads the answers in `bytes` (everything the terminal sent so far).
pub fn parse_answers(bytes: &[u8]) -> Answers {
    let mut answers = Answers::default();
    let text = String::from_utf8_lossy(bytes);
    let mut rest = text.as_ref();
    while let Some(at) = rest.find('\x1b') {
        rest = &rest[at + 1..];
        if let Some(csi) = rest.strip_prefix('[') {
            let end = csi.find(|c: char| ('\x40'..='\x7e').contains(&c)).unwrap_or(csi.len());
            let (body, last) = (&csi[..end], csi[end..].chars().next());
            match last {
                Some('t') => {
                    let numbers: Vec<u32> = body.split(';').filter_map(|n| n.parse().ok()).collect();
                    match numbers.as_slice() {
                        [4, h, w] => answers.text_area = Some((*w, *h)),
                        [6, h, w] => answers.cell = Some((*w, *h)),
                        _ => {}
                    }
                }
                Some('y') if body.starts_with("?1016;") => answers.pixel_mouse = matches!(body.trim_end_matches('$'), "?1016;1" | "?1016;2"),
                Some('c') if body.starts_with('?') => answers.done = true,
                _ => {}
            }
        } else if let Some(osc) = rest.strip_prefix(']') {
            let end = osc.find(['\x07', '\x1b']).unwrap_or(osc.len());
            let body = &osc[..end];
            if let Some(color) = body.strip_prefix("11;") {
                answers.bg = parse_rgb(color);
            } else if let Some(color) = body.strip_prefix("10;") {
                answers.fg = parse_rgb(color);
            } else if let Some(entry) = body.strip_prefix("4;")
                && let Some((index, color)) = entry.split_once(';')
                && let Ok(index) = index.parse::<usize>()
                && index < 8
            {
                answers.ansi[index] = parse_rgb(color);
            }
        } else if let Some(apc) = rest.strip_prefix("_G") {
            let end = apc.find('\x1b').unwrap_or(apc.len());
            if let Some((keys, message)) = apc[..end].split_once(';')
                && keys.split(',').any(|key| key == format!("i={PROBE}"))
            {
                answers.shm = message == "OK";
            }
        }
    }
    answers
}

/// Turns raw input bytes into inputs; keeps an unfinished sequence.
#[derive(Default)]
pub struct Parser {
    pending: Vec<u8>,
    /// Cell size, for terminals that report the mouse in cells.
    pub cell: (f32, f32),
    pub pixels: bool,
}

impl Parser {
    fn point(&self, x: u32, y: u32) -> (f32, f32) {
        if self.pixels {
            (x.saturating_sub(1) as f32, y.saturating_sub(1) as f32)
        } else {
            ((x.saturating_sub(1) as f32 + 0.5) * self.cell.0, (y.saturating_sub(1) as f32 + 0.5) * self.cell.1)
        }
    }

    /// The inputs in `bytes` after what was pending; `idle` says no more
    /// bytes came right after (a lone Escape is the key).
    pub fn feed(&mut self, bytes: &[u8], idle: bool) -> Vec<Input> {
        self.pending.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut at = 0;
        let data = std::mem::take(&mut self.pending);
        while at < data.len() {
            let rest = &data[at..];
            match rest[0] {
                0x1b => {
                    let Some(&kind) = rest.get(1) else {
                        if idle {
                            out.push(Input::Key(Key::Escape));
                            at += 1;
                            continue;
                        }
                        break;
                    };
                    match kind {
                        b'[' | b'O' => {
                            let Some(end) = rest[2..].iter().position(|b| (0x40..=0x7e).contains(b)) else { break };
                            let body = &rest[2..2 + end];
                            let last = rest[2 + end];
                            at += 3 + end;
                            if let Some(input) = self.sequence(kind, body, last) {
                                out.push(input);
                            }
                        }
                        // A late answer (OSC or APC): skip to its end.
                        b']' | b'_' | b'P' => {
                            let end = rest.windows(2).position(|pair| pair == b"\x1b\\").map(|end| end + 2).or_else(|| rest.iter().position(|b| *b == 0x07).map(|end| end + 1));
                            let Some(end) = end else { break };
                            at += end;
                        }
                        _ => {
                            // Alt and a key: the key.
                            at += 1;
                        }
                    }
                }
                b'\r' | b'\n' => {
                    out.push(Input::Key(Key::Enter));
                    at += 1;
                }
                0x03 => {
                    out.push(Input::Key(Key::CtrlC));
                    at += 1;
                }
                _ => {
                    let len = match rest[0] {
                        0x00..=0x7f => 1,
                        0xc0..=0xdf => 2,
                        0xe0..=0xef => 3,
                        _ => 4,
                    };
                    if rest.len() < len {
                        break;
                    }
                    if let Some(char) = std::str::from_utf8(&rest[..len]).ok().and_then(|s| s.chars().next()).filter(|c| !c.is_control()) {
                        out.push(Input::Key(Key::Char(char)));
                    }
                    at += len;
                }
            }
        }
        self.pending = data[at..].to_vec();
        out
    }

    fn sequence(&self, kind: u8, body: &[u8], last: u8) -> Option<Input> {
        let body = std::str::from_utf8(body).ok()?;
        match (kind, last) {
            (b'[', b'M' | b'm') if body.starts_with('<') => {
                let numbers: Vec<u32> = body[1..].split(';').filter_map(|n| n.parse().ok()).collect();
                let [code, x, y] = numbers[..] else { return None };
                let (x, y) = self.point(x, y);
                let button = code & 3;
                if code & 64 != 0 {
                    return Some(Input::Wheel(x, y, if button == 0 { 1 } else { -1 }));
                }
                if code & 32 != 0 {
                    return Some(Input::Move(x, y, button != 3));
                }
                if last == b'm' {
                    return Some(Input::Release(x, y));
                }
                Some(Input::Press(
                    match button {
                        0 => Button::Left,
                        1 => Button::Middle,
                        2 => Button::Right,
                        _ => return Some(Input::Release(x, y)),
                    },
                    x,
                    y,
                ))
            }
            (b'[', b'I') if body.is_empty() => Some(Input::Focus(true)),
            (b'[', b'O') if body.is_empty() => Some(Input::Focus(false)),
            (_, b'A') => Some(Input::Key(Key::Up)),
            (_, b'B') => Some(Input::Key(Key::Down)),
            (_, b'C') => Some(Input::Key(Key::Right)),
            (_, b'D') => Some(Input::Key(Key::Left)),
            _ => None,
        }
    }
}

pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8) | u32::from(*chunk.get(2).unwrap_or(&0));
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            out.push(if index <= chunk.len() { TABLE[(n >> shift & 63) as usize] as char } else { '=' });
        }
    }
    out
}

/// Writes `bytes` to the POSIX shared memory object `name` (made new).
fn shm_write(name: &str, bytes: &[u8]) -> io::Result<()> {
    let c_name = std::ffi::CString::new(name).map_err(io::Error::other)?;
    // SAFETY: a valid C string; the descriptor is closed below.
    let fd = unsafe { libc::shm_open(c_name.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is ours from here.
    let mut file = unsafe { <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd) };
    let written = file.write_all(bytes);
    if written.is_err() {
        // SAFETY: the name is ours.
        unsafe { libc::shm_unlink(c_name.as_ptr()) };
    }
    written
}

fn shm_unlink(name: &str) {
    if let Ok(c_name) = std::ffi::CString::new(name) {
        // SAFETY: a valid C string.
        unsafe { libc::shm_unlink(c_name.as_ptr()) };
    }
}

/// The picture as a PNG: fast, filtered for flat dark areas.
pub fn png(rgb: &[u8], width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 8);
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_filter(png::Filter::Up);
    if let Ok(mut writer) = encoder.write_header() {
        let _ = writer.write_image_data(rgb);
    }
    out
}

pub struct Term {
    saved: libc::termios,
    pub answers: Answers,
    parser: Parser,
    image: u32,
    serial: u64,
    pub sent_bytes: usize,
}

/// The terminal's title goes on its stack (XTWINOPS 22) before Brain names
/// the window, and comes back off it (23) at the end, so the shell Brain ran
/// in is not left titled Brain.
const SETUP: &str = "\x1b[22;0t\x1b]2;Brain\x1b\\\x1b[?1049h\x1b[?25l\x1b[2J\x1b[?1000h\x1b[?1002h\x1b[?1003h\x1b[?1006h\x1b[?1004h";
const RESET: &str = "\x1b_Ga=d,d=A,q=2\x1b\\\x1b[?1016l\x1b[?1004l\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?25h\x1b[?1049l\x1b[23;0t";

/// The modes to give back, and whether Brain has the terminal: what a
/// signal or a panic restores, since neither drops [`Term`] (the release
/// build aborts on a panic).
static SAVED: AtomicPtr<libc::termios> = AtomicPtr::new(std::ptr::null_mut());
static TAKEN: AtomicBool = AtomicBool::new(false);
/// Ends an escape sequence a signal cut in half (a picture on its way).
const END: &str = "\x1b\\";

/// Gives the terminal back if Brain has it: the screen, then the modes.
/// Only async-signal-safe calls, so a signal's handler may run it.
fn give_back() {
    if !TAKEN.swap(false, Ordering::SeqCst) {
        return;
    }
    for bytes in [END.as_bytes(), RESET.as_bytes()] {
        // SAFETY: writes a constant to stdout.
        unsafe { libc::write(libc::STDOUT_FILENO, bytes.as_ptr().cast(), bytes.len()) };
    }
    let saved = SAVED.load(Ordering::SeqCst);
    if !saved.is_null() {
        // SAFETY: SAVED points to a termios that is never freed.
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, saved) };
    }
}

extern "C" fn on_signal(signal: libc::c_int) {
    give_back();
    // SAFETY: ends the process by the signal, as without a handler.
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// The ways out that drop nothing: the signals that end Brain, and a panic.
fn watch() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for signal in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGQUIT] {
            // SAFETY: the handler makes only async-signal-safe calls.
            unsafe { libc::signal(signal, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        }
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            give_back();
            previous(info);
        }));
    });
}

impl Term {
    /// Raw mode, the alternate screen, the mouse, then the questions.
    pub fn open() -> io::Result<Self> {
        let fd = io::stdin().as_raw_fd();
        // SAFETY: termios is plain data.
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: fd is stdin; saved is valid.
        if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "zydra brain draws in a terminal: stdin is not one"));
        }
        // Kept for the process's life: a handler may read it at any time.
        SAVED.store(Box::into_raw(Box::new(saved)), Ordering::SeqCst);
        watch();
        TAKEN.store(true, Ordering::SeqCst);
        let mut raw = saved;
        // SAFETY: raw is valid.
        unsafe { libc::cfmakeraw(&mut raw) };
        // SAFETY: as above.
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
        let mut term = Self { saved, answers: Answers::default(), parser: Parser::default(), image: 0, serial: 0, sent_bytes: 0 };
        term.write(SETUP.as_bytes())?;
        term.ask()?;
        let cell = term.cell();
        term.parser.cell = (cell.0 as f32, cell.1 as f32);
        term.parser.pixels = term.answers.pixel_mouse;
        if term.answers.pixel_mouse {
            term.write(b"\x1b[?1016h")?;
        }
        Ok(term)
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut out = io::stdout().lock();
        out.write_all(bytes)?;
        out.flush()
    }

    fn ask(&mut self) -> io::Result<()> {
        let probe = format!("/zydra-brain-probe-{}", std::process::id());
        let shm = shm_write(&probe, &[0, 0, 0]).is_ok();
        let mut questions = String::from("\x1b[14t\x1b[16t\x1b[?1016$p\x1b]11;?\x1b\\\x1b]10;?\x1b\\");
        for index in 0..8 {
            questions += &format!("\x1b]4;{index};?\x1b\\");
        }
        if shm {
            questions += &format!("\x1b_Gi={PROBE},s=1,v=1,a=q,t=s,f=24,S=3;{}\x1b\\", base64(probe.as_bytes()));
        }
        questions += "\x1b[c";
        self.write(questions.as_bytes())?;
        let deadline = Instant::now() + ANSWER_WAIT;
        let mut got = Vec::new();
        while Instant::now() < deadline {
            let bytes = read_some(deadline.saturating_duration_since(Instant::now()))?;
            got.extend_from_slice(&bytes);
            self.answers = parse_answers(&got);
            if self.answers.done {
                break;
            }
        }
        shm_unlink(&probe);
        Ok(())
    }

    /// The cell size in pixels: asked, else from the window size, else
    /// the owner's Kitty's (13 by 29).
    fn cell(&self) -> (u32, u32) {
        if let Some(cell) = self.answers.cell.filter(|cell| cell.0 > 0 && cell.1 > 0) {
            return cell;
        }
        let size = self.size_raw();
        if size.width > 0 && size.cols > 0 {
            return (size.width / u32::from(size.cols), size.height / u32::from(size.rows.max(1)));
        }
        (13, 29)
    }

    fn size_raw(&self) -> Size {
        // SAFETY: winsize is plain data.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: stdout's fd and a valid pointer.
        unsafe { libc::ioctl(io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
        Size { cols: ws.ws_col, rows: ws.ws_row, width: u32::from(ws.ws_xpixel), height: u32::from(ws.ws_ypixel) }
    }

    /// The window: cells and pixels (from the cell size when the terminal
    /// leaves the pixels out).
    pub fn size(&self) -> Size {
        let mut size = self.size_raw();
        if size.width == 0 || size.height == 0 {
            let cell = self.cell();
            size.width = u32::from(size.cols) * cell.0;
            size.height = u32::from(size.rows) * cell.1;
        }
        size
    }

    /// Waits up to `wait` for input.
    pub fn input(&mut self, wait: Duration) -> io::Result<Vec<Input>> {
        let bytes = read_some(wait)?;
        if bytes.is_empty() && self.parser.pending.is_empty() {
            return Ok(Vec::new());
        }
        // A lone Escape: nothing followed within 25 ms.
        let idle = bytes.last() != Some(&0x1b) || read_ready(Duration::from_millis(25)).map(|ready| !ready)?;
        Ok(self.parser.feed(&bytes, idle))
    }

    /// Shows `rgb` (width by height) over the whole window.
    pub fn show(&mut self, rgb: &[u8], width: u32, height: u32) -> io::Result<()> {
        let old = self.image;
        self.image = if old == 1 { 2 } else { 1 };
        let id = self.image;
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(b"\x1b[H");
        self.serial += 1;
        let name = format!("/zydra-brain-{}-{}", std::process::id(), self.serial);
        if self.answers.shm && shm_write(&name, rgb).is_ok() {
            out.extend_from_slice(format!("\x1b_Ga=T,f=24,t=s,s={width},v={height},S={},i={id},p=1,C=1,q=2;{}\x1b\\", rgb.len(), base64(name.as_bytes())).as_bytes());
        } else {
            let encoded = base64(&png(rgb, width, height));
            let chunks: Vec<&[u8]> = encoded.as_bytes().chunks(CHUNK).collect();
            for (index, chunk) in chunks.iter().enumerate() {
                let more = u8::from(index + 1 < chunks.len());
                if index == 0 {
                    out.extend_from_slice(format!("\x1b_Ga=T,f=100,s={width},v={height},i={id},p=1,C=1,q=2,m={more};").as_bytes());
                } else {
                    out.extend_from_slice(format!("\x1b_Gm={more};").as_bytes());
                }
                out.extend_from_slice(chunk);
                out.extend_from_slice(b"\x1b\\");
            }
        }
        if old != 0 {
            out.extend_from_slice(format!("\x1b_Ga=d,d=I,i={old},q=2\x1b\\").as_bytes());
        }
        self.sent_bytes += out.len();
        self.write(&out)
    }

    /// Hands the terminal to another program for a while.
    pub fn suspend(&mut self) {
        self.image = 0;
        give_back();
    }

    pub fn resume(&mut self) -> io::Result<()> {
        TAKEN.store(true, Ordering::SeqCst);
        let mut raw = self.saved;
        // SAFETY: valid termios on stdin.
        unsafe {
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(io::stdin().as_raw_fd(), libc::TCSANOW, &raw);
        }
        self.write(SETUP.as_bytes())?;
        if self.answers.pixel_mouse {
            self.write(b"\x1b[?1016h")?;
        }
        Ok(())
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        give_back();
    }
}

fn read_ready(wait: Duration) -> io::Result<bool> {
    let mut fds = libc::pollfd { fd: io::stdin().as_raw_fd(), events: libc::POLLIN, revents: 0 };
    let millis = i32::try_from(wait.as_millis()).unwrap_or(i32::MAX);
    // SAFETY: one valid pollfd.
    let ready = unsafe { libc::poll(&mut fds, 1, millis) };
    if ready < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted { Ok(false) } else { Err(error) };
    }
    if fds.revents & (libc::POLLHUP | libc::POLLERR) != 0 && fds.revents & libc::POLLIN == 0 {
        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the terminal went"));
    }
    Ok(ready > 0)
}

/// What stdin has within `wait` (empty when nothing came).
fn read_some(wait: Duration) -> io::Result<Vec<u8>> {
    if !read_ready(wait)? {
        return Ok(Vec::new());
    }
    let mut buffer = [0u8; 4096];
    // SAFETY: a valid buffer of that length.
    let read = unsafe { libc::read(io::stdin().as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
    match read {
        0 => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the terminal went")),
        n if n < 0 => {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted { Ok(Vec::new()) } else { Err(error) }
        }
        n => Ok(buffer[..n as usize].to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kitty's answers to the start's questions.
    #[test]
    fn the_terminals_answers_are_read() {
        let answers = parse_answers(b"\x1b[4;1073;1911t\x1b[6;29;13t\x1b[?1016;2$y\x1b]11;rgb:1616/1a1a/2424\x1b\\\x1b]10;rgb:e1/e5/ef\x07\x1b]4;5;rgb:9a9a/6d6d/cdcd\x1b\\\x1b_Gi=31;OK\x1b\\\x1b[?62;c");
        assert_eq!(answers.text_area, Some((1911, 1073)));
        assert_eq!(answers.cell, Some((13, 29)));
        assert!(answers.pixel_mouse && answers.shm && answers.done);
        let palette = answers.palette();
        assert_eq!((palette.bg, palette.fg, palette.ansi[5]), ([0x16, 0x1a, 0x24], [0xe1, 0xe5, 0xef], [0x9a, 0x6d, 0xcd]));
        assert_eq!(palette.ansi[4], Palette::DARK.ansi[4], "unanswered entries keep the desktop's");
        let none = parse_answers(b"\x1b[?1016;0$y\x1b_Gi=31;ENOTSUP:only direct transfers are supported\x1b\\\x1b[?1;2c");
        assert!(!none.pixel_mouse && !none.shm && none.done);
        assert_eq!(none.palette(), Palette::DARK);
    }

    /// Mouse reports in pixels or cells, keys, focus, a lone Escape and a
    /// sequence split across reads.
    #[test]
    fn input_is_parsed() {
        let mut parser = Parser { pixels: true, cell: (13.0, 29.0), ..Parser::default() };
        assert_eq!(
            parser.feed(b"\x1b[<0;101;51M\x1b[<32;111;61M\x1b[<0;111;61m\x1b[<35;5;6M\x1b[<64;5;6M\x1b[<65;5;6Mq\r\x1b[A\x1b[I\x03", true),
            vec![
                Input::Press(Button::Left, 100.0, 50.0),
                Input::Move(110.0, 60.0, true),
                Input::Release(110.0, 60.0),
                Input::Move(4.0, 5.0, false),
                Input::Wheel(4.0, 5.0, 1),
                Input::Wheel(4.0, 5.0, -1),
                Input::Key(Key::Char('q')),
                Input::Key(Key::Enter),
                Input::Key(Key::Up),
                Input::Focus(true),
                Input::Key(Key::CtrlC),
            ]
        );
        assert_eq!(parser.feed(b"\x1b[<0;10", false), vec![]);
        assert_eq!(parser.feed(b";20M", false), vec![Input::Press(Button::Left, 9.0, 19.0)]);
        assert_eq!(parser.feed(b"\x1b", false), vec![]);
        assert_eq!(parser.feed(b"", true), vec![Input::Key(Key::Escape)]);
        assert_eq!(parser.feed(b"\x1b]11;rgb:0/0/0\x1b\\x", true), vec![Input::Key(Key::Char('x'))]);
        parser.pixels = false;
        assert_eq!(parser.feed(b"\x1b[<35;2;3M", true), vec![Input::Move(19.5, 72.5, false)]);
    }

    /// The process the next test runs in a terminal of its own.
    #[test]
    #[ignore = "run by a_signal_and_a_panic_give_the_terminal_back"]
    fn takes_the_terminal() {
        let term = Term::open().expect("a terminal");
        if std::env::var_os("BRAIN_PANICS").is_some() {
            // As the release build does: no unwinding, so no drop.
            std::panic::catch_unwind(|| panic!("brain broke")).unwrap_err();
            std::process::abort();
        }
        std::thread::sleep(Duration::from_secs(60));
        drop(term);
    }

    #[test]
    fn a_signal_and_a_panic_give_the_terminal_back() {
        use std::io::Read;
        use std::os::fd::{FromRawFd, OwnedFd};
        use std::os::unix::process::ExitStatusExt;
        for signal in [Some(libc::SIGTERM), Some(libc::SIGHUP), Some(libc::SIGINT), None] {
            let (mut near, mut far) = (0, 0);
            // SAFETY: openpty fills two descriptors, owned from here.
            let (near, far) = unsafe {
                assert_eq!(libc::openpty(&mut near, &mut far, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), 0);
                (OwnedFd::from_raw_fd(near), OwnedFd::from_raw_fd(far))
            };
            let modes = || {
                // SAFETY: termios is plain data, filled from the terminal.
                unsafe {
                    let mut modes: libc::termios = std::mem::zeroed();
                    assert_eq!(libc::tcgetattr(far.as_raw_fd(), &mut modes), 0);
                    (modes.c_lflag, modes.c_iflag, modes.c_oflag)
                }
            };
            let before = modes();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "term::tests::takes_the_terminal", "--ignored", "--nocapture"])
                .envs(signal.is_none().then_some(("BRAIN_PANICS", "1")))
                .stdin(far.try_clone().unwrap())
                .stdout(far.try_clone().unwrap())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let mut screen = std::fs::File::from(near);
            let mut wrote = Vec::new();
            let mut read_until = |mark: &[u8]| {
                let mut buffer = [0; 4096];
                while !wrote.windows(mark.len()).any(|window| window == mark) {
                    let read = screen.read(&mut buffer).expect("what it writes");
                    wrote.extend_from_slice(&buffer[..read]);
                }
            };
            read_until(b"\x1b[?1004h");
            if let Some(signal) = signal {
                assert_ne!(modes(), before, "raw while it runs");
                // SAFETY: the child just started.
                unsafe { libc::kill(child.id() as libc::pid_t, signal) };
            }
            read_until(b"\x1b[?1049l\x1b[23;0t");
            let status = child.wait().unwrap();
            assert_eq!(status.signal(), Some(signal.unwrap_or(libc::SIGABRT)));
            assert_eq!(modes(), before, "the shell's modes are back after {signal:?}");
        }
    }

    #[test]
    fn base64_matches_the_standard() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"/zydra-brain-1"), "L3p5ZHJhLWJyYWluLTE=");
    }
}
