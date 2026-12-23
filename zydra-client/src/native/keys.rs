// SPDX-License-Identifier: AGPL-3.0-only
//! A window system's key to the protocol's [`Key`]: `code` from the evdev
//! key code (the physical key, as the web's `KeyboardEvent.code` names it),
//! `key` from the keysym the keymap gives with Shift and AltGr applied
//! (a named key's web name, or the character), and the web's rules for
//! `text` and Super through [`make_key`]: the same values the Kitty tier
//! reads from Kitty's keyboard protocol (`term::keymap`).

use zydra_proto::input::{Key, KeyAction};

use crate::term::keymap::make_key;

/// The key for evdev key code `evdev`, keysym `keysym` and modifier bits
/// `mods`, or None for a key the web app would not send.
pub fn key(evdev: u32, keysym: u32, mods: u8, action: KeyAction) -> Option<Key> {
    let name = match named(keysym) {
        Some(name) => name.to_owned(),
        None => {
            let character = xkeysym::Keysym::new(keysym).key_char()?;
            if character.is_control() {
                return None;
            }
            character.to_string()
        }
    };
    make_key(name, code(evdev), mods, action)
}

/// The web name of a keysym that types nothing.
fn named(keysym: u32) -> Option<&'static str> {
    Some(match keysym {
        0xff0d | 0xff8d => "Enter",
        0xff09 | 0xfe20 | 0xff89 => "Tab",
        0xff1b => "Escape",
        0xff08 => "Backspace",
        0xffff | 0xff9f => "Delete",
        0xff63 | 0xff9e => "Insert",
        0xff50 | 0xff95 => "Home",
        0xff57 | 0xff9c => "End",
        0xff55 | 0xff9a => "PageUp",
        0xff56 | 0xff9b => "PageDown",
        0xff51 | 0xff96 => "ArrowLeft",
        0xff52 | 0xff97 => "ArrowUp",
        0xff53 | 0xff98 => "ArrowRight",
        0xff54 | 0xff99 => "ArrowDown",
        0xff9d | 0xff0b => "Clear",
        0xffbe..=0xffd5 => FUNCTION[(keysym - 0xffbe) as usize],
        0xffe1 | 0xffe2 => "Shift",
        0xffe3 | 0xffe4 => "Control",
        0xffe5 => "CapsLock",
        0xffe9 | 0xffea | 0xffe7 | 0xffe8 => "Alt",
        0xffeb | 0xffec => "Meta",
        0xfe03 => "AltGraph",
        0xff7f => "NumLock",
        0xff14 => "ScrollLock",
        0xff61 => "PrintScreen",
        0xff13 => "Pause",
        0xff67 => "ContextMenu",
        0xfe50..=0xfe8f => "Dead",
        _ => return None,
    })
}

const FUNCTION: [&str; 24] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15", "F16", "F17", "F18", "F19", "F20", "F21", "F22", "F23", "F24",
];

/// The web `code` of an evdev key code (`linux/input-event-codes.h`), ""
/// when it has none.
pub fn code(evdev: u32) -> &'static str {
    const ROW1: [&str; 10] = ["Digit1", "Digit2", "Digit3", "Digit4", "Digit5", "Digit6", "Digit7", "Digit8", "Digit9", "Digit0"];
    const QWERTY: [&str; 10] = ["KeyQ", "KeyW", "KeyE", "KeyR", "KeyT", "KeyY", "KeyU", "KeyI", "KeyO", "KeyP"];
    const ASDF: [&str; 9] = ["KeyA", "KeyS", "KeyD", "KeyF", "KeyG", "KeyH", "KeyJ", "KeyK", "KeyL"];
    const ZXCV: [&str; 7] = ["KeyZ", "KeyX", "KeyC", "KeyV", "KeyB", "KeyN", "KeyM"];
    const KEYPAD: [&str; 13] = [
        "Numpad7", "Numpad8", "Numpad9", "NumpadSubtract", "Numpad4", "Numpad5", "Numpad6", "NumpadAdd", "Numpad1", "Numpad2", "Numpad3", "Numpad0", "NumpadDecimal",
    ];
    match evdev {
        1 => "Escape",
        2..=11 => ROW1[(evdev - 2) as usize],
        12 => "Minus",
        13 => "Equal",
        14 => "Backspace",
        15 => "Tab",
        16..=25 => QWERTY[(evdev - 16) as usize],
        26 => "BracketLeft",
        27 => "BracketRight",
        28 => "Enter",
        29 => "ControlLeft",
        30..=38 => ASDF[(evdev - 30) as usize],
        39 => "Semicolon",
        40 => "Quote",
        41 => "Backquote",
        42 => "ShiftLeft",
        43 => "Backslash",
        44..=50 => ZXCV[(evdev - 44) as usize],
        51 => "Comma",
        52 => "Period",
        53 => "Slash",
        54 => "ShiftRight",
        55 => "NumpadMultiply",
        56 => "AltLeft",
        57 => "Space",
        58 => "CapsLock",
        59..=68 => FUNCTION[(evdev - 59) as usize],
        69 => "NumLock",
        70 => "ScrollLock",
        71..=83 => KEYPAD[(evdev - 71) as usize],
        86 => "IntlBackslash",
        87 => "F11",
        88 => "F12",
        96 => "NumpadEnter",
        97 => "ControlRight",
        98 => "NumpadDivide",
        99 => "PrintScreen",
        100 => "AltRight",
        102 => "Home",
        103 => "ArrowUp",
        104 => "PageUp",
        105 => "ArrowLeft",
        106 => "ArrowRight",
        107 => "End",
        108 => "ArrowDown",
        109 => "PageDown",
        110 => "Insert",
        111 => "Delete",
        117 => "NumpadEqual",
        119 => "Pause",
        125 => "MetaLeft",
        126 => "MetaRight",
        127 => "ContextMenu",
        183..=194 => FUNCTION[(evdev - 183 + 12) as usize],
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::keymap::{Decoded, KittyKey};
    use zydra_proto::input::mods;

    /// What the Kitty tier makes of Kitty's report of the same key.
    fn kitty(params: &str) -> Key {
        match KittyKey::parse(params).and_then(|key| key.decode(false)) {
            Some(Decoded::Key(key)) => key,
            other => panic!("{params}: {other:?}"),
        }
    }

    #[test]
    fn keys_match_what_the_kitty_tier_reads_for_the_same_keys() {
        // (evdev, keysym with the modifiers applied, mods, Kitty's CSI u
        // parameters with every key reported and the associated text).
        let cases: &[(&str, u32, u32, u8, &str)] = &[
            ("a", 30, 'a' as u32, 0, "97;;97"),
            ("A", 30, 'A' as u32, mods::SHIFT, "97:65;2;65"),
            ("Alt+h", 35, 'h' as u32, mods::ALT, "104;3"),
            ("Ctrl+C", 46, 'c' as u32, mods::CTRL, "99;5"),
            ("F10", 68, 0xffc7, 0, "57373"),
            ("Enter", 28, 0xff0d, 0, "13"),
            ("Escape", 1, 0xff1b, 0, "27"),
            ("ArrowLeft", 105, 0xff51, 0, "57350"),
            ("Shift+ArrowUp", 103, 0xff52, mods::SHIFT, "57352;2"),
            ("Ctrl+Shift+T", 20, 'T' as u32, mods::CTRL | mods::SHIFT, "116:84;6"),
        ];
        for &(what, evdev, keysym, held, params) in cases {
            assert_eq!(key(evdev, keysym, held, KeyAction::Press), Some(kitty(params)), "{what}");
        }
    }

    #[test]
    fn super_with_a_character_key_and_control_characters_send_nothing() {
        assert_eq!(key(30, 'a' as u32, mods::SUPER, KeyAction::Press), None);
        assert_eq!(key(30, 0x01, 0, KeyAction::Press), None);
        assert!(key(125, 0xffeb, mods::SUPER, KeyAction::Press).is_some_and(|key| key.key == "Meta"));
    }

    #[test]
    fn the_layout_gives_the_character_and_the_physical_key_the_code() {
        // A German layout's Z key types 'y' (evdev 21 is KeyY's place).
        let key = key(21, 'z' as u32, 0, KeyAction::Press).expect("a key");
        assert_eq!((key.key.as_str(), key.code.as_str(), key.text.as_str()), ("z", "KeyY", "z"));
    }
}
