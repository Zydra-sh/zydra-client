// SPDX-License-Identifier: AGPL-3.0-only
//! Key chords a binding can name, from the guest's `terminal/input.rs`
//! (`ChordKey`, `KeyChord`, `PressedChord`, `key_chord`,
//! `legacy_byte_chord`, the modifier bits) and `ui/keymap.rs`
//! (`parse_chord` and the chord's text).

use alloc::string::String;

use zydra_proto::input::{Key, KeyAction, mods};

use crate::encode::{Named, base_char, named};

pub const SHIFT_MODIFIER: u16 = 1;
pub const ALT_MODIFIER: u16 = 2;
pub const CTRL_MODIFIER: u16 = 4;
pub const SUPER_MODIFIER: u16 = 8;
/// The modifiers a chord keeps: shift, alt, ctrl and super.
pub const CHORD_MODIFIERS: u16 = SHIFT_MODIFIER | ALT_MODIFIER | CTRL_MODIFIER | SUPER_MODIFIER;

/// A key that a Zydra key binding can name.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub enum ChordKey {
    Char(char),
    Left,
    Right,
    Up,
    Down,
    Escape,
    Enter,
    Tab,
    Backspace,
}

/// A key and the modifiers held with it. `key_chord`, `of_key` and
/// `KeyChord::from_char` normalise it, so one physical chord compares equal
/// in every encoding.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub struct KeyChord {
    pub key: ChordKey,
    pub modifiers: u16,
}

/// Alt+Shift+Z: the client's own key (the front door's workspace dialog on
/// the cloud desktop, the client's menu on the local one). No Zydra binding
/// may use it.
pub const HOST_CHORD: KeyChord = KeyChord::new(ChordKey::Char('z'), ALT_MODIFIER | SHIFT_MODIFIER);

/// US-layout symbol keys and the symbol Shift gives them.
const US_SHIFTED: [(char, char); 21] = [
    ('1', '!'),
    ('2', '@'),
    ('3', '#'),
    ('4', '$'),
    ('5', '%'),
    ('6', '^'),
    ('7', '&'),
    ('8', '*'),
    ('9', '('),
    ('0', ')'),
    ('-', '_'),
    ('=', '+'),
    ('[', '{'),
    (']', '}'),
    ('\\', '|'),
    (';', ':'),
    ('\'', '"'),
    (',', '<'),
    ('.', '>'),
    ('/', '?'),
    ('`', '~'),
];

/// Saved names of the named keys; `parse` also reads "esc" and "return".
const KEY_NAMES: [(ChordKey, &str); 9] = [
    (ChordKey::Char(' '), "space"),
    (ChordKey::Left, "left"),
    (ChordKey::Right, "right"),
    (ChordKey::Up, "up"),
    (ChordKey::Down, "down"),
    (ChordKey::Escape, "escape"),
    (ChordKey::Enter, "enter"),
    (ChordKey::Tab, "tab"),
    (ChordKey::Backspace, "backspace"),
];

impl KeyChord {
    pub const fn new(key: ChordKey, modifiers: u16) -> Self {
        Self { key, modifiers }
    }

    /// The chord for a character typed with `modifiers`, normalised like `key_chord`:
    /// only chord modifiers stay, an uppercase ASCII letter becomes lowercase with
    /// Shift, and Shift on a US-layout symbol key becomes the shifted symbol.
    pub fn from_char(character: char, modifiers: u16) -> Self {
        let modifiers = modifiers & CHORD_MODIFIERS;
        if character.is_ascii_uppercase() {
            return Self::new(ChordKey::Char(character.to_ascii_lowercase()), modifiers | SHIFT_MODIFIER);
        }
        if US_SHIFTED.iter().any(|&(_, shifted)| shifted == character) {
            return Self::new(ChordKey::Char(character), modifiers & !SHIFT_MODIFIER);
        }
        if modifiers & SHIFT_MODIFIER != 0
            && let Some(&(_, shifted)) = US_SHIFTED.iter().find(|&&(base, _)| base == character)
        {
            return Self::new(ChordKey::Char(shifted), modifiers & !SHIFT_MODIFIER);
        }
        Self::new(ChordKey::Char(character), modifiers)
    }

    /// The text saved for an override and shown in the key list, e.g.
    /// "alt+shift+h", "alt+left", "alt+space", "alt+/", "ctrl+alt+x".
    /// `parse` reads it back.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (bit, name) in [(CTRL_MODIFIER, "ctrl+"), (ALT_MODIFIER, "alt+"), (SUPER_MODIFIER, "super+"), (SHIFT_MODIFIER, "shift+")] {
            if self.modifiers & bit != 0 {
                text.push_str(name);
            }
        }
        match KEY_NAMES.iter().find(|&&(key, _)| key == self.key) {
            Some(&(_, name)) => text.push_str(name),
            None => {
                if let ChordKey::Char(character) = self.key {
                    text.push(character);
                }
            }
        }
        text
    }

    /// The physical key: a character's unshifted lowercase base, or the Kitty
    /// codepoint of a named key.
    pub fn identity(self) -> u32 {
        match self.key {
            ChordKey::Char(character) => u32::from(
                US_SHIFTED
                    .iter()
                    .find(|&&(_, shifted)| shifted == character)
                    .map_or_else(|| lowercase(character), |&(base, _)| base),
            ),
            ChordKey::Left => 57417,
            ChordKey::Right => 57418,
            ChordKey::Up => 57419,
            ChordKey::Down => 57420,
            ChordKey::Escape => 27,
            ChordKey::Enter => 13,
            ChordKey::Tab => 9,
            ChordKey::Backspace => 127,
        }
    }

    fn pressed(self, event: KeyEvent) -> PressedChord {
        PressedChord { chord: self, event, identity: self.identity() }
    }
}

/// A key's event type (Kitty's 1, 2 and 3).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyEvent {
    Press,
    Repeat,
    Release,
}

impl From<KeyAction> for KeyEvent {
    fn from(action: KeyAction) -> Self {
        match action {
            KeyAction::Press => Self::Press,
            KeyAction::Repeat => Self::Repeat,
            KeyAction::Release => Self::Release,
        }
    }
}

/// A decoded chord, its event type and the identity (the key's codepoint)
/// that pairs a press with its release.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PressedChord {
    pub chord: KeyChord,
    pub event: KeyEvent,
    pub identity: u32,
}

fn lowercase(character: char) -> char {
    let mut lower = character.to_lowercase();
    match (lower.next(), lower.next()) {
        (Some(lower), None) => lower,
        _ => character,
    }
}

/// The chord of one complete key sequence, as the guest's
/// `decode_input_event` splits input. Mouse reports, focus and paste
/// markers, modifier-only and other functional keys give `None`.
pub fn key_chord(sequence: &[u8]) -> Option<PressedChord> {
    let chord = match sequence {
        [] => return None,
        [byte] if byte.is_ascii() => legacy_byte_chord(*byte, 0)?,
        [b'\x1b', byte] => legacy_byte_chord(*byte, ALT_MODIFIER)?,
        [b'\x1b', b'[' | b'O', ..] => return escape_sequence_chord(sequence),
        _ => {
            let mut characters = core::str::from_utf8(sequence).ok()?.chars();
            let character = characters.next()?;
            if characters.next().is_some() || character.is_control() {
                return None;
            }
            KeyChord::from_char(character, 0)
        }
    };
    Some(chord.pressed(KeyEvent::Press))
}

/// A legacy single byte; an `ESC` prefix arrives as `modifiers` = Alt.
pub fn legacy_byte_chord(byte: u8, modifiers: u16) -> Option<KeyChord> {
    Some(match byte {
        0x1b => KeyChord::new(ChordKey::Escape, modifiers),
        b'\r' | b'\n' => KeyChord::new(ChordKey::Enter, modifiers),
        b'\t' => KeyChord::new(ChordKey::Tab, modifiers),
        0x08 | 0x7f => KeyChord::new(ChordKey::Backspace, modifiers),
        0x01..=0x1a => KeyChord::new(ChordKey::Char(char::from(byte + 0x60)), modifiers | CTRL_MODIFIER),
        0x20..=0x7e => KeyChord::from_char(char::from(byte), modifiers),
        _ => return None,
    })
}

fn named_chord_key(codepoint: u32) -> Option<ChordKey> {
    Some(match codepoint {
        27 => ChordKey::Escape,
        10 | 13 => ChordKey::Enter,
        9 => ChordKey::Tab,
        8 | 127 => ChordKey::Backspace,
        57417 => ChordKey::Left,
        57418 => ChordKey::Right,
        57419 => ChordKey::Up,
        57420 => ChordKey::Down,
        _ => return None,
    })
}

/// Kitty's private-use codepoints for functional keys.
fn functional(codepoint: u32) -> bool {
    (57344..=63743).contains(&codepoint)
}

fn escape_sequence_chord(sequence: &[u8]) -> Option<PressedChord> {
    if let Some(key) = kitty_key(sequence) {
        return kitty_chord(&key);
    }
    modify_other_keys_chord(sequence).or_else(|| csi_chord(sequence))
}

/// The fields of a Kitty `CSI code[:shifted[:base]] [; mods[:event] [; text]] u`
/// key that a chord reads; the guest's `kitty_key_event` without the text.
struct KittyKey {
    codepoint: u32,
    shifted: Option<u32>,
    modifiers: u16,
    event: KeyEvent,
}

fn kitty_key(sequence: &[u8]) -> Option<KittyKey> {
    let body = core::str::from_utf8(sequence.strip_prefix(b"\x1b[")?.strip_suffix(b"u")?).ok()?;
    let mut fields = body.split(';');
    let mut keys = fields.next()?.split(':');
    let codepoint = keys.next()?.parse().ok()?;
    let shifted = keys.next().filter(|value| !value.is_empty()).and_then(|value| value.parse().ok());
    let _base_layout = keys.next();
    if keys.next().is_some() {
        return None;
    }
    let modifiers = fields.next().unwrap_or("1");
    let (modifiers, event, _) = encoded_modifiers(if modifiers.is_empty() { "1" } else { modifiers })?;
    let _text = fields.next();
    fields.next().is_none().then_some(KittyKey { codepoint, shifted, modifiers, event })
}

/// A `mods[:event]` field: the modifier bits, the event and whether the
/// event type was written out.
fn encoded_modifiers(modifiers: &str) -> Option<(u16, KeyEvent, bool)> {
    let mut fields = modifiers.split(':');
    let bits = fields.next()?.parse::<u16>().ok()?.checked_sub(1)?;
    let event_type = fields.next();
    let event = match event_type.unwrap_or("1") {
        "1" => KeyEvent::Press,
        "2" => KeyEvent::Repeat,
        "3" => KeyEvent::Release,
        _ => return None,
    };
    fields.next().is_none().then_some((bits, event, event_type.is_some()))
}

fn kitty_chord(key: &KittyKey) -> Option<PressedChord> {
    let modifiers = key.modifiers & CHORD_MODIFIERS;
    if let Some(named) = named_chord_key(key.codepoint) {
        return Some(KeyChord::new(named, modifiers).pressed(key.event));
    }
    if functional(key.codepoint) {
        return None;
    }
    let base = char::from_u32(key.codepoint).filter(|base| !base.is_control())?;
    let chord = match key.shifted.and_then(char::from_u32) {
        // Kitty reports the shifted key; letters keep Shift so `H` stays `h` + Shift.
        Some(shifted) if modifiers & SHIFT_MODIFIER != 0 && !base.is_alphabetic() => {
            KeyChord::from_char(shifted, modifiers & !SHIFT_MODIFIER)
        }
        _ => KeyChord::from_char(base, modifiers),
    };
    Some(PressedChord { chord, event: key.event, identity: u32::from(lowercase(base)) })
}

/// xterm modifyOtherKeys `CSI 27;mods;code~`; the code is already shifted.
fn modify_other_keys_chord(sequence: &[u8]) -> Option<PressedChord> {
    let body = core::str::from_utf8(sequence.strip_prefix(b"\x1b[")?.strip_suffix(b"~")?).ok()?;
    let mut fields = body.split(';');
    if fields.next()? != "27" {
        return None;
    }
    let (modifiers, event, _) = encoded_modifiers(fields.next()?)?;
    let codepoint = fields.next()?.parse().ok()?;
    if fields.next().is_some() {
        return None;
    }
    let chord = match named_chord_key(codepoint) {
        Some(named) => KeyChord::new(named, modifiers & CHORD_MODIFIERS),
        None => KeyChord::from_char(char::from_u32(codepoint).filter(|character| !character.is_control())?, modifiers),
    };
    Some(chord.pressed(event))
}

/// Arrows `CSI A`..`CSI D`, `SS3 A`..`SS3 D` and `CSI 1;mods[:event]A`..`D`, and Shift+Tab `CSI Z`.
fn csi_chord(sequence: &[u8]) -> Option<PressedChord> {
    let (body, csi) = match sequence.strip_prefix(b"\x1b[") {
        Some(body) => (body, true),
        None => (sequence.strip_prefix(b"\x1bO")?, false),
    };
    let (&final_byte, parameters) = body.split_last()?;
    let (key, implied) = match final_byte {
        b'A' => (ChordKey::Up, 0),
        b'B' => (ChordKey::Down, 0),
        b'C' => (ChordKey::Right, 0),
        b'D' => (ChordKey::Left, 0),
        b'Z' if csi => (ChordKey::Tab, SHIFT_MODIFIER),
        _ => return None,
    };
    let (modifiers, event) = if parameters.is_empty() {
        (0, KeyEvent::Press)
    } else {
        let mut fields = core::str::from_utf8(parameters).ok()?.split(';');
        if !csi || fields.next()? != "1" {
            return None;
        }
        let (modifiers, event, _) = encoded_modifiers(fields.next()?)?;
        if fields.next().is_some() {
            return None;
        }
        (modifiers, event)
    };
    Some(KeyChord::new(key, (modifiers | implied) & CHORD_MODIFIERS).pressed(event))
}

/// The chord of a protocol key: what `key_chord` reads from the bytes the
/// guest's desktop gets for it with the Kitty keyboard protocol
/// (`encode::desktop_key` with `Keyboard::Kitty(1)`), without making them.
/// The caller reads the key's action itself (chords fire on press and
/// repeat only, `keymap::Keymap::fire`).
pub fn of_key(key: &Key) -> Option<KeyChord> {
    let modifiers = u16::from(key.mods & mods::ALL);
    match named(&key.key) {
        Some(Named::Code(code, _)) => named_chord_key(code).map(|named| KeyChord::new(named, modifiers)),
        Some(Named::Letter(letter, false)) => {
            let arrow = match letter {
                b'A' => ChordKey::Up,
                b'B' => ChordKey::Down,
                b'C' => ChordKey::Right,
                b'D' => ChordKey::Left,
                _ => return None,
            };
            Some(KeyChord::new(arrow, modifiers))
        }
        Some(_) => None,
        None => {
            let mut characters = key.key.chars();
            let single = characters.next().is_some() && characters.next().is_none();
            if !single && key.key.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
                // Modifiers alone, dead keys and other named keys.
                return None;
            }
            if modifiers & !SHIFT_MODIFIER == 0 {
                // Sent as its text.
                let text = if key.text.is_empty() { key.key.as_str() } else { key.text.as_str() };
                let mut characters = text.chars();
                let character = characters.next()?;
                if characters.next().is_some() {
                    return None;
                }
                return match u8::try_from(character) {
                    Ok(byte) if byte.is_ascii() => legacy_byte_chord(byte, 0),
                    _ => (!character.is_control()).then(|| KeyChord::from_char(character, 0)),
                };
            }
            let base = base_char(key).unwrap_or('\0');
            if let Some(named) = named_chord_key(u32::from(base)) {
                return Some(KeyChord::new(named, modifiers));
            }
            if functional(u32::from(base)) || base.is_control() {
                return None;
            }
            Some(KeyChord::from_char(base, modifiers))
        }
    }
}

/// Reads a chord's text form. Modifier and key names are case-insensitive and
/// modifiers come in any order; a single-character key is normalised like
/// `key_chord`, so "alt+H" is "alt+shift+h" and "alt+shift+/" is "alt+?".
pub fn parse(text: &str) -> Option<KeyChord> {
    let text = text.trim();
    let (modifier_text, key) = match text.strip_suffix("++") {
        Some(rest) => (rest, "+"),
        None if text == "+" => ("", "+"),
        None => text.rsplit_once('+').unwrap_or(("", text)),
    };
    let mut modifiers = 0;
    if !modifier_text.is_empty() {
        for name in modifier_text.split('+') {
            let name = name.trim();
            modifiers |= if name.eq_ignore_ascii_case("alt") {
                ALT_MODIFIER
            } else if name.eq_ignore_ascii_case("ctrl") || name.eq_ignore_ascii_case("control") {
                CTRL_MODIFIER
            } else if name.eq_ignore_ascii_case("super") {
                SUPER_MODIFIER
            } else if name.eq_ignore_ascii_case("shift") {
                SHIFT_MODIFIER
            } else {
                return None;
            };
        }
    }
    let key = key.trim();
    let mut characters = key.chars();
    let first = characters.next()?;
    if characters.next().is_none() {
        return (!first.is_control()).then(|| KeyChord::from_char(first, modifiers));
    }
    let named = if key.eq_ignore_ascii_case("esc") {
        ChordKey::Escape
    } else if key.eq_ignore_ascii_case("return") {
        ChordKey::Enter
    } else {
        KEY_NAMES.iter().find(|&&(_, known)| known.eq_ignore_ascii_case(key))?.0
    };
    Some(KeyChord::new(named, modifiers))
}
