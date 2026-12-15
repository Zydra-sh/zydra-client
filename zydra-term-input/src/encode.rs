// SPDX-License-Identifier: AGPL-3.0-only
//! Input for the program in a window, from the guest's `ui/client.rs`
//! (`mouse_modifiers`, `Named`, `named`, `base_char`, `key_bytes`,
//! `kitty_key`, `legacy_key`, the pointer and scroll reports), plus
//! application-cursor SS3 arrows, the application keypad, bracketed paste
//! and focus events. Each function appends to `out`, so a keypress
//! allocates nothing once the buffer has grown.
//!
//! Two readers take keys. [`key`] writes what a terminal writes to the
//! program's PTY. [`desktop_key`] writes what the guest's desktop reads
//! from a client (`Ribbon::client_key`): the same bytes, except that Escape
//! is always `CSI 27 u` and a legacy Alt with a control string introducer is
//! a `CSI u` key, because the desktop splits its input into keys and turns
//! those back into the window's own encoding.

use alloc::vec::Vec;

use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction, Scroll, mods};

/// How the program wants keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Keyboard {
    #[default]
    Legacy,
    /// The Kitty keyboard protocol with these progressive enhancement flags
    /// (1 disambiguate, 2 event types, 4 alternates, 8 all keys as escapes,
    /// 16 associated text).
    Kitty(u16),
}

/// Which mouse events the program asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mouse {
    #[default]
    Off,
    /// 1000: presses and releases.
    Press,
    /// 1002: and motion with a button held.
    Drag,
    /// 1003: and every motion.
    Motion,
}

/// The terminal modes the program set that change what it is sent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub keyboard: Keyboard,
    pub modify_other_keys: bool,
    /// DECCKM: arrows, Home and End as SS3.
    pub app_cursor: bool,
    /// DECKPAM: the numeric keypad as SS3.
    pub app_keypad: bool,
    pub mouse: Mouse,
    /// 1006: SGR reports.
    pub sgr: bool,
    /// 1016: SGR reports in pixels.
    pub pixels: bool,
    /// 2004.
    pub bracketed_paste: bool,
    /// 1004.
    pub focus_events: bool,
}

/// Who reads the key's bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reader {
    /// The program, through its PTY.
    Program,
    /// The guest's desktop input.
    Desktop,
}

/// The bytes for `key` as a terminal in `modes` writes them to the
/// program; false when there is nothing to send (a release the program did
/// not ask for, a modifier on its own).
pub fn key(key: &Key, modes: &Modes, out: &mut Vec<u8>) -> bool {
    encode_key(key, modes, Reader::Program, out)
}

/// The bytes the guest's desktop reads for `key` from a client while the
/// focused window is in `modes` (the guest's `key_bytes`). Escape is always
/// `CSI 27 u`: a lone ESC byte would wait for the Escape deadline, and the
/// desktop turns the sequence into ESC for windows without the protocol.
pub fn desktop_key(key: &Key, modes: &Modes, out: &mut Vec<u8>) -> bool {
    encode_key(key, modes, Reader::Desktop, out)
}

fn encode_key(key: &Key, modes: &Modes, reader: Reader, out: &mut Vec<u8>) -> bool {
    let flags = match modes.keyboard {
        Keyboard::Kitty(flags) => Some(flags),
        Keyboard::Legacy => None,
    };
    let report_events = flags.is_some_and(|flags| flags & 2 != 0);
    if key.action == KeyAction::Release && !report_events {
        return false;
    }
    let named = named(&key.key);
    if named.is_none() && key.key.chars().count() != 1 && key.key.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        // Modifiers alone, dead keys and other named keys send nothing.
        return false;
    }
    let start = out.len();
    let sent = match flags {
        Some(flags) => kitty_key(key, named, flags, reader, out),
        None => legacy_key(key, named, modes, reader, out),
    };
    if !sent {
        out.truncate(start);
    }
    sent
}

/// How a named key is sent.
#[derive(Clone, Copy)]
pub(crate) enum Named {
    /// Enter, Tab, Backspace and Escape: a Kitty code point and the legacy
    /// byte.
    Code(u32, u8),
    /// `CSI 1;mods X` with this final byte; legacy `CSI X` without
    /// modifiers, or `SS3 X` for F1 to F4.
    Letter(u8, bool),
    /// `CSI number;mods ~`. F3 in the Kitty protocol is `CSI 13~`.
    Tilde(u16),
}

pub(crate) fn named(key: &str) -> Option<Named> {
    Some(match key {
        "Enter" => Named::Code(13, b'\r'),
        "Tab" => Named::Code(9, b'\t'),
        "Backspace" => Named::Code(127, 0x7f),
        "Escape" => Named::Code(27, 0x1b),
        "ArrowUp" => Named::Letter(b'A', false),
        "ArrowDown" => Named::Letter(b'B', false),
        "ArrowRight" => Named::Letter(b'C', false),
        "ArrowLeft" => Named::Letter(b'D', false),
        "Home" => Named::Letter(b'H', false),
        "End" => Named::Letter(b'F', false),
        "F1" => Named::Letter(b'P', true),
        "F2" => Named::Letter(b'Q', true),
        "F3" => Named::Letter(b'R', true),
        "F4" => Named::Letter(b'S', true),
        "Insert" => Named::Tilde(2),
        "Delete" => Named::Tilde(3),
        "PageUp" => Named::Tilde(5),
        "PageDown" => Named::Tilde(6),
        "F5" => Named::Tilde(15),
        "F6" => Named::Tilde(17),
        "F7" => Named::Tilde(18),
        "F8" => Named::Tilde(19),
        "F9" => Named::Tilde(20),
        "F10" => Named::Tilde(21),
        "F11" => Named::Tilde(23),
        "F12" => Named::Tilde(24),
        _ => return None,
    })
}

/// A key's base character: the physical key's for letters and digits, so
/// shortcuts work on any layout, else the key's own lower case.
pub fn base_char(key: &Key) -> Option<char> {
    match key.code.as_bytes() {
        [b'K', b'e', b'y', letter] if letter.is_ascii_uppercase() => Some(char::from(letter.to_ascii_lowercase())),
        [b'D', b'i', b'g', b'i', b't', digit] if digit.is_ascii_digit() => Some(char::from(*digit)),
        _ => {
            let mut chars = key.key.chars();
            let first = chars.next()?;
            chars.next().is_none().then(|| first.to_lowercase().next().unwrap_or(first))
        }
    }
}

/// Appends `value` in decimal.
fn push_number(out: &mut Vec<u8>, value: u32) {
    let mut digits = [0_u8; 10];
    let mut at = digits.len();
    let mut rest = value;
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[at..]);
}

fn kitty_key(key: &Key, named: Option<Named>, flags: u16, reader: Reader, out: &mut Vec<u8>) -> bool {
    let all_keys = flags & 8 != 0;
    let modifiers = u32::from(key.mods & mods::ALL) + 1;
    let event: &[u8] = match key.action {
        KeyAction::Press => b"",
        KeyAction::Repeat if flags & 2 != 0 => b":2",
        KeyAction::Release => b":3",
        KeyAction::Repeat => b"",
    };
    let suffix = |out: &mut Vec<u8>| {
        if modifiers != 1 || !event.is_empty() {
            out.push(b';');
            push_number(out, modifiers);
            out.extend_from_slice(event);
        }
    };
    match named {
        Some(Named::Code(code, legacy)) => {
            let plain = key.mods == 0;
            if !all_keys && plain && key.action != KeyAction::Release && code != 27 {
                out.push(legacy);
                return true;
            }
            // Enter, Tab and Backspace keep their legacy bytes and send no
            // release unless every key is an escape code (the protocol's
            // rule, so a shell still reads them after a program that set
            // the flags ended without resetting them).
            if reader == Reader::Program && !all_keys && key.action == KeyAction::Release && code != 27 {
                return false;
            }
            out.extend_from_slice(b"\x1b[");
            push_number(out, code);
            suffix(out);
            out.push(b'u');
        }
        Some(Named::Letter(letter, function)) => {
            out.extend_from_slice(b"\x1b[");
            if function && letter == b'R' {
                out.extend_from_slice(b"13");
                suffix(out);
                out.push(b'~');
            } else {
                if modifiers != 1 || !event.is_empty() {
                    out.push(b'1');
                }
                suffix(out);
                out.push(letter);
            }
        }
        Some(Named::Tilde(number)) => {
            out.extend_from_slice(b"\x1b[");
            push_number(out, u32::from(number));
            suffix(out);
            out.push(b'~');
        }
        None => {
            let text = if key.text.is_empty() { key.key.as_str() } else { key.text.as_str() };
            let shift_only = key.mods & !mods::SHIFT == 0;
            if !all_keys && shift_only && key.action != KeyAction::Release {
                out.extend_from_slice(text.as_bytes());
                return true;
            }
            let base = base_char(key).unwrap_or('\0');
            out.extend_from_slice(b"\x1b[");
            push_number(out, u32::from(base));
            if flags & 4 != 0
                && key.mods & mods::SHIFT != 0
                && let Some(shifted) = key.key.chars().next().filter(|shifted| *shifted != base)
            {
                out.push(b':');
                push_number(out, u32::from(shifted));
            }
            let text_field = flags & 16 != 0 && all_keys && !key.text.is_empty() && key.action != KeyAction::Release;
            if modifiers != 1 || !event.is_empty() || text_field {
                out.push(b';');
                push_number(out, modifiers);
                out.extend_from_slice(event);
            }
            if text_field {
                out.push(b';');
                for (index, character) in key.text.chars().enumerate() {
                    if index > 0 {
                        out.push(b':');
                    }
                    push_number(out, u32::from(character));
                }
            }
            out.push(b'u');
        }
    }
    true
}

/// The application keypad's SS3 final byte for a keypad key (DECKPAM).
fn keypad_final(code: &str) -> Option<u8> {
    Some(match code.strip_prefix("Numpad")? {
        "Multiply" => b'j',
        "Add" => b'k',
        "Comma" => b'l',
        "Subtract" => b'm',
        "Decimal" => b'n',
        "Divide" => b'o',
        "Equal" => b'X',
        digit => match digit.as_bytes() {
            [digit @ b'0'..=b'9'] => b'p' + (digit - b'0'),
            _ => return None,
        },
    })
}

fn legacy_key(key: &Key, named: Option<Named>, modes: &Modes, reader: Reader, out: &mut Vec<u8>) -> bool {
    let (shift, alt, ctrl) = (key.mods & mods::SHIFT != 0, key.mods & mods::ALT != 0, key.mods & mods::CTRL != 0);
    let modifiers = 1 + u32::from(key.mods & (mods::SHIFT | mods::ALT | mods::CTRL));
    let program = reader == Reader::Program;
    let other_keys = |out: &mut Vec<u8>, code: u32| {
        out.extend_from_slice(b"\x1b[27;");
        push_number(out, modifiers);
        out.push(b';');
        push_number(out, code);
        out.push(b'~');
    };
    match named {
        Some(Named::Code(27, _)) if !program => {
            out.extend_from_slice(b"\x1b[27");
            if modifiers != 1 {
                out.push(b';');
                push_number(out, modifiers);
            }
            out.push(b'u');
        }
        Some(Named::Code(13, _)) if program && modes.app_keypad && key.mods == 0 && key.code == "NumpadEnter" => {
            out.extend_from_slice(b"\x1bOM");
        }
        Some(Named::Code(code, byte)) => {
            if modes.modify_other_keys && (ctrl || alt) {
                other_keys(out, code);
            } else if code == 9 && shift {
                out.extend_from_slice(b"\x1b[Z");
            } else {
                if alt {
                    out.push(0x1b);
                }
                out.push(if code == 127 && ctrl { 0x08 } else { byte });
            }
        }
        Some(Named::Letter(letter, function)) => {
            if modifiers == 1 {
                let ss3 = function || (program && modes.app_cursor);
                out.extend_from_slice(if ss3 { b"\x1bO" } else { b"\x1b[" });
                out.push(letter);
            } else {
                out.extend_from_slice(b"\x1b[1;");
                push_number(out, modifiers);
                out.push(letter);
            }
        }
        Some(Named::Tilde(number)) => {
            out.extend_from_slice(b"\x1b[");
            push_number(out, u32::from(number));
            if modifiers != 1 {
                out.push(b';');
                push_number(out, modifiers);
            }
            out.push(b'~');
        }
        None => {
            if program
                && modes.app_keypad
                && key.mods == 0
                && let Some(final_byte) = keypad_final(&key.code)
            {
                out.extend_from_slice(b"\x1bO");
                out.push(final_byte);
                return true;
            }
            let text = if key.text.is_empty() { key.key.as_str() } else { key.text.as_str() };
            if !ctrl && !alt {
                out.extend_from_slice(text.as_bytes());
                return true;
            }
            if modes.modify_other_keys {
                other_keys(out, key.key.chars().next().map_or(0, u32::from));
                return true;
            }
            if ctrl {
                let Some(byte) = base_char(key).and_then(|base| u8::try_from(base.to_ascii_uppercase()).ok()) else {
                    return false;
                };
                let control = match byte {
                    b'@'..=b'_' => byte & 0x1f,
                    b' ' => 0,
                    b'?' => 0x7f,
                    // The rest of xterm's table, for a program: Ctrl+2 to
                    // Ctrl+8, Ctrl+/ and Ctrl+~ (the guest's desktop never
                    // took these).
                    b'2' if program => 0,
                    b'3'..=b'7' if program => byte - b'3' + 0x1b,
                    b'8' if program => 0x7f,
                    b'/' if program => 0x1f,
                    b'~' if program => 0x1e,
                    _ => return false,
                };
                if alt {
                    out.push(0x1b);
                }
                out.push(control);
            } else if !program && matches!(text, "[" | "O" | "]" | "P" | "_" | "X" | "^") {
                // Alt: ESC and the character, except where the desktop
                // would read that as the start of a control sequence (CSI,
                // SS3) or a control string (OSC, DCS, APC, SOS, PM).
                out.extend_from_slice(b"\x1b[");
                push_number(out, text.chars().next().map_or(0, u32::from));
                out.push(b';');
                push_number(out, modifiers);
                out.push(b'u');
            } else {
                out.push(0x1b);
                out.extend_from_slice(text.as_bytes());
            }
        }
    }
    true
}

/// SGR mouse modifier bits.
fn mouse_modifiers(bits: u8) -> u32 {
    let mut code = 0;
    if bits & mods::SHIFT != 0 {
        code += 4;
    }
    if bits & mods::ALT != 0 {
        code += 8;
    }
    if bits & mods::CTRL != 0 {
        code += 16;
    }
    code
}

/// One mouse report with button `code`: SGR (`CSI < code;x;y M`, `m` for a
/// release), SGR in pixels, or X10 (`CSI M` and three bytes, a release as
/// button 3). False when the program reads pixels and none are known, or
/// in X10 past column or row 223.
fn report(code: u32, release: bool, cell: (u32, u32), px: Option<(u32, u32)>, modes: &Modes, out: &mut Vec<u8>) -> bool {
    let (x, y) = if modes.pixels {
        let Some(px) = px else {
            return false;
        };
        px
    } else {
        cell
    };
    let (x, y) = (x.saturating_add(1), y.saturating_add(1));
    if modes.sgr || modes.pixels {
        out.extend_from_slice(b"\x1b[<");
        push_number(out, code);
        out.push(b';');
        push_number(out, x);
        out.push(b';');
        push_number(out, y);
        out.push(if release { b'm' } else { b'M' });
        return true;
    }
    let code = if release { 3 + (code & (4 | 8 | 16)) } else { code };
    let encode = |value: u32| u8::try_from(value.saturating_add(32)).ok();
    let (Some(code), Some(x), Some(y)) = (u8::try_from(code + 32).ok(), encode(x), encode(y)) else {
        return false;
    };
    out.extend_from_slice(&[0x1b, b'[', b'M', code, x, y]);
    true
}

/// A pointer report at `cell` (0-based column, row) and, when the caller
/// knows the window's pixels, `px` (0-based, inside the window); false when
/// the program did not ask for this event or the position cannot be
/// encoded (X10 past column 223, pixel reports without `px`).
pub fn pointer(pointer: &Pointer, cell: (u32, u32), px: Option<(u32, u32)>, modes: &Modes, out: &mut Vec<u8>) -> bool {
    let wanted = match (modes.mouse, pointer.action, pointer.button) {
        (Mouse::Off, ..) => false,
        (_, PointerAction::Press | PointerAction::Release, _) => true,
        (Mouse::Motion, PointerAction::Move, _) => true,
        (Mouse::Drag, PointerAction::Move, button) => button != Button::None,
        (Mouse::Press, PointerAction::Move, _) => false,
    };
    if !wanted {
        return false;
    }
    let mut code = match pointer.button {
        Button::None => 3,
        Button::Left => 0,
        Button::Middle => 1,
        Button::Right => 2,
        Button::Back => 128,
        Button::Forward => 129,
    };
    if pointer.action == PointerAction::Move {
        code += 32;
    }
    code += mouse_modifiers(pointer.mods);
    report(code, pointer.action == PointerAction::Release, cell, px, modes, out)
}

/// Wheel reports, one per three rows or columns as a wheel notch scrolls a
/// terminal three rows, at `cell` and `px` as for [`pointer`]; false when
/// the program does not read the mouse (the caller scrolls history instead)
/// or the position cannot be encoded.
pub fn scroll(scroll: &Scroll, cell: (u32, u32), px: Option<(u32, u32)>, modes: &Modes, out: &mut Vec<u8>) -> bool {
    if modes.mouse == Mouse::Off {
        return false;
    }
    let start = out.len();
    let modifiers = mouse_modifiers(scroll.mods);
    for (delta, forward, backward) in [(scroll.dy, 64, 65), (scroll.dx, 67, 66)] {
        let code = (if delta > 0 { forward } else { backward }) + modifiers;
        for _ in 0..delta.unsigned_abs().div_ceil(3) {
            if !report(code, false, cell, px, modes, out) {
                out.truncate(start);
                return false;
            }
        }
    }
    true
}

const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// Pasted text, inside `ESC[200~` and `ESC[201~` when the program asked
/// for bracketed paste. An end marker inside the text is dropped, also one
/// that dropping another would make, so the text cannot end the paste
/// early and type the rest as keys.
pub fn paste(text: &str, modes: &Modes, out: &mut Vec<u8>) {
    if !modes.bracketed_paste {
        out.extend_from_slice(text.as_bytes());
        return;
    }
    out.reserve(text.len() + PASTE_START.len() + PASTE_END.len());
    out.extend_from_slice(PASTE_START);
    let start = out.len();
    for &byte in text.as_bytes() {
        out.push(byte);
        if byte == b'~' && out.len() - start >= PASTE_END.len() && out.ends_with(PASTE_END) {
            out.truncate(out.len() - PASTE_END.len());
        }
    }
    out.extend_from_slice(PASTE_END);
}

/// `ESC[I` or `ESC[O` when the program asked for focus events.
pub fn focus(gained: bool, modes: &Modes, out: &mut Vec<u8>) -> bool {
    if !modes.focus_events {
        return false;
    }
    out.extend_from_slice(if gained { b"\x1b[I" } else { b"\x1b[O" });
    true
}
