// SPDX-License-Identifier: AGPL-3.0-only
//! Terminal key encodings to `zydra_proto` keys with the web's
//! `KeyboardEvent.key` and `code` names (the `zydra-proto` README: native
//! clients map their key events to the same names). The rules follow the
//! web app's `keyFor` (`frontend/src/app/input/
//! keys.ts`): `key` has Shift and AltGr applied, `text` is the character the
//! key types and empty with Ctrl, Alt or Super, and Super with a character
//! key sends nothing. Every named key the table emits is in
//! `validate::NAMED_KEYS` (checked by the tests below).
//!
//! Kitty keyboard protocol key codes: sw.kovidgoyal.net/kitty/keyboard-protocol
//! ("Functional key definitions"). Legacy encodings are mapped to the same
//! codes first, as the guest's `terminal/input.rs` does.

use zydra_proto::input::{Key, KeyAction, mods};
use zydra_proto::validate::{MAX_KEY_NAME, MAX_KEY_TEXT};

/// The local escape chord, Alt+Shift+Z: the front door's `HOST_CHORD` in
/// `ssh zydra.sh`, which no Zydra binding may use. In the native client it
/// opens the local menu instead of reaching the desktop.
pub fn is_escape_chord(key: &Key) -> bool {
    key.action == KeyAction::Press
        && key.mods == mods::ALT | mods::SHIFT
        && (key.code == "KeyZ" || key.key.eq_ignore_ascii_case("z"))
}

/// One Kitty functional key: its code point, the web `key` and `code`.
/// A `key` of one character (the keypad's digits and operators) is a
/// character key: it types its text like any other.
const FUNCTIONAL: &[(u32, &str, &str)] = &[
    (27, "Escape", "Escape"),
    (13, "Enter", "Enter"),
    (9, "Tab", "Tab"),
    (127, "Backspace", "Backspace"),
    (57348, "Insert", "Insert"),
    (57349, "Delete", "Delete"),
    (57350, "ArrowLeft", "ArrowLeft"),
    (57351, "ArrowRight", "ArrowRight"),
    (57352, "ArrowUp", "ArrowUp"),
    (57353, "ArrowDown", "ArrowDown"),
    (57354, "PageUp", "PageUp"),
    (57355, "PageDown", "PageDown"),
    (57356, "Home", "Home"),
    (57357, "End", "End"),
    (57358, "CapsLock", "CapsLock"),
    (57359, "ScrollLock", "ScrollLock"),
    (57360, "NumLock", "NumLock"),
    (57361, "PrintScreen", "PrintScreen"),
    (57362, "Pause", "Pause"),
    (57363, "ContextMenu", "ContextMenu"),
    (57364, "F1", "F1"),
    (57365, "F2", "F2"),
    (57366, "F3", "F3"),
    (57367, "F4", "F4"),
    (57368, "F5", "F5"),
    (57369, "F6", "F6"),
    (57370, "F7", "F7"),
    (57371, "F8", "F8"),
    (57372, "F9", "F9"),
    (57373, "F10", "F10"),
    (57374, "F11", "F11"),
    (57375, "F12", "F12"),
    (57376, "F13", "F13"),
    (57377, "F14", "F14"),
    (57378, "F15", "F15"),
    (57379, "F16", "F16"),
    (57380, "F17", "F17"),
    (57381, "F18", "F18"),
    (57382, "F19", "F19"),
    (57383, "F20", "F20"),
    (57384, "F21", "F21"),
    (57385, "F22", "F22"),
    (57386, "F23", "F23"),
    (57387, "F24", "F24"),
    // F25 to F35 (57388..=57398) have no web name: `Unidentified`, below.
    (57399, "0", "Numpad0"),
    (57400, "1", "Numpad1"),
    (57401, "2", "Numpad2"),
    (57402, "3", "Numpad3"),
    (57403, "4", "Numpad4"),
    (57404, "5", "Numpad5"),
    (57405, "6", "Numpad6"),
    (57406, "7", "Numpad7"),
    (57407, "8", "Numpad8"),
    (57408, "9", "Numpad9"),
    (57409, ".", "NumpadDecimal"),
    (57410, "/", "NumpadDivide"),
    (57411, "*", "NumpadMultiply"),
    (57412, "-", "NumpadSubtract"),
    (57413, "+", "NumpadAdd"),
    (57414, "Enter", "NumpadEnter"),
    (57415, "=", "NumpadEqual"),
    (57416, ",", "NumpadComma"),
    // The keypad with Num Lock off, as the web names it.
    (57417, "ArrowLeft", "Numpad4"),
    (57418, "ArrowRight", "Numpad6"),
    (57419, "ArrowUp", "Numpad8"),
    (57420, "ArrowDown", "Numpad2"),
    (57421, "PageUp", "Numpad9"),
    (57422, "PageDown", "Numpad3"),
    (57423, "Home", "Numpad7"),
    (57424, "End", "Numpad1"),
    (57425, "Insert", "Numpad0"),
    (57426, "Delete", "NumpadDecimal"),
    (57427, "Clear", "Numpad5"),
    (57428, "MediaPlay", "MediaPlay"),
    (57429, "MediaPause", "MediaPause"),
    (57430, "MediaPlayPause", "MediaPlayPause"),
    (57431, "Unidentified", ""),
    (57432, "MediaStop", "MediaStop"),
    (57433, "MediaFastForward", "MediaFastForward"),
    (57434, "MediaRewind", "MediaRewind"),
    (57435, "MediaTrackNext", "MediaTrackNext"),
    (57436, "MediaTrackPrevious", "MediaTrackPrevious"),
    (57437, "MediaRecord", "MediaRecord"),
    (57438, "AudioVolumeDown", "AudioVolumeDown"),
    (57439, "AudioVolumeUp", "AudioVolumeUp"),
    (57440, "AudioVolumeMute", "AudioVolumeMute"),
    (57441, "Shift", "ShiftLeft"),
    (57442, "Control", "ControlLeft"),
    (57443, "Alt", "AltLeft"),
    // Kitty's Super is the Windows or Command key, which the web calls Meta.
    (57444, "Meta", "MetaLeft"),
    (57445, "Hyper", ""),
    (57446, "Meta", ""),
    (57447, "Shift", "ShiftRight"),
    (57448, "Control", "ControlRight"),
    (57449, "Alt", "AltRight"),
    (57450, "Meta", "MetaRight"),
    (57451, "Hyper", ""),
    (57452, "Meta", ""),
    (57453, "AltGraph", "AltRight"),
    (57454, "Unidentified", ""),
];

/// The first and last code point of Kitty's private-use functional keys.
const FUNCTIONAL_RANGE: core::ops::RangeInclusive<u32> = 57344..=63743;

/// The web `key` and `code` of a Kitty functional key code point; any other
/// private-use code point (F25 to F35, keys added later) is `Unidentified`.
pub fn functional(codepoint: u32) -> Option<(&'static str, &'static str)> {
    if let Some(&(_, key, code)) = FUNCTIONAL.iter().find(|(point, _, _)| *point == codepoint) {
        return Some((key, code));
    }
    FUNCTIONAL_RANGE.contains(&codepoint).then_some(("Unidentified", ""))
}

/// Every code point the functional table names, for the tests.
#[cfg(test)]
pub fn functional_codes() -> impl Iterator<Item = u32> {
    FUNCTIONAL.iter().map(|(point, _, _)| *point)
}

const LETTER_CODES: [&str; 26] = [
    "KeyA", "KeyB", "KeyC", "KeyD", "KeyE", "KeyF", "KeyG", "KeyH", "KeyI", "KeyJ", "KeyK", "KeyL", "KeyM", "KeyN",
    "KeyO", "KeyP", "KeyQ", "KeyR", "KeyS", "KeyT", "KeyU", "KeyV", "KeyW", "KeyX", "KeyY", "KeyZ",
];
const DIGIT_CODES: [&str; 10] =
    ["Digit0", "Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9"];

/// The physical key that types `base` unshifted on a US layout, or "" when
/// unknown. Kitty's base layout key (or its key code, the layout's own
/// unshifted character) and legacy characters go through this; the server
/// reads `KeyX` and `DigitN` for shortcuts that work on any layout.
pub fn us_code(base: char) -> &'static str {
    match base {
        'a'..='z' => LETTER_CODES[(base as u8 - b'a') as usize],
        'A'..='Z' => LETTER_CODES[(base as u8 - b'A') as usize],
        '0'..='9' => DIGIT_CODES[(base as u8 - b'0') as usize],
        '`' => "Backquote",
        '-' => "Minus",
        '=' => "Equal",
        '[' => "BracketLeft",
        ']' => "BracketRight",
        '\\' => "Backslash",
        ';' => "Semicolon",
        '\'' => "Quote",
        ',' => "Comma",
        '.' => "Period",
        '/' => "Slash",
        ' ' => "Space",
        _ => "",
    }
}

/// Two or more ASCII letters and digits: a named key (`validate`'s rule).
pub fn is_named(key: &str) -> bool {
    key.len() >= 2 && key.bytes().all(|byte| byte.is_ascii_alphanumeric())
}

/// A key with the web's rules for `text` and Super: `None` when the web app
/// would send nothing (Super with a character key, an empty or oversized
/// name, a control character).
pub fn make_key(key: String, code: &str, mods: u8, action: KeyAction) -> Option<Key> {
    if key.is_empty() || key.len() > MAX_KEY_NAME || key.chars().any(char::is_control) {
        return None;
    }
    let named = is_named(&key);
    if !named && mods & mods::SUPER != 0 {
        return None;
    }
    let types = !named && mods & (mods::CTRL | mods::ALT | mods::SUPER) == 0;
    let text = if types && key.len() <= MAX_KEY_TEXT { key.clone() } else { String::new() };
    Some(Key { key, code: code.to_owned(), mods, text, action })
}

/// The protocol's modifier bits from a Kitty or xterm modifier field (the
/// field's value minus one). Shift, Alt, Ctrl and Super (xterm's Meta) are
/// the same bits; Hyper, Meta, Caps Lock and Num Lock have none.
pub fn modifier_bits(bits: u16) -> u8 {
    (bits & 0x0f) as u8
}

/// The protocol bit a Kitty modifier key's code point stands for: left and
/// right Shift, Ctrl, Alt and Super (the table's Meta keys with a bit).
fn own_modifier(codepoint: u32) -> Option<u8> {
    match codepoint {
        57441 | 57447 => Some(mods::SHIFT),
        57442 | 57448 => Some(mods::CTRL),
        57443 | 57449 => Some(mods::ALT),
        57444 | 57450 => Some(mods::SUPER),
        _ => None,
    }
}

/// What a decoded key event sends.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Decoded {
    Key(Key),
    /// Associated text of several code points: an IME commit.
    Text(String),
}

/// The fields of a Kitty `CSI code[:shifted[:base]] ; mods[:event] ; text u`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KittyKey {
    pub codepoint: u32,
    pub shifted: Option<u32>,
    pub base: Option<u32>,
    /// The modifier field minus one: Kitty's bits.
    pub modifiers: u16,
    pub action: KeyAction,
    /// The event type was written (Kitty writes none for a press).
    pub explicit_action: bool,
    pub text: Option<String>,
}

impl KittyKey {
    /// Parses the parameter bytes of a `CSI ... u` without private marker.
    pub fn parse(params: &str) -> Option<Self> {
        let mut fields = params.split(';');
        let mut keys = fields.next()?.split(':');
        let codepoint = keys.next()?.parse().ok()?;
        let optional = |value: Option<&str>| -> Option<Option<u32>> {
            match value {
                None | Some("") => Some(None),
                Some(value) => value.parse().ok().map(Some),
            }
        };
        let shifted = optional(keys.next())?;
        let base = optional(keys.next())?;
        if keys.next().is_some() {
            return None;
        }
        let (modifiers, action, explicit_action) = match fields.next() {
            None | Some("") => (0, KeyAction::Press, false),
            Some(field) => modifier_field(field)?,
        };
        let text = match fields.next() {
            None | Some("") => None,
            Some(field) => {
                let text = field
                    .split(':')
                    .map(|value| value.parse().ok().and_then(char::from_u32))
                    .collect::<Option<String>>()?;
                (!text.is_empty()).then_some(text)
            }
        };
        if fields.next().is_some() {
            return None;
        }
        Some(Self { codepoint, shifted, base, modifiers, action, explicit_action, text })
    }

    /// The protocol key or text this event sends. `option_chords`: a Mac
    /// terminal's Option (Alt) composes characters, and an Option character
    /// whose Alt chord the desktop binds is that chord ([`option_chord`]).
    pub fn decode(&self, option_chords: bool) -> Option<Decoded> {
        let mut mods = modifier_bits(self.modifiers);
        // A modifier key's own bit as Kitty 0.48 reports it: set while
        // it is down, clear in its release. Kitty 0.26 (Debian 12) reports
        // the state before the event: Alt's press without Alt, its release
        // with Alt.
        if let Some(own) = own_modifier(self.codepoint) {
            if self.action == KeyAction::Release {
                mods &= !own;
            } else {
                mods |= own;
            }
        }
        let text = self.text.as_deref().filter(|text| !text.chars().any(char::is_control));
        let single = text.filter(|text| text.chars().nth(1).is_none());
        if let Some(text) = text
            && single.is_none()
            && self.action != KeyAction::Release
        {
            return Some(Decoded::Text(text.to_owned()));
        }
        // A release names its key: text of several code points went out
        // with the press.
        let text = single;
        if let Some((key, code)) = functional(self.codepoint) {
            if is_named(key) {
                return make_key(key.to_owned(), code, mods, self.action).map(Decoded::Key);
            }
            // A keypad character: it types the associated text when there is
            // one, as any character key does.
            let (own, key) = (key, text.unwrap_or(key));
            if !own_text(own, text) {
                mods &= !(mods::CTRL | mods::ALT);
            }
            return make_key(key.to_owned(), code, mods, self.action).map(Decoded::Key);
        }
        let base = char::from_u32(self.codepoint).filter(|base| !base.is_control());
        let code = self.base.and_then(char::from_u32).or(base).map_or("", us_code);
        // The key's own character, with Shift applied.
        let own = base.map(|base| match self.shifted.and_then(char::from_u32) {
            Some(shifted) if mods & mods::SHIFT != 0 => shifted,
            None if mods & mods::SHIFT != 0 => single_uppercase(base),
            _ => base,
        });
        let key = match (text, own) {
            (Some(text), Some(own)) => {
                // A character Shift alone does not make (AltGr, Option, a
                // layout's dead key) came from the modifiers: Ctrl and Alt
                // made it (Windows reports AltGr as Ctrl+Alt), so they are
                // not chords. The key's own character as text (Alacritty
                // reports it even with Alt or Ctrl held) leaves them chords.
                // On a Mac, Option+Shift+C composes Ç: still the desktop's
                // Alt+Shift+C (the layout) when that is a chord; any other
                // Option character types.
                if own_text(&own.to_string(), Some(text)) {
                    text.to_owned()
                } else if option_chords && option_chord(own, code, mods) {
                    own.to_string()
                } else {
                    mods &= !(mods::CTRL | mods::ALT);
                    text.to_owned()
                }
            }
            // An IME commit of one character has code point 0.
            (Some(text), None) => text.to_owned(),
            (None, Some(own)) => own.to_string(),
            (None, None) => return None,
        };
        make_key(key, code, mods, self.action).map(Decoded::Key)
    }
}

/// Whether associated `text` is just the key's own character (Caps Lock may
/// change its case), or absent.
fn own_text(own: &str, text: Option<&str>) -> bool {
    text.is_none_or(|text| text.to_lowercase() == own.to_lowercase())
}

/// Whether Alt (with the event's other modifiers, no Ctrl) on the key whose
/// own character is `own` is one of the desktop's default chords
/// (zydra-term-input's keymap, the guest's and the local desktop's): then a
/// Mac Option character on that key is the chord, not text. Option+P,
/// Option+Shift+C and Option+Q open the launcher, switch the layout and kill
/// the window; Option+C (ç) and other unbound Option characters still type.
/// The bound letters whose Option is a dead key on a US layout (Alt+E, Alt+I,
/// Alt+N, Alt+`) are chords too: é, î, ñ and è then come from press-and-hold
/// or another layout.
/// A chord a user rebound to another Option letter needs the terminal's
/// Option as Alt (Meta) setting.
fn option_chord(own: char, code: &str, mods: u8) -> bool {
    static DEFAULTS: std::sync::LazyLock<zydra_term_input::keymap::Keymap> = std::sync::LazyLock::new(Default::default);
    if mods & mods::ALT == 0 || mods & mods::CTRL != 0 {
        return false;
    }
    let key = Key { key: own.to_string(), code: code.to_owned(), mods, text: String::new(), action: KeyAction::Press };
    zydra_term_input::chord::of_key(&key).is_some_and(|chord| DEFAULTS.command(chord).is_some())
}

/// `bits+1[:event]` of a Kitty or xterm key sequence.
pub fn modifier_field(field: &str) -> Option<(u16, KeyAction, bool)> {
    let mut parts = field.split(':');
    let bits = parts.next()?.parse::<u16>().ok()?.checked_sub(1)?;
    let event = parts.next();
    let action = match event.unwrap_or("1") {
        "1" => KeyAction::Press,
        "2" => KeyAction::Repeat,
        "3" => KeyAction::Release,
        _ => return None,
    };
    parts.next().is_none().then_some((bits, action, event.is_some()))
}

fn single_uppercase(character: char) -> char {
    let mut upper = character.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(upper), None) => upper,
        _ => character,
    }
}

/// A legacy CSI or SS3 key: `CSI [1;mods[:event]] final`, `CSI number
/// [;mods[:event]] ~`, `SS3 final`. Returns the Kitty code point of the key,
/// the modifier bits, the action and whether the action was written.
pub fn legacy_sequence(params: &str, final_byte: u8, ss3: bool) -> Option<(u32, u16, KeyAction, bool)> {
    let mut fields = params.split(';');
    let first = fields.next().unwrap_or("");
    let primary: u16 = if first.is_empty() { 1 } else { first.parse().ok()? };
    let (mut modifiers, action, explicit) = match fields.next() {
        None | Some("") => (0, KeyAction::Press, false),
        Some(field) => modifier_field(field)?,
    };
    if fields.next().is_some() {
        return None;
    }
    let letter = |codepoint: u32| (primary == 1).then_some(codepoint);
    let codepoint = match final_byte {
        b'A' => letter(57352)?,
        b'B' => letter(57353)?,
        b'C' => letter(57351)?,
        b'D' => letter(57350)?,
        b'H' => letter(57356)?,
        b'F' => letter(57357)?,
        b'E' => letter(57427)?,
        b'P'..=b'S' => letter(57364 + u32::from(final_byte - b'P'))?,
        b'Z' if !ss3 => {
            modifiers |= 1;
            letter(9)?
        }
        b'~' if !ss3 => match primary {
            1 | 7 => 57356,
            4 | 8 => 57357,
            2 => 57348,
            3 => 57349,
            5 => 57354,
            6 => 57355,
            11..=15 => 57364 + u32::from(primary - 11),
            17..=21 => 57369 + u32::from(primary - 17),
            23..=26 => 57374 + u32::from(primary - 23),
            28 | 29 => 57378 + u32::from(primary - 28),
            31..=34 => 57380 + u32::from(primary - 31),
            _ => return None,
        },
        _ => return None,
    };
    Some((codepoint, modifiers, action, explicit))
}

/// xterm's modifyOtherKeys `CSI 27 ; mods ; code ~`; the code is already
/// shifted.
pub fn modify_other_keys(params: &str) -> Option<(Key, bool)> {
    let mut fields = params.split(';');
    if fields.next()? != "27" {
        return None;
    }
    let (modifiers, action, explicit) = modifier_field(fields.next()?)?;
    let codepoint: u32 = fields.next()?.parse().ok()?;
    if fields.next().is_some() {
        return None;
    }
    let mods = modifier_bits(modifiers);
    let key = match functional(codepoint) {
        Some((key, code)) => make_key(key.to_owned(), code, mods, action)?,
        None => {
            let character = char::from_u32(codepoint).filter(|character| !character.is_control())?;
            make_key(character.to_string(), us_code(character), mods, action)?
        }
    };
    Some((key, explicit))
}

/// A legacy single byte below 0x20 or DEL (not ESC), with Alt when an ESC
/// came first. 0x08 is Backspace and 0x0a Enter, as in the guest.
pub fn legacy_control(byte: u8, alt: bool) -> Option<Key> {
    let alt = if alt { mods::ALT } else { 0 };
    let (key, code, mods) = match byte {
        b'\r' | b'\n' => ("Enter".to_owned(), "Enter", alt),
        b'\t' => ("Tab".to_owned(), "Tab", alt),
        0x08 | 0x7f => ("Backspace".to_owned(), "Backspace", alt),
        0x1b => ("Escape".to_owned(), "Escape", alt),
        0x00 => (" ".to_owned(), "Space", alt | mods::CTRL),
        0x01..=0x1a => {
            let letter = char::from(byte + 0x60);
            (letter.to_string(), us_code(letter), alt | mods::CTRL)
        }
        0x1c => ("\\".to_owned(), "Backslash", alt | mods::CTRL),
        0x1d => ("]".to_owned(), "BracketRight", alt | mods::CTRL),
        0x1e => ("^".to_owned(), "", alt | mods::CTRL),
        0x1f => ("_".to_owned(), "", alt | mods::CTRL),
        _ => return None,
    };
    make_key(key, code, mods, KeyAction::Press)
}

/// A typed character, with Alt when an ESC came first. An ASCII capital
/// is the letter with Shift; other characters carry no Shift, since a
/// legacy terminal does not say which keys made them.
pub fn legacy_char(character: char, alt: bool) -> Option<Key> {
    let mut mods = if alt { mods::ALT } else { 0 };
    if character.is_ascii_uppercase() {
        mods |= mods::SHIFT;
    }
    make_key(character.to_string(), us_code(character), mods, KeyAction::Press)
}

/// What Option+key gives on a Mac's US layout, which iTerm2 (Option key
/// "Normal") and Terminal.app send instead of `ESC` + key, with the key of
/// that legacy Alt encoding: the guest's `MAC_OPTION_KEYS`. Only characters
/// nobody types as text are here. Œ (Option+Shift+Q) is the one letter.
/// Letters (œ ø å ß π ƒ), dead keys and signs people type stay text.
const MAC_OPTION_KEYS: [(char, char); 20] = [
    ('\u{a0}', ' '),
    ('\u{152}', 'Q'),
    ('\u{220f}', 'P'),
    ('\u{2211}', 'w'),
    ('\u{2d9}', 'h'),
    ('\u{ac}', 'l'),
    ('\u{2da}', 'k'),
    ('\u{2206}', 'j'),
    ('\u{f8ff}', 'K'),
    ('\u{2c7}', 'T'),
    ('\u{b8}', 'Z'),
    ('\u{222b}', 'b'),
    ('\u{2202}', 'd'),
    ('\u{221a}', 'v'),
    ('\u{25ca}', 'V'),
    ('\u{2db}', 'X'),
    ('\u{2dd}', 'G'),
    ('\u{af}', '<'),
    ('\u{2d8}', '>'),
    ('\u{2044}', '!'),
];

/// The legacy Alt key a Mac Option character stands for.
pub fn mac_option_key(character: char) -> Option<char> {
    MAC_OPTION_KEYS.iter().find(|(option, _)| *option == character).map(|(_, key)| *key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use zydra_proto::validate::NAMED_KEYS;

    /// NAMED_KEYS entries no terminal encoding carries: neither the Kitty
    /// keyboard protocol's functional keys nor a legacy sequence. `Super`
    /// is the web's old name for the key the web now calls `Meta`, which
    /// Kitty's Super key maps to; `Dead` never reaches the client because
    /// the terminal composes.
    const UNREACHABLE: &[&str] = &[
        "Fn", "FnLock", "Super", "Symbol", "SymbolLock", "Copy", "CrSel", "Cut", "EraseEof", "ExSel", "Paste",
        "Redo", "Undo", "Accept", "Again", "Attn", "Cancel", "Execute", "Find", "Finish", "Help", "Play", "Props",
        "Select", "ZoomIn", "ZoomOut", "BrightnessDown", "BrightnessUp", "Eject", "LogOff", "Power", "PowerOff",
        "Hibernate", "Standby", "WakeUp", "AllCandidates", "Alphanumeric", "CodeInput", "Compose", "Convert", "Dead",
        "FinalMode", "GroupFirst", "GroupLast", "GroupNext", "GroupPrevious", "ModeChange", "NextCandidate",
        "NonConvert", "PreviousCandidate", "Process", "SingleCandidate", "HangulMode", "HanjaMode", "JunjaMode",
        "Eisu", "Hankaku", "Hiragana", "HiraganaKatakana", "KanaMode", "KanjiMode", "Katakana", "Romaji", "Zenkaku",
        "ZenkakuHankaku", "Soft1", "Soft2", "Soft3", "Soft4", "ChannelDown", "ChannelUp", "Close", "MailForward",
        "MailReply", "MailSend", "MediaClose", "New", "Open", "Print", "Save", "SpellCheck", "AudioBalanceLeft",
        "AudioBalanceRight", "AudioBassBoostDown", "AudioBassBoostToggle", "AudioBassBoostUp", "AudioFaderFront",
        "AudioFaderRear", "AudioSurroundModeNext", "AudioTrebleDown", "AudioTrebleUp", "MicrophoneToggle",
        "MicrophoneVolumeDown", "MicrophoneVolumeUp", "MicrophoneVolumeMute", "LaunchCalculator", "LaunchCalendar",
        "LaunchContacts", "LaunchMail", "LaunchMediaPlayer", "LaunchMusicPlayer", "LaunchMyComputer", "LaunchPhone",
        "LaunchScreenSaver", "LaunchSpreadsheet", "LaunchWebBrowser", "LaunchWebCam", "LaunchWordProcessor",
        "LaunchApplication1", "LaunchApplication2", "BrowserBack", "BrowserFavorites", "BrowserForward",
        "BrowserHome", "BrowserRefresh", "BrowserSearch", "BrowserStop",
    ];

    fn kitty(params: &str) -> Option<Decoded> {
        KittyKey::parse(params).expect(params).decode(false)
    }

    fn key(params: &str) -> Key {
        match kitty(params) {
            Some(Decoded::Key(key)) => key,
            other => panic!("{params}: {other:?}"),
        }
    }

    fn expect(key: &Key, name: &str, code: &str, mods: u8, text: &str, action: KeyAction) {
        assert_eq!(
            (key.key.as_str(), key.code.as_str(), key.mods, key.text.as_str(), key.action),
            (name, code, mods, text, action),
            "{key:?}"
        );
    }

    #[test]
    fn every_named_key_is_reachable_or_listed_as_unreachable_and_valid() {
        let mut reached = std::collections::BTreeSet::new();
        for codepoint in functional_codes().chain([57388, 57398]) {
            let found = key(&codepoint.to_string());
            found.validate().unwrap_or_else(|error| panic!("{codepoint}: {found:?}: {error}"));
            if is_named(&found.key) {
                assert!(NAMED_KEYS.contains(&found.key.as_str()), "{found:?}");
                reached.insert(found.key);
            }
        }
        for name in NAMED_KEYS {
            assert_ne!(
                reached.contains(*name),
                UNREACHABLE.contains(name),
                "{name}: reachable keys must not be listed as unreachable, and every other must be"
            );
        }
        // The legacy encodings reach a subset of the same names.
        for (params, final_byte, ss3) in
            [("", b'A', false), ("2", b'~', false), ("24", b'~', false), ("", b'P', true), ("", b'E', false)]
        {
            let (codepoint, ..) = legacy_sequence(params, final_byte, ss3).unwrap();
            assert!(reached.contains(functional(codepoint).unwrap().0));
        }
    }

    #[test]
    fn mac_option_characters_are_the_desktops_alt_chords_and_other_ones_type() {
        let mac = |params: &str| match KittyKey::parse(params).expect(params).decode(true) {
            Some(Decoded::Key(key)) => key,
            other => panic!("{params}: {other:?}"),
        };
        // Option+Shift+C (Ç), Option+P (π), Option+Q (œ): layout, launcher, kill.
        expect(&mac("99:67;4;199"), "C", "KeyC", mods::ALT | mods::SHIFT, "", KeyAction::Press);
        expect(&mac("112;3;960"), "p", "KeyP", mods::ALT, "", KeyAction::Press);
        expect(&mac("113;3;339"), "q", "KeyQ", mods::ALT, "", KeyAction::Press);
        // Option+C (ç) has no chord: it types, as does any composed character elsewhere.
        expect(&mac("99;3;231"), "ç", "KeyC", 0, "ç", KeyAction::Press);
        expect(&key("99:67;4;199"), "Ç", "KeyC", mods::SHIFT, "Ç", KeyAction::Press);
        expect(&key("112;3;960"), "π", "KeyP", 0, "π", KeyAction::Press);
        // AltGr (Ctrl+Alt) is never an Option chord.
        expect(&mac("113;7;64"), "@", "KeyQ", 0, "@", KeyAction::Press);
    }

    #[test]
    fn kitty_csi_u_forms() {
        // A plain letter with all keys as escapes and associated text.
        expect(&key("97;;97"), "a", "KeyA", 0, "a", KeyAction::Press);
        // Shift: the shifted key and its text; the code stays the physical key.
        expect(&key("97:65;2;65"), "A", "KeyA", mods::SHIFT, "A", KeyAction::Press);
        expect(&key("49:33;2;33"), "!", "Digit1", mods::SHIFT, "!", KeyAction::Press);
        // Shift without reported alternate keys: the letter's capital.
        expect(&key("97;2"), "A", "KeyA", mods::SHIFT, "A", KeyAction::Press);
        // Ctrl types nothing.
        expect(&key("99;5"), "c", "KeyC", mods::CTRL, "", KeyAction::Press);
        expect(&key("99:67;6"), "C", "KeyC", mods::SHIFT | mods::CTRL, "", KeyAction::Press);
        // Repeat and release event types.
        expect(&key("97;1:2;97"), "a", "KeyA", 0, "a", KeyAction::Repeat);
        expect(&key("97;1:3"), "a", "KeyA", 0, "a", KeyAction::Release);
        // A release that carries several code points of text releases the
        // key; the text was typed with the press.
        expect(&key("97;1:3;97:98"), "a", "KeyA", 0, "a", KeyAction::Release);
        assert_eq!(kitty("0;1:3;26085:26412"), None);
        // The Alt+Shift+Z escape chord in Kitty's encoding.
        let chord = key("122:90;4");
        expect(&chord, "Z", "KeyZ", mods::ALT | mods::SHIFT, "", KeyAction::Press);
        assert!(is_escape_chord(&chord));
        // A Russian layout: the code comes from the base layout key.
        expect(&key("1089::99;5"), "с", "KeyC", mods::CTRL, "", KeyAction::Press);
        expect(&key("1089::99;;1089"), "с", "KeyC", 0, "с", KeyAction::Press);
        // Functional keys, modifiers on them, Caps Lock and Num Lock bits dropped.
        expect(&key("57352;5"), "ArrowUp", "ArrowUp", mods::CTRL, "", KeyAction::Press);
        expect(&key("13;65"), "Enter", "Enter", 0, "", KeyAction::Press);
        expect(&key("27"), "Escape", "Escape", 0, "", KeyAction::Press);
        // A modifier key carries its own bit while down and drops it in its
        // release, whichever way the terminal reports it: Kitty 0.48 sends
        // Alt's press as 57443;3 and its release as 57443;1:3, Kitty 0.26
        // (Debian 12) as 57443 and 57443;3:3.
        expect(&key("57441;2"), "Shift", "ShiftLeft", mods::SHIFT, "", KeyAction::Press);
        expect(&key("57444;9:3"), "Meta", "MetaLeft", 0, "", KeyAction::Release);
        for (press, release) in [("57443;3", "57443;1:3"), ("57443", "57443;3:3")] {
            expect(&key(press), "Alt", "AltLeft", mods::ALT, "", KeyAction::Press);
            expect(&key(release), "Alt", "AltLeft", 0, "", KeyAction::Release);
        }
        // Kitty 0.26's Shift pressed while Alt is down: 57441;3, Alt alone.
        expect(&key("57441;3"), "Shift", "ShiftLeft", mods::ALT | mods::SHIFT, "", KeyAction::Press);
        expect(&key("57390"), "Unidentified", "", 0, "", KeyAction::Press);
        // The keypad types its digit; with Num Lock off it is a navigation key.
        expect(&key("57400;129;49"), "1", "Numpad1", 0, "1", KeyAction::Press);
        expect(&key("57424"), "End", "Numpad1", 0, "", KeyAction::Press);
        expect(&key("32;;32"), " ", "Space", 0, " ", KeyAction::Press);
        // An IME commit: several code points of associated text.
        assert_eq!(kitty("0;;26085:26412"), Some(Decoded::Text("日本".into())));
        // Super with a character key sends nothing, as on the web.
        assert_eq!(kitty("99;9"), None);
        assert_eq!(key("57352;9").mods, mods::SUPER);
        for invalid in ["", "a", "97;0", "97;1:4", "97:1:2:3", "97;1;97;1"] {
            assert!(KittyKey::parse(invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn altgr_and_option_characters_type_their_character_without_chord_modifiers() {
        // German AltGr+Q: Kitty reports the key q with the text @.
        expect(&key("113;1;64"), "@", "KeyQ", 0, "@", KeyAction::Press);
        // Windows reports AltGr as Ctrl+Alt with the text.
        expect(&key("113;7;64"), "@", "KeyQ", 0, "@", KeyAction::Press);
        // Option+E then E composes é in the terminal: plain text.
        expect(&key("101;;233"), "é", "KeyE", 0, "é", KeyAction::Press);
        // Alacritty 0.17 reports the key's own character as associated text
        // with Alt held (recorded 2026-11-09: Alt+x is `CSI 120;3;120u`).
        // That text is the key itself, so Alt is a chord, not AltGr.
        expect(&key("120;3;120"), "x", "KeyX", mods::ALT, "", KeyAction::Press);
        let chord = key("122:90;4;90");
        expect(&chord, "Z", "KeyZ", mods::ALT | mods::SHIFT, "", KeyAction::Press);
        assert!(is_escape_chord(&chord));
        expect(&key("99;5;99"), "c", "KeyC", mods::CTRL, "", KeyAction::Press);
        // A Mac Option character a legacy terminal sends maps to its Alt key.
        assert_eq!(mac_option_key('\u{b8}'), Some('Z'));
        let chord = legacy_char(mac_option_key('\u{b8}').unwrap(), true).unwrap();
        assert!(is_escape_chord(&chord));
        assert_eq!(mac_option_key('\u{152}'), Some('Q'));
        assert_eq!(mac_option_key('é'), None);
        assert_eq!(mac_option_key('ø'), None);
    }

    #[test]
    fn legacy_forms() {
        let legacy = |params: &str, final_byte: u8, ss3: bool| {
            let (codepoint, modifiers, action, _) = legacy_sequence(params, final_byte, ss3).unwrap();
            let (name, code) = functional(codepoint).unwrap();
            make_key(name.into(), code, modifier_bits(modifiers), action).unwrap()
        };
        expect(&legacy("", b'A', false), "ArrowUp", "ArrowUp", 0, "", KeyAction::Press);
        expect(&legacy("", b'D', true), "ArrowLeft", "ArrowLeft", 0, "", KeyAction::Press);
        expect(&legacy("1;5", b'C', false), "ArrowRight", "ArrowRight", mods::CTRL, "", KeyAction::Press);
        expect(&legacy("1;1:3", b'B', false), "ArrowDown", "ArrowDown", 0, "", KeyAction::Release);
        expect(&legacy("", b'Z', false), "Tab", "Tab", mods::SHIFT, "", KeyAction::Press);
        expect(&legacy("", b'Q', true), "F2", "F2", 0, "", KeyAction::Press);
        expect(&legacy("1;2", b'R', false), "F3", "F3", mods::SHIFT, "", KeyAction::Press);
        expect(&legacy("13", b'~', false), "F3", "F3", 0, "", KeyAction::Press);
        expect(&legacy("15", b'~', false), "F5", "F5", 0, "", KeyAction::Press);
        expect(&legacy("24;3", b'~', false), "F12", "F12", mods::ALT, "", KeyAction::Press);
        expect(&legacy("3;9", b'~', false), "Delete", "Delete", mods::SUPER, "", KeyAction::Press);
        expect(&legacy("1", b'~', false), "Home", "Home", 0, "", KeyAction::Press);
        expect(&legacy("8", b'~', false), "End", "End", 0, "", KeyAction::Press);
        expect(&legacy("5", b'~', false), "PageUp", "PageUp", 0, "", KeyAction::Press);
        expect(&legacy("", b'E', false), "Clear", "Numpad5", 0, "", KeyAction::Press);
        for (params, final_byte, ss3) in [("2", b'A', false), ("99", b'~', false), ("", b'Z', true), ("1;x", b'A', false)]
        {
            assert!(legacy_sequence(params, final_byte, ss3).is_none(), "{params:?} {final_byte}");
        }
        // Control bytes.
        expect(&legacy_control(0x03, false).unwrap(), "c", "KeyC", mods::CTRL, "", KeyAction::Press);
        expect(&legacy_control(0x00, false).unwrap(), " ", "Space", mods::CTRL, "", KeyAction::Press);
        expect(&legacy_control(0x1f, false).unwrap(), "_", "", mods::CTRL, "", KeyAction::Press);
        expect(&legacy_control(b'\r', false).unwrap(), "Enter", "Enter", 0, "", KeyAction::Press);
        expect(&legacy_control(0x7f, true).unwrap(), "Backspace", "Backspace", mods::ALT, "", KeyAction::Press);
        expect(&legacy_control(0x01, true).unwrap(), "a", "KeyA", mods::ALT | mods::CTRL, "", KeyAction::Press);
        // Characters.
        expect(&legacy_char('a', false).unwrap(), "a", "KeyA", 0, "a", KeyAction::Press);
        expect(&legacy_char('Q', false).unwrap(), "Q", "KeyQ", mods::SHIFT, "Q", KeyAction::Press);
        expect(&legacy_char('!', false).unwrap(), "!", "", 0, "!", KeyAction::Press);
        expect(&legacy_char('é', false).unwrap(), "é", "", 0, "é", KeyAction::Press);
        expect(&legacy_char('x', true).unwrap(), "x", "KeyX", mods::ALT, "", KeyAction::Press);
        assert!(is_escape_chord(&legacy_char('Z', true).unwrap()));
        assert!(!is_escape_chord(&legacy_char('z', true).unwrap()));
        // modifyOtherKeys.
        let (found, explicit) = modify_other_keys("27;5;105").unwrap();
        expect(&found, "i", "KeyI", mods::CTRL, "", KeyAction::Press);
        assert!(!explicit);
        assert_eq!(modify_other_keys("27;5;13").unwrap().0.key, "Enter");
    }
}
