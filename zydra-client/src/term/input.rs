// SPDX-License-Identifier: AGPL-3.0-only
//! The VT input parser, one for every OS. Ported from the guest's
//! `terminal/input.rs` (`decode_input_event`, `kitty_key_event`,
//! `parse_sgr_mouse`, bracketed paste, `option_chords`), which decodes these
//! same terminals' bytes for `ssh zydra.sh`, and extended with what a viewer
//! needs: SGR pixel mouse (1016), focus, synthesized releases on legacy
//! terminals, and dropping terminal replies.
//!
//! Bytes go in as they arrive, split anywhere. Keys come out as
//! `zydra_proto` keys with the web's names (`keymap.rs`). Terminal replies
//! (DCS, OSC, APC, PM and SOS strings, `CSI ?` reports, window and position
//! reports) are dropped: a reply that arrives after the probe gave up never
//! becomes a key, nor does the rest of one cut off by the escape timeout or
//! by `MAX_SEQUENCE`. A Kitty graphics reply goes to the hook the app
//! registered ([`on_graphics_reply`]: the Kitty presenter's fence).

use std::time::Duration;

use zydra_proto::input::{Button, Key, KeyAction, PointerAction, mods};
use zydra_proto::validate::MAX_TEXT;

use super::keymap::{self, Decoded, KittyKey};

/// Where Kitty graphics replies go (the body of `ESC _ G ... ESC \`).
static GRAPHICS_REPLY: std::sync::OnceLock<fn(&[u8])> = std::sync::OnceLock::new();

/// Sends every Kitty graphics reply the parser reads to `hook` from now
/// on (the first hook registered stays).
pub fn on_graphics_reply(hook: fn(&[u8])) {
    let _ = GRAPHICS_REPLY.set(hook);
}

/// How long a lone ESC waits for the rest of a sequence before it is the
/// Escape key (`Parser::flush`). Under the Kitty keyboard protocol Escape
/// is `CSI 27 u` and nothing waits.
pub const ESCAPE_TIMEOUT: Duration = Duration::from_millis(50);

/// After a reply was cut off, how long its rest may take to come before
/// input is typed again (`Parser::timeout`).
pub const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

/// The longest escape sequence the parser waits for; longer ones are
/// dropped. The guest's `MAX_INPUT_SEQUENCE`.
pub const MAX_SEQUENCE: usize = 4096;

/// A bracketed paste longer than this goes out in pieces before it ends,
/// so the parser never holds more than about this much of it.
const PASTE_HOLD: usize = 4 * MAX_TEXT;

const PASTE_END: &[u8] = b"\x1b[201~";

/// A terminal cell, 0-based, and with pixel mouse reports (DEC 1016) the
/// pixel in the terminal's text area, 0-based.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Pos {
    pub col: u16,
    pub row: u16,
    pub pixel: Option<(u32, u32)>,
}

/// A press, release or move of the pointer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Mouse {
    pub pos: Pos,
    /// The button pressed or released, or held during a move; `None` for a
    /// move with no button held.
    pub button: Button,
    pub action: PointerAction,
    /// `zydra_proto::input::mods` bits.
    pub mods: u8,
}

/// One wheel notch: one row, positive `dy` toward older content (up),
/// positive `dx` to the right, as `zydra_proto::input::Scroll` counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Wheel {
    pub pos: Pos,
    pub dx: i16,
    pub dy: i16,
    pub mods: u8,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Key(Key),
    /// An IME commit (`paste` false) or a bracketed paste (`paste` true),
    /// cleaned for the protocol (control characters but tab and line feed
    /// removed, line ends as line feeds) and split at `MAX_TEXT` bytes.
    Text { text: String, paste: bool },
    Mouse(Mouse),
    Wheel(Wheel),
    /// DEC 1004: the terminal gained (`true`) or lost focus.
    Focus(bool),
}

/// One lexical unit of terminal input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Token<'a> {
    Char(char),
    /// A C0 control or DEL, not ESC.
    Control(u8),
    /// A lone ESC (after `ESCAPE_TIMEOUT`), or the first of two.
    Escape,
    /// ESC and a character: the legacy Alt encoding.
    Alt(char),
    AltControl(u8),
    Csi { private: u8, params: &'a str, intermediates: &'a [u8], final_byte: u8 },
    Ss3 { params: &'a str, final_byte: u8 },
    /// An X10 mouse report, `CSI M` and three bytes.
    X10([u8; 3]),
    /// A DCS, OSC, APC, PM or SOS string (`introducer` is P, ], _, ^ or X),
    /// without its terminator: always a terminal reply.
    Str { introducer: u8, body: &'a [u8] },
    /// `CSI 200 ~`.
    PasteStart,
    /// Bytes that cannot be input: invalid UTF-8, a malformed or overlong
    /// sequence.
    Drop,
    /// A reply cut off unfinished: dropped, and so is its rest.
    Cut(Drain),
}

/// The rest of a sequence cut off unfinished, dropped as it arrives.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Drain {
    /// Of a CSI or SS3: parameter and intermediate bytes, then its final
    /// byte.
    Csi,
    /// Of a control string: up to ST, or BEL after an OSC.
    Str { osc: bool },
}

impl Drain {
    /// How much of `bytes` belongs to the rest, and whether it ended. Not
    /// ended, all of `bytes` belongs to it but an ESC at the end, which may
    /// start ST.
    fn skip(self, bytes: &[u8]) -> (usize, bool) {
        match self {
            Self::Csi => match bytes.iter().position(|byte| !(0x20..=0x3f).contains(byte)) {
                Some(index) if (0x40..=0x7e).contains(&bytes[index]) => (index + 1, true),
                // Not part of a CSI: input again.
                Some(index) => (index, true),
                None => (bytes.len(), false),
            },
            Self::Str { osc } => {
                for (index, byte) in bytes.iter().enumerate() {
                    match byte {
                        0x07 if osc => return (index + 1, true),
                        0x1b => {
                            return match bytes.get(index + 1) {
                                Some(b'\\') => (index + 2, true),
                                Some(_) => (index, true),
                                None => (index, false),
                            };
                        }
                        _ => {}
                    }
                }
                (bytes.len(), false)
            }
        }
    }
}

/// The next token of `bytes` and its length. `None` when `bytes` may be the
/// start of a longer sequence; with `flush` (no more bytes came within
/// `ESCAPE_TIMEOUT`) a lone ESC is Escape, ESC and an introducer is that
/// Alt key, and a longer partial sequence is a cut-off reply.
pub(super) fn next_token(bytes: &[u8], flush: bool) -> Option<(Token<'_>, usize)> {
    let first = *bytes.first()?;
    if first != 0x1b {
        if first < 0x20 || first == 0x7f {
            return Some((Token::Control(first), 1));
        }
        return Some(match utf8(bytes, 0, flush)? {
            Ok((character, length)) => (Token::Char(character), length),
            Err(length) => (Token::Drop, length),
        });
    }
    let Some(&second) = bytes.get(1) else {
        return flush.then_some((Token::Escape, 1));
    };
    match second {
        b'[' => csi(bytes, flush),
        b'O' => ss3(bytes, flush),
        b'P' | b']' | b'_' | b'^' | b'X' => string(bytes, flush),
        0x1b => Some((Token::Escape, 1)),
        0x00..=0x1f | 0x7f => Some((Token::AltControl(second), 2)),
        _ => Some(match utf8(bytes, 1, flush)? {
            Ok((character, length)) => (Token::Alt(character), length),
            Err(length) => (Token::Drop, length),
        }),
    }
}

/// The UTF-8 character at `at`: its end, or the length to drop.
fn utf8(bytes: &[u8], at: usize, flush: bool) -> Option<Result<(char, usize), usize>> {
    let width = match bytes[at] {
        0x00..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return Some(Err(at + 1)),
    };
    let Some(encoded) = bytes.get(at..at + width) else {
        return flush.then_some(Err(bytes.len()));
    };
    Some(match std::str::from_utf8(encoded) {
        Ok(text) => Ok((text.chars().next().expect("one character"), at + width)),
        Err(_) => Err(at + 1),
    })
}

/// A sequence with no end yet; cut off, `drain` drops its rest.
fn incomplete(bytes: &[u8], flush: bool, drain: Option<Drain>) -> Option<(Token<'_>, usize)> {
    let cut = drain.map_or(Token::Drop, Token::Cut);
    if bytes.len() > MAX_SEQUENCE {
        Some((cut, bytes.len()))
    } else if flush {
        Some(if bytes.len() == 2 { (Token::Alt(char::from(bytes[1])), 2) } else { (cut, bytes.len()) })
    } else {
        None
    }
}

fn csi(bytes: &[u8], flush: bool) -> Option<(Token<'_>, usize)> {
    let mut index = 2;
    let private = match bytes.get(2) {
        Some(&marker @ b'<'..=b'?') => {
            index = 3;
            marker
        }
        _ => 0,
    };
    let params_start = index;
    // SGR mouse reports (`CSI <`) carry negative pixels once a held pointer
    // leaves the window (Kitty, Ghostty, foot): the `-` is part of them.
    let param = |byte: u8| (0x30..=0x3f).contains(&byte) || private == b'<' && byte == b'-';
    while bytes.get(index).is_some_and(|byte| param(*byte)) {
        index += 1;
    }
    let params_end = index;
    while bytes.get(index).is_some_and(|byte| (0x20..=0x2f).contains(byte)) {
        index += 1;
    }
    let Some(&final_byte) = bytes.get(index) else {
        return incomplete(bytes, flush, Some(Drain::Csi));
    };
    if !(0x40..=0x7e).contains(&final_byte) {
        return Some((Token::Drop, index));
    }
    let params = std::str::from_utf8(&bytes[params_start..params_end]).expect("ASCII parameters");
    let intermediates = &bytes[params_end..index];
    if final_byte == b'M' && private == 0 && params.is_empty() && intermediates.is_empty() {
        return match bytes.get(index + 1..index + 4) {
            Some(report) => Some((Token::X10([report[0], report[1], report[2]]), index + 4)),
            None => incomplete(bytes, flush, None),
        };
    }
    if private == 0 && params == "200" && intermediates.is_empty() && final_byte == b'~' {
        return Some((Token::PasteStart, index + 1));
    }
    Some((Token::Csi { private, params, intermediates, final_byte }, index + 1))
}

fn ss3(bytes: &[u8], flush: bool) -> Option<(Token<'_>, usize)> {
    let mut index = 2;
    while bytes.get(index).is_some_and(u8::is_ascii_digit) {
        index += 1;
    }
    match bytes.get(index) {
        None => incomplete(bytes, flush, Some(Drain::Csi)),
        Some(&final_byte) if (0x40..=0x7e).contains(&final_byte) => {
            let params = std::str::from_utf8(&bytes[2..index]).expect("ASCII digits");
            Some((Token::Ss3 { params, final_byte }, index + 1))
        }
        Some(_) => Some((Token::Drop, index)),
    }
}

/// A control string, ended by ST (`ESC \`), by BEL for OSC, or cut short by
/// an ESC that starts something else.
fn string(bytes: &[u8], flush: bool) -> Option<(Token<'_>, usize)> {
    let introducer = bytes[1];
    let mut index = 2;
    while index < bytes.len() {
        match bytes[index] {
            0x07 if introducer == b']' => {
                return Some((Token::Str { introducer, body: &bytes[2..index] }, index + 1));
            }
            0x1b => match bytes.get(index + 1) {
                Some(b'\\') => return Some((Token::Str { introducer, body: &bytes[2..index] }, index + 2)),
                Some(_) => return Some((Token::Str { introducer, body: &bytes[2..index] }, index)),
                None => break,
            },
            _ => index += 1,
        }
    }
    incomplete(bytes, flush, Some(Drain::Str { osc: introducer == b']' }))
}

/// The VT input parser. Feed it every byte the stdin reader hands over once
/// the probe is done; it keeps a partial sequence and an open bracketed
/// paste across reads.
#[derive(Debug, Default)]
pub struct Parser {
    pending: Vec<u8>,
    /// An open bracketed paste, raw.
    paste: Option<Vec<u8>>,
    /// The Kitty keyboard flags in effect: with event types (2) the terminal
    /// reports releases, otherwise the parser synthesizes them.
    kitty_flags: u16,
    /// With pixel mouse reports: the cell size in pixels.
    pixel_cell: Option<(u16, u16)>,
    option_chords: bool,
    /// Keys pressed and not yet released, by Kitty code point: a release
    /// repeats its press, as the web app's keyup does.
    held: Vec<(u32, Key)>,
    /// The button of the last X10 press (an X10 release does not say).
    x10_button: Button,
    /// The rest of a cut-off reply is being dropped.
    draining: Option<Drain>,
}

/// Keys the parser remembers as held at most.
const MAX_HELD: usize = 32;

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// The Kitty keyboard flags the terminal applies (after the client
    /// pushed them, or from a `CSI ? flags u` reply, which also sets them).
    pub fn set_kitty_flags(&mut self, flags: u16) {
        self.kitty_flags = flags;
    }

    pub fn kitty_flags(&self) -> u16 {
        self.kitty_flags
    }

    /// Pixel mouse reports (DEC 1016) are on, with this cell size in
    /// pixels; `None` for cell reports.
    pub fn set_pixel_mouse(&mut self, cell: Option<(u16, u16)>) {
        self.pixel_cell = cell.filter(|(width, height)| *width > 0 && *height > 0);
    }

    /// Mac Option characters stand for Alt chords (iTerm2 and terminals that
    /// name nobody, `Terminal::option_characters`).
    pub fn set_option_chords(&mut self, enabled: bool) {
        self.option_chords = enabled;
    }

    /// How long to wait for more bytes before calling `flush`:
    /// `ESCAPE_TIMEOUT` while a sequence waits for its end, `DRAIN_TIMEOUT`
    /// while the rest of a cut-off reply is dropped, `None` while nothing
    /// waits. An open paste waits for its end and is never flushed.
    pub fn timeout(&self) -> Option<Duration> {
        if self.paste.is_some() {
            None
        } else if self.draining.is_some() {
            Some(DRAIN_TIMEOUT)
        } else if !self.pending.is_empty() {
            Some(ESCAPE_TIMEOUT)
        } else {
            None
        }
    }

    /// Decodes `bytes`, appending events to `out`.
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Event>) {
        self.pending.extend_from_slice(bytes);
        self.drain(false, out);
    }

    /// No byte came within `timeout`: a lone ESC is Escape, a partial
    /// sequence is resolved or cut off, and the rest of a cut-off reply is
    /// over (an ESC that might have started its ST goes with it).
    pub fn flush(&mut self, out: &mut Vec<Event>) {
        if self.draining.take().is_some() {
            self.pending.clear();
            return;
        }
        self.drain(true, out);
    }

    fn drain(&mut self, flush: bool, out: &mut Vec<Event>) {
        let mut buffer = std::mem::take(&mut self.pending);
        let mut start = 0;
        loop {
            if self.paste.is_some() {
                match self.paste_feed(&buffer[start..], out) {
                    Some(consumed) => start += consumed,
                    None => {
                        start = buffer.len();
                        break;
                    }
                }
            }
            let (consumed, paste) = self.tokens(&buffer[start..], flush, out);
            start += consumed;
            if !paste {
                break;
            }
            self.paste = Some(Vec::new());
        }
        buffer.drain(..start);
        self.pending = buffer;
    }

    /// Decodes tokens until the bytes run out, a sequence is incomplete or a
    /// paste starts, dropping the rest of a cut-off reply on the way.
    /// Returns the bytes consumed and whether a paste started.
    fn tokens(&mut self, bytes: &[u8], flush: bool, out: &mut Vec<Event>) -> (usize, bool) {
        let mut tokens = Vec::new();
        let mut offset = 0;
        let mut paste = false;
        loop {
            if let Some(drain) = self.draining {
                let (length, ended) = drain.skip(&bytes[offset..]);
                offset += length;
                if !ended {
                    break;
                }
                self.draining = None;
            }
            let Some((token, length)) = next_token(&bytes[offset..], flush) else { break };
            offset += length;
            match token {
                Token::PasteStart => {
                    paste = true;
                    break;
                }
                Token::Cut(drain) => self.draining = Some(drain),
                token => tokens.push(token),
            }
        }
        let is_char = |index: Option<usize>| {
            index.and_then(|index| tokens.get(index)).is_some_and(|token| matches!(token, Token::Char(_)))
        };
        for (index, token) in tokens.iter().enumerate() {
            match *token {
                Token::Char(character) => {
                    // A Mac Option character alone in its read is an Alt
                    // chord; next to other text it is typed or pasted text.
                    let option = self.option_chords && !is_char(index.checked_sub(1)) && !is_char(Some(index + 1));
                    let key = match keymap::mac_option_key(character).filter(|_| option) {
                        Some(key) => keymap::legacy_char(key, true),
                        None => keymap::legacy_char(character, false),
                    };
                    self.tap(key, out);
                }
                Token::Control(byte) => self.tap(keymap::legacy_control(byte, false), out),
                Token::Escape => self.tap(keymap::legacy_control(0x1b, false), out),
                Token::Alt(character) => self.tap(keymap::legacy_char(character, true), out),
                Token::AltControl(byte) => self.tap(keymap::legacy_control(byte, true), out),
                Token::Csi { private, params, intermediates, final_byte } => {
                    self.csi(private, params, intermediates, final_byte, out);
                }
                Token::Ss3 { params, final_byte } => self.legacy_sequence(params, final_byte, true, out),
                Token::X10([button, x, y]) => {
                    let (button, x, y) = (u32::from(button), u32::from(x), u32::from(y));
                    if let (Some(button), Some(x), Some(y)) = (button.checked_sub(32), x.checked_sub(32), y.checked_sub(32)) {
                        self.x10(button, x, y, out);
                    }
                }
                Token::Str { introducer: b'_', body } => {
                    if let Some(hook) = GRAPHICS_REPLY.get() {
                        hook(body);
                    }
                }
                Token::Str { .. } | Token::Drop | Token::Cut(_) | Token::PasteStart => {}
            }
        }
        (offset, paste)
    }

    fn csi(&mut self, private: u8, params: &str, intermediates: &[u8], final_byte: u8, out: &mut Vec<Event>) {
        if !intermediates.is_empty() {
            // DECRPM (`$y`) and other reports.
            return;
        }
        match (private, final_byte) {
            (b'<', b'M' | b'm') => {
                // A negative coordinate is past the window's left or top
                // edge: on its first cell or pixel.
                let field = |field: &str| field.parse::<i64>().map(|value| u32::try_from(value.max(0)).unwrap_or(u32::MAX));
                let mut fields = params.split(';').map(field);
                if let (Some(Ok(button)), Some(Ok(x)), Some(Ok(y)), None) =
                    (fields.next(), fields.next(), fields.next(), fields.next())
                {
                    out.extend(self.mouse(button, x, y, final_byte == b'm'));
                }
            }
            // The Kitty keyboard protocol's flags report.
            (b'?', b'u') => {
                if let Ok(flags) = params.parse() {
                    self.kitty_flags = flags;
                }
            }
            (0, b'u') => {
                if let Some(key) = KittyKey::parse(params) {
                    // A Mac terminal's Option: this client runs where the terminal
                    // does, so a macOS build reads Option characters as chords too.
                    match key.decode(self.option_chords || cfg!(target_os = "macos")) {
                        Some(Decoded::Key(decoded)) => self.key(key.codepoint, decoded, out),
                        Some(Decoded::Text(text)) => out.push(Event::Text { text, paste: false }),
                        None => {}
                    }
                }
            }
            (0, b'I' | b'O') if params.is_empty() => out.push(Event::Focus(final_byte == b'I')),
            (0, b'~') if params.starts_with("27;") => {
                if let Some((key, _)) = keymap::modify_other_keys(params) {
                    let identity = key.key.chars().next().map_or(0, u32::from);
                    self.key(identity, key, out);
                }
            }
            // F3 with modifiers in the legacy encoding; any other `CSI R`
            // is a cursor position report.
            (0, b'R') if params.is_empty() || params.starts_with("1;") => {
                self.legacy_sequence(params, final_byte, false, out);
            }
            (0, b'A' | b'B' | b'C' | b'D' | b'H' | b'F' | b'E' | b'P' | b'Q' | b'S' | b'Z' | b'~') => {
                self.legacy_sequence(params, final_byte, false, out);
            }
            // `CSI ?` and `CSI >` reports, window reports (`t`), cursor
            // position reports, a stray paste end and unknown sequences.
            _ => {}
        }
    }

    fn legacy_sequence(&mut self, params: &str, final_byte: u8, ss3: bool, out: &mut Vec<Event>) {
        let Some((codepoint, modifiers, action, _)) = keymap::legacy_sequence(params, final_byte, ss3) else {
            return;
        };
        let Some((name, code)) = keymap::functional(codepoint) else {
            return;
        };
        if let Some(key) = keymap::make_key(name.to_owned(), code, keymap::modifier_bits(modifiers), action) {
            self.key(codepoint, key, out);
        }
    }

    /// A key from an encoding that never reports a release: a press and a
    /// synthesized release.
    fn tap(&mut self, key: Option<Key>, out: &mut Vec<Event>) {
        if let Some(key) = key {
            let release = Key { action: KeyAction::Release, ..key.clone() };
            out.push(Event::Key(key));
            out.push(Event::Key(release));
        }
    }

    /// A key from a CSI encoding: the terminal reports its release when the
    /// Kitty flags include event types, otherwise it is a tap.
    fn key(&mut self, identity: u32, key: Key, out: &mut Vec<Event>) {
        if self.kitty_flags & 2 == 0 {
            if key.action == KeyAction::Press {
                self.tap(Some(key), out);
            }
            return;
        }
        match key.action {
            KeyAction::Press => {
                self.held.retain(|(held, _)| *held != identity);
                if self.held.len() == MAX_HELD {
                    self.held.remove(0);
                }
                self.held.push((identity, key.clone()));
                out.push(Event::Key(key));
            }
            KeyAction::Repeat => out.push(Event::Key(key)),
            KeyAction::Release => {
                let key = match self.held.iter().position(|(held, _)| *held == identity) {
                    Some(index) => Key { action: KeyAction::Release, ..self.held.remove(index).1 },
                    None => key,
                };
                out.push(Event::Key(key));
            }
        }
    }

    /// An SGR (1006) mouse report, `x` and `y` 1-based cells, or pixels
    /// with 1016.
    fn mouse(&self, button: u32, x: u32, y: u32, release: bool) -> Option<Event> {
        let mods = sgr_mods(button);
        let pos = self.pos(x, y);
        if button & 64 != 0 {
            if button & 128 != 0 {
                return None;
            }
            let (dx, dy) = match button & 3 {
                0 => (0, 1),
                1 => (0, -1),
                2 => (-1, 0),
                _ => (1, 0),
            };
            return Some(Event::Wheel(Wheel { pos, dx, dy, mods }));
        }
        let pressed = if button & 128 != 0 {
            match button & 3 {
                0 => Button::Back,
                1 => Button::Forward,
                _ => return None,
            }
        } else {
            match button & 3 {
                0 => Button::Left,
                1 => Button::Middle,
                2 => Button::Right,
                _ => Button::None,
            }
        };
        let action = if button & 32 != 0 {
            PointerAction::Move
        } else if pressed == Button::None {
            return None;
        } else if release {
            PointerAction::Release
        } else {
            PointerAction::Press
        };
        Some(Event::Mouse(Mouse { pos, button: pressed, action, mods }))
    }

    /// An X10 report: a release names no button.
    fn x10(&mut self, button: u32, x: u32, y: u32, out: &mut Vec<Event>) {
        if button & (3 | 32 | 64) == 3 {
            let pos = self.pos(x, y);
            let released = std::mem::take(&mut self.x10_button);
            if released != Button::None {
                let mods = sgr_mods(button);
                out.push(Event::Mouse(Mouse { pos, button: released, action: PointerAction::Release, mods }));
            }
            return;
        }
        let event = self.mouse(button, x, y, false);
        if let Some(Event::Mouse(Mouse { button, action: PointerAction::Press, .. })) = event {
            self.x10_button = button;
        }
        out.extend(event);
    }

    /// Where a report is. One at or before the first cell or pixel is on
    /// it: Kitty's pixels start at 0, and a release there must still end
    /// a drag.
    fn pos(&self, x: u32, y: u32) -> Pos {
        let (x, y) = (x.saturating_sub(1), y.saturating_sub(1));
        let clamp = |value: u32| u16::try_from(value).unwrap_or(u16::MAX);
        match self.pixel_cell {
            Some((width, height)) => Pos {
                col: clamp(x / u32::from(width)),
                row: clamp(y / u32::from(height)),
                pixel: Some((x, y)),
            },
            None => Pos { col: clamp(x), row: clamp(y), pixel: None },
        }
    }

    /// Adds bytes to the open paste. Returns how many of them it consumed
    /// through the end marker, or `None` when the paste is still open.
    fn paste_feed(&mut self, bytes: &[u8], out: &mut Vec<Event>) -> Option<usize> {
        let paste = self.paste.as_mut().expect("an open paste");
        let before = paste.len();
        // The marker may have started in the previous read.
        let keep = before.min(PASTE_END.len() - 1);
        paste.extend_from_slice(bytes);
        let search = before - keep;
        if let Some(at) = find(&paste[search..], PASTE_END) {
            let end = search + at;
            let consumed = end + PASTE_END.len() - before;
            paste.truncate(end);
            let raw = self.paste.take().expect("an open paste");
            emit_paste(&raw, out);
            return Some(consumed);
        }
        if paste.len() > PASTE_HOLD {
            let cut = safe_cut(paste, 2 * MAX_TEXT);
            let rest = paste.split_off(cut);
            emit_paste(paste, out);
            *paste = rest;
        }
        None
    }
}

/// SGR mouse modifier bits: Shift 4, Meta (Alt) 8, Ctrl 16.
fn sgr_mods(button: u32) -> u8 {
    let mut bits = 0;
    if button & 4 != 0 {
        bits |= mods::SHIFT;
    }
    if button & 8 != 0 {
        bits |= mods::ALT;
    }
    if button & 16 != 0 {
        bits |= mods::CTRL;
    }
    bits
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

/// Where to cut raw paste bytes at most `limit` long: after the last line
/// feed, else at a character boundary that does not split CR LF.
fn safe_cut(raw: &[u8], limit: usize) -> usize {
    let limit = limit.min(raw.len());
    if let Some(at) = raw[..limit].iter().rposition(|byte| *byte == b'\n') {
        return at + 1;
    }
    let mut cut = limit;
    while cut > 0 && raw.get(cut).is_some_and(|byte| (0x80..=0xbf).contains(byte)) {
        cut -= 1;
    }
    if cut > 0 && raw[cut - 1] == b'\r' {
        cut -= 1;
    }
    if cut == 0 { limit } else { cut }
}

/// A bracketed paste as the protocol takes it: invalid UTF-8 replaced, CR
/// LF and CR as line feeds (the web app's clipboard text), control
/// characters but tab and line feed removed, in pieces of at most
/// `MAX_TEXT` bytes cut after a line feed where possible.
pub fn pasted(raw: &[u8]) -> Vec<String> {
    let lossy = String::from_utf8_lossy(raw);
    let mut text = String::with_capacity(lossy.len());
    let mut characters = lossy.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' => {
                if characters.peek() == Some(&'\n') {
                    characters.next();
                }
                text.push('\n');
            }
            '\t' | '\n' => text.push(character),
            _ if character.is_control() => {}
            _ => text.push(character),
        }
    }
    let mut pieces = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        let cut = if rest.len() <= MAX_TEXT {
            rest.len()
        } else {
            let limit = (0..=MAX_TEXT).rev().find(|at| rest.is_char_boundary(*at)).unwrap_or(0);
            rest[..limit].rfind('\n').map_or(limit, |at| at + 1)
        };
        let (piece, remainder) = rest.split_at(cut);
        pieces.push(piece.to_owned());
        rest = remainder;
    }
    pieces
}

fn emit_paste(raw: &[u8], out: &mut Vec<Event>) {
    out.extend(pasted(raw).into_iter().map(|text| Event::Text { text, paste: true }));
}

#[cfg(test)]
mod tests;
