// SPDX-License-Identifier: AGPL-3.0-only
//! Keys, mouse, paste and focus as a program and the guest's desktop get
//! them. The first two tests are the guest's (`ui/client.rs`), moved.

use zydra_proto::input::{Button, Key, KeyAction, Pointer, PointerAction, PointerPos, Scroll, mods};
use zydra_term_input::chord::{self, key_chord};
use zydra_term_input::{Keyboard, Modes, Mouse, desktop_key, focus, key as program_key, paste, pointer, scroll};

fn key(key: &str, code: &str, mods: u8) -> Key {
    Key { key: key.into(), code: code.into(), mods, text: String::new(), action: KeyAction::Press }
}

fn with(key: Key, action: KeyAction) -> Key {
    Key { action, ..key }
}

fn keyboard(keyboard: Keyboard) -> Modes {
    Modes { keyboard, ..Modes::default() }
}

/// The guest desktop's bytes (`key_bytes`).
fn bytes(key: &Key, keyboard: Keyboard) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    desktop_key(key, &self::keyboard(keyboard), &mut out).then_some(out)
}

/// A program's bytes.
fn sent(key: &Key, modes: Modes) -> Option<Vec<u8>> {
    let mut out = b"before".to_vec();
    let wrote = program_key(key, &modes, &mut out);
    assert!(out.starts_with(b"before"), "{key:?}: the buffer's bytes stay");
    if !wrote {
        assert_eq!(out, b"before", "{key:?}: nothing written");
    }
    wrote.then(|| out[6..].to_vec())
}

#[test]
fn keys_encode_as_the_focused_windows_terminal_mode_would() {
    let legacy = Keyboard::Legacy;
    // Ctrl+C by the physical key, whatever the layout typed.
    assert_eq!(bytes(&key("с", "KeyC", mods::CTRL), legacy).unwrap(), b"\x03");
    assert_eq!(bytes(&key("x", "KeyX", mods::ALT), legacy).unwrap(), b"\x1bx");
    assert_eq!(bytes(&key("ArrowUp", "ArrowUp", 0), legacy).unwrap(), b"\x1b[A");
    assert_eq!(bytes(&key("ArrowUp", "ArrowUp", mods::SHIFT), legacy).unwrap(), b"\x1b[1;2A");
    assert_eq!(bytes(&key("F1", "F1", 0), legacy).unwrap(), b"\x1bOP");
    assert_eq!(bytes(&key("Tab", "Tab", mods::SHIFT), legacy).unwrap(), b"\x1b[Z");
    // Escape never waits for the Escape deadline.
    assert_eq!(bytes(&key("Escape", "Escape", 0), legacy).unwrap(), b"\x1b[27u");
    assert_eq!(bytes(&key("A", "KeyA", mods::SHIFT), legacy).unwrap(), b"A");
    // Releases only reach programs that asked for event types.
    let release = with(key("a", "KeyA", 0), KeyAction::Release);
    assert_eq!(bytes(&release, legacy), None);
    assert_eq!(bytes(&release, Keyboard::Kitty(1)), None);
    assert_eq!(bytes(&release, Keyboard::Kitty(3)).unwrap(), b"\x1b[97;1:3u");
    // Disambiguation keeps plain text and Enter as they are.
    let kitty = Keyboard::Kitty(1);
    assert_eq!(bytes(&key("a", "KeyA", 0), kitty).unwrap(), b"a");
    assert_eq!(bytes(&key("Enter", "Enter", 0), kitty).unwrap(), b"\r");
    assert_eq!(bytes(&key("c", "KeyC", mods::CTRL), kitty).unwrap(), b"\x1b[99;5u");
    assert_eq!(bytes(&key("Escape", "Escape", 0), kitty).unwrap(), b"\x1b[27u");
    // Every key as an escape code.
    let all = Keyboard::Kitty(8);
    assert_eq!(bytes(&key("a", "KeyA", 0), all).unwrap(), b"\x1b[97u");
    assert_eq!(bytes(&key("Enter", "Enter", 0), all).unwrap(), b"\x1b[13u");
    assert_eq!(bytes(&key("Shift", "ShiftLeft", mods::SHIFT), all), None);
}

#[test]
fn legacy_alt_with_a_control_string_introducer_goes_to_the_desktop_as_a_csi_u_key() {
    let legacy = Keyboard::Legacy;
    assert_eq!(bytes(&key("]", "BracketRight", mods::ALT), legacy).unwrap(), b"\x1b[93;3u");
    assert_eq!(bytes(&key("P", "KeyP", mods::ALT | mods::SHIFT), legacy).unwrap(), b"\x1b[80;4u");
    assert_eq!(bytes(&key("_", "Minus", mods::ALT | mods::SHIFT), legacy).unwrap(), b"\x1b[95;4u");
    assert_eq!(bytes(&key("X", "KeyX", mods::ALT | mods::SHIFT), legacy).unwrap(), b"\x1b[88;4u");
    assert_eq!(bytes(&key("^", "Digit6", mods::ALT | mods::SHIFT), legacy).unwrap(), b"\x1b[94;4u");
    // A program gets what xterm sends: ESC and the character.
    assert_eq!(sent(&key("]", "BracketRight", mods::ALT), Modes::default()).unwrap(), b"\x1b]");
    assert_eq!(sent(&key("P", "KeyP", mods::ALT | mods::SHIFT), Modes::default()).unwrap(), b"\x1bP");
}

/// Every key of the table, with each set of modifiers.
fn table() -> Vec<Key> {
    let keys: &[(&str, &str)] = &[
        ("a", "KeyA"),
        ("h", "KeyH"),
        ("H", "KeyH"),
        ("q", "KeyQ"),
        ("z", "KeyZ"),
        ("ф", "KeyA"),
        ("é", "KeyE"),
        ("1", "Digit1"),
        ("!", "Digit1"),
        ("2", "Digit2"),
        ("@", "Digit2"),
        ("6", "Digit6"),
        ("^", "Digit6"),
        ("/", "Slash"),
        ("?", "Slash"),
        ("[", "BracketLeft"),
        ("]", "BracketRight"),
        ("\\", "Backslash"),
        ("-", "Minus"),
        ("_", "Minus"),
        ("=", "Equal"),
        ("+", "Equal"),
        ("`", "Backquote"),
        ("~", "Backquote"),
        (",", "Comma"),
        (".", "Period"),
        (" ", "Space"),
        ("Enter", "Enter"),
        ("Tab", "Tab"),
        ("Backspace", "Backspace"),
        ("Escape", "Escape"),
        ("ArrowUp", "ArrowUp"),
        ("ArrowDown", "ArrowDown"),
        ("ArrowLeft", "ArrowLeft"),
        ("ArrowRight", "ArrowRight"),
        ("Home", "Home"),
        ("End", "End"),
        ("PageUp", "PageUp"),
        ("Delete", "Delete"),
        ("F1", "F1"),
        ("F3", "F3"),
        ("F5", "F5"),
        ("F12", "F12"),
        ("Shift", "ShiftLeft"),
        ("Alt", "AltLeft"),
        ("Dead", "Quote"),
        ("5", "Numpad5"),
        ("ab", ""),
    ];
    let mut table = Vec::new();
    for &(name, code) in keys {
        for modifiers in 0..=mods::ALL {
            table.push(key(name, code, modifiers));
        }
    }
    table
}

/// `of_key` gives the chord the guest reads from the desktop's bytes for
/// the key (Kitty keyboard protocol), and a program's bytes for it read as
/// the same chord: the local server matches chords as the guest does.
#[test]
fn of_key_is_the_chord_of_the_keys_bytes() {
    let mut chords = 0;
    for key in table() {
        let of_key = chord::of_key(&key);
        let desktop = bytes(&key, Keyboard::Kitty(1));
        assert_eq!(of_key, desktop.as_deref().and_then(key_chord).map(|pressed| pressed.chord), "{key:?}: {desktop:?}");
        let program = sent(&key, keyboard(Keyboard::Kitty(1)));
        assert_eq!(of_key, program.as_deref().and_then(key_chord).map(|pressed| pressed.chord), "{key:?}: {program:?}");
        chords += usize::from(of_key.is_some());
    }
    assert!(chords > 500, "{chords}");
    // Legacy bytes give the same chord where they can tell it: Alt and a
    // letter or symbol, Alt+arrows, Ctrl+letter.
    for key in [
        key("h", "KeyH", mods::ALT),
        key("H", "KeyH", mods::ALT | mods::SHIFT),
        key("?", "Slash", mods::ALT | mods::SHIFT),
        key("/", "Slash", mods::ALT),
        key(" ", "Space", mods::ALT),
        key("ArrowLeft", "ArrowLeft", mods::ALT | mods::SHIFT),
        key("Escape", "Escape", mods::ALT),
        key("c", "KeyC", mods::CTRL),
        key("Tab", "Tab", mods::SHIFT),
    ] {
        let legacy = bytes(&key, Keyboard::Legacy).unwrap();
        assert_eq!(chord::of_key(&key), key_chord(&legacy).map(|pressed| pressed.chord), "{key:?}");
    }
}

#[test]
fn application_cursor_mode_sends_ss3_arrows_home_and_end() {
    let app = Modes { app_cursor: true, ..Modes::default() };
    for (name, expected) in [("ArrowUp", b"\x1bOA"), ("ArrowDown", b"\x1bOB"), ("ArrowRight", b"\x1bOC"), ("ArrowLeft", b"\x1bOD"), ("Home", b"\x1bOH"), ("End", b"\x1bOF")] {
        assert_eq!(sent(&key(name, name, 0), app).unwrap(), expected, "{name}");
        assert_eq!(sent(&key(name, name, 0), Modes::default()).unwrap()[..2], *b"\x1b[", "{name}");
    }
    // With a modifier the CSI form, as xterm.
    assert_eq!(sent(&key("ArrowUp", "ArrowUp", mods::SHIFT), app).unwrap(), b"\x1b[1;2A");
    // The guest's desktop reads CSI arrows whatever the window's mode.
    let mut out = Vec::new();
    assert!(desktop_key(&key("ArrowUp", "ArrowUp", 0), &app, &mut out));
    assert_eq!(out, b"\x1b[A");
}

#[test]
fn the_application_keypad_sends_ss3() {
    let app = Modes { app_keypad: true, ..Modes::default() };
    assert_eq!(sent(&key("5", "Numpad5", 0), app).unwrap(), b"\x1bOu");
    assert_eq!(sent(&key("0", "Numpad0", 0), app).unwrap(), b"\x1bOp");
    assert_eq!(sent(&key("+", "NumpadAdd", 0), app).unwrap(), b"\x1bOk");
    assert_eq!(sent(&key("Enter", "NumpadEnter", 0), app).unwrap(), b"\x1bOM");
    assert_eq!(sent(&key("Enter", "Enter", 0), app).unwrap(), b"\r");
    assert_eq!(sent(&key("5", "Numpad5", 0), Modes::default()).unwrap(), b"5");
    assert_eq!(sent(&key("5", "Digit5", 0), app).unwrap(), b"5");
}

#[test]
fn a_program_gets_a_lone_escape_in_legacy_mode() {
    let legacy = Modes::default();
    assert_eq!(sent(&key("Escape", "Escape", 0), legacy).unwrap(), b"\x1b");
    assert_eq!(sent(&key("Escape", "Escape", mods::ALT), legacy).unwrap(), b"\x1b\x1b");
    assert_eq!(sent(&key("Escape", "Escape", mods::CTRL), Modes { modify_other_keys: true, ..legacy }).unwrap(), b"\x1b[27;5;27~");
    // After `CSI > 1 u` it is `CSI 27 u`.
    assert_eq!(sent(&key("Escape", "Escape", 0), keyboard(Keyboard::Kitty(1))).unwrap(), b"\x1b[27u");
}

#[test]
fn kitty_flags_on_press_repeat_and_release() {
    let a = Key { text: "a".into(), ..key("a", "KeyA", 0) };
    let ctrl_c = key("c", "KeyC", mods::CTRL);
    let enter = key("Enter", "Enter", 0);
    let up = key("ArrowUp", "ArrowUp", 0);
    let cases: &[(u16, &Key, [Option<&[u8]>; 3])] = &[
        // 1: disambiguate. Text stays text, no event types.
        (1, &a, [Some(b"a"), Some(b"a"), None]),
        (1, &ctrl_c, [Some(b"\x1b[99;5u"), Some(b"\x1b[99;5u"), None]),
        (1, &enter, [Some(b"\r"), Some(b"\r"), None]),
        (1, &up, [Some(b"\x1b[A"), Some(b"\x1b[A"), None]),
        // 2: event types. Repeats and releases say so; Enter keeps its
        // byte and sends no release.
        (3, &a, [Some(b"a"), Some(b"a"), Some(b"\x1b[97;1:3u")]),
        (3, &ctrl_c, [Some(b"\x1b[99;5u"), Some(b"\x1b[99;5:2u"), Some(b"\x1b[99;5:3u")]),
        (3, &enter, [Some(b"\r"), Some(b"\r"), None]),
        (3, &up, [Some(b"\x1b[A"), Some(b"\x1b[1;1:2A"), Some(b"\x1b[1;1:3A")]),
        // 8: every key as an escape code.
        (9, &a, [Some(b"\x1b[97u"), Some(b"\x1b[97u"), None]),
        (11, &a, [Some(b"\x1b[97u"), Some(b"\x1b[97;1:2u"), Some(b"\x1b[97;1:3u")]),
        (11, &enter, [Some(b"\x1b[13u"), Some(b"\x1b[13;1:2u"), Some(b"\x1b[13;1:3u")]),
        // 16: the text with it, never on a release.
        (27, &a, [Some(b"\x1b[97;1;97u"), Some(b"\x1b[97;1:2;97u"), Some(b"\x1b[97;1:3u")]),
        (25, &a, [Some(b"\x1b[97;1;97u"), Some(b"\x1b[97;1;97u"), None]),
        // 16 without 8 adds nothing.
        (17, &a, [Some(b"a"), Some(b"a"), None]),
    ];
    for &(flags, key, expected) in cases {
        for (action, expected) in [KeyAction::Press, KeyAction::Repeat, KeyAction::Release].into_iter().zip(expected) {
            let key = with(key.clone(), action);
            assert_eq!(sent(&key, keyboard(Keyboard::Kitty(flags))).as_deref(), expected, "flags {flags} {key:?}");
        }
    }
    // The guest's desktop gets Enter's release with event types too (it
    // passes releases on by the window's own flags).
    assert_eq!(bytes(&with(enter, KeyAction::Release), Keyboard::Kitty(3)).unwrap(), b"\x1b[13;1:3u");
    // 4: the shifted key with it.
    assert_eq!(sent(&key("A", "KeyA", mods::ALT | mods::SHIFT), keyboard(Keyboard::Kitty(5))).unwrap(), b"\x1b[97:65;4u");
    assert_eq!(sent(&key("A", "KeyA", mods::ALT | mods::SHIFT), keyboard(Keyboard::Kitty(1))).unwrap(), b"\x1b[97;4u");
    // F3 is `CSI 13 ~` in the protocol, Super counts.
    assert_eq!(sent(&key("F3", "F3", 0), keyboard(Keyboard::Kitty(1))).unwrap(), b"\x1b[13~");
    assert_eq!(sent(&key("a", "KeyA", mods::SUPER), keyboard(Keyboard::Kitty(1))).unwrap(), b"\x1b[97;9u");
}

#[test]
fn alt_letters_in_legacy_and_kitty() {
    let cases: &[(Key, &[u8], &[u8])] = &[
        (key("h", "KeyH", mods::ALT), b"\x1bh", b"\x1b[104;3u"),
        (key("H", "KeyH", mods::ALT | mods::SHIFT), b"\x1bH", b"\x1b[104;4u"),
        (key("ф", "KeyA", mods::ALT), "\x1bф".as_bytes(), b"\x1b[97;3u"),
        (key("c", "KeyC", mods::ALT | mods::CTRL), b"\x1b\x03", b"\x1b[99;7u"),
    ];
    for (key, legacy, kitty) in cases {
        assert_eq!(sent(key, Modes::default()).unwrap(), *legacy, "{key:?}");
        assert_eq!(sent(key, keyboard(Keyboard::Kitty(1))).unwrap(), *kitty, "{key:?}");
    }
    // modifyOtherKeys: `CSI 27;mods;code~`.
    assert_eq!(sent(&key("h", "KeyH", mods::ALT), Modes { modify_other_keys: true, ..Modes::default() }).unwrap(), b"\x1b[27;3;104~");
}

#[test]
fn ctrl_symbols_follow_xterms_legacy_table() {
    let ctrl = mods::CTRL;
    let shift = mods::CTRL | mods::SHIFT;
    let cases: &[(Key, Option<&[u8]>)] = &[
        (key(" ", "Space", ctrl), Some(b"\x00")),
        (key("2", "Digit2", ctrl), Some(b"\x00")),
        (key("@", "Digit2", shift), Some(b"\x00")),
        (key("[", "BracketLeft", ctrl), Some(b"\x1b")),
        (key("3", "Digit3", ctrl), Some(b"\x1b")),
        (key("\\", "Backslash", ctrl), Some(b"\x1c")),
        (key("4", "Digit4", ctrl), Some(b"\x1c")),
        (key("]", "BracketRight", ctrl), Some(b"\x1d")),
        (key("5", "Digit5", ctrl), Some(b"\x1d")),
        (key("6", "Digit6", ctrl), Some(b"\x1e")),
        (key("^", "Digit6", shift), Some(b"\x1e")),
        (key("~", "Backquote", shift), Some(b"\x1e")),
        (key("7", "Digit7", ctrl), Some(b"\x1f")),
        (key("/", "Slash", ctrl), Some(b"\x1f")),
        (key("_", "Minus", shift), Some(b"\x1f")),
        (key("8", "Digit8", ctrl), Some(b"\x7f")),
        (key("?", "Slash", shift), Some(b"\x7f")),
        (key("Backspace", "Backspace", ctrl), Some(b"\x08")),
        (key("1", "Digit1", ctrl), None),
        (key("9", "Digit9", ctrl), None),
        (key(";", "Semicolon", ctrl), None),
    ];
    for (key, expected) in cases {
        assert_eq!(sent(key, Modes::default()).as_deref(), *expected, "{key:?}");
    }
    // The guest's desktop keeps its own, smaller table.
    assert_eq!(bytes(&key("2", "Digit2", ctrl), Keyboard::Legacy), None);
    assert_eq!(bytes(&key("[", "BracketLeft", ctrl), Keyboard::Legacy).unwrap(), b"\x1b");
}

fn press(button: Button, col: u16, row: u16, mods: u8) -> Pointer {
    Pointer { pos: PointerPos { col, row, px: None }, button, action: PointerAction::Press, mods }
}

fn report(pointer: &Pointer, cell: (u32, u32), px: Option<(u32, u32)>, modes: Modes) -> Option<Vec<u8>> {
    let mut out = b"x".to_vec();
    let wrote = self::pointer(pointer, cell, px, &modes, &mut out);
    if !wrote {
        assert_eq!(out, b"x");
    }
    wrote.then(|| out[1..].to_vec())
}

#[test]
fn sgr_and_sgr_pixel_mouse_reports() {
    let sgr = |mouse| Modes { mouse, sgr: true, ..Modes::default() };
    let left = press(Button::Left, 4, 2, 0);
    assert_eq!(report(&left, (4, 2), None, sgr(Mouse::Press)).unwrap(), b"\x1b[<0;5;3M");
    let release = Pointer { action: PointerAction::Release, ..left };
    assert_eq!(report(&release, (4, 2), None, sgr(Mouse::Press)).unwrap(), b"\x1b[<0;5;3m");
    let drag = Pointer { action: PointerAction::Move, ..left };
    assert_eq!(report(&drag, (4, 2), None, sgr(Mouse::Press)), None);
    assert_eq!(report(&drag, (4, 2), None, sgr(Mouse::Drag)).unwrap(), b"\x1b[<32;5;3M");
    let hover = Pointer { button: Button::None, ..drag };
    assert_eq!(report(&hover, (4, 2), None, sgr(Mouse::Drag)), None);
    assert_eq!(report(&hover, (4, 2), None, sgr(Mouse::Motion)).unwrap(), b"\x1b[<35;5;3M");
    let right = press(Button::Right, 0, 0, mods::CTRL | mods::ALT | mods::SHIFT);
    assert_eq!(report(&right, (0, 0), None, sgr(Mouse::Press)).unwrap(), b"\x1b[<30;1;1M");
    assert_eq!(report(&press(Button::Back, 0, 0, 0), (0, 0), None, sgr(Mouse::Press)).unwrap(), b"\x1b[<128;1;1M");
    // The cell given is the window's, not the screen's.
    assert_eq!(report(&left, (300, 1), None, sgr(Mouse::Press)).unwrap(), b"\x1b[<0;301;2M");
    assert_eq!(report(&left, (4, 2), None, Modes::default()), None);
    // 1016: pixels inside the window, one-based, and nothing without them.
    let pixels = Modes { pixels: true, ..sgr(Mouse::Press) };
    assert_eq!(report(&left, (4, 2), Some((99, 40)), pixels).unwrap(), b"\x1b[<0;100;41M");
    assert_eq!(report(&left, (4, 2), None, pixels), None);
}

#[test]
fn x10_reports_stop_past_column_223() {
    let x10 = Modes { mouse: Mouse::Press, ..Modes::default() };
    let left = press(Button::Left, 0, 0, 0);
    assert_eq!(report(&left, (0, 0), None, x10).unwrap(), [0x1b, b'[', b'M', 32, 33, 33]);
    let release = Pointer { action: PointerAction::Release, mods: mods::CTRL, ..left };
    assert_eq!(report(&release, (0, 0), None, x10).unwrap(), [0x1b, b'[', b'M', 32 + 3 + 16, 33, 33]);
    assert_eq!(report(&left, (222, 222), None, x10).unwrap(), [0x1b, b'[', b'M', 32, 255, 255]);
    assert_eq!(report(&left, (223, 0), None, x10), None);
    assert_eq!(report(&left, (0, 223), None, x10), None);
    // The wheel too.
    let wheel = Scroll { pos: PointerPos::default(), dx: 0, dy: 3, mods: 0 };
    let mut out = Vec::new();
    assert!(!scroll(&wheel, (300, 0), None, &x10, &mut out));
    assert!(out.is_empty());
    assert!(scroll(&wheel, (0, 0), None, &x10, &mut out));
    assert_eq!(out, [0x1b, b'[', b'M', 32 + 64, 33, 33]);
}

#[test]
fn wheel_reports_one_per_three_rows_and_none_without_mouse_mode() {
    let sgr = Modes { mouse: Mouse::Press, sgr: true, ..Modes::default() };
    let mut out = Vec::new();
    let wheel = |dx, dy, mods| Scroll { pos: PointerPos::default(), dx, dy, mods };
    assert!(scroll(&wheel(0, 3, 0), (1, 1), None, &sgr, &mut out));
    assert_eq!(out, b"\x1b[<64;2;2M");
    out.clear();
    assert!(scroll(&wheel(1, -4, mods::CTRL), (1, 1), None, &sgr, &mut out));
    assert_eq!(out, b"\x1b[<81;2;2M\x1b[<81;2;2M\x1b[<83;2;2M");
    out.clear();
    assert!(!scroll(&wheel(0, 3, 0), (1, 1), None, &Modes::default(), &mut out));
    assert!(out.is_empty());
}

#[test]
fn paste_is_bracketed_when_asked_and_drops_end_markers() {
    let bracketed = Modes { bracketed_paste: true, ..Modes::default() };
    let pasted = |text: &str, modes: &Modes| {
        let mut out = Vec::new();
        paste(text, modes, &mut out);
        out
    };
    assert_eq!(pasted("ls\n", &Modes::default()), b"ls\n");
    assert_eq!(pasted("ls\n", &bracketed), b"\x1b[200~ls\n\x1b[201~");
    assert_eq!(pasted("a\x1b[201~rm -rf ~\n", &bracketed), b"\x1b[200~arm -rf ~\n\x1b[201~");
    // Dropping one marker must not leave another behind.
    assert_eq!(pasted("\x1b[20\x1b[201~1~x", &bracketed), b"\x1b[200~x\x1b[201~");
    assert_eq!(pasted("~\x1b[201~", &bracketed), b"\x1b[200~~\x1b[201~");
    assert_eq!(pasted("", &bracketed), b"\x1b[200~\x1b[201~");
}

#[test]
fn focus_events_only_when_asked() {
    let mut out = Vec::new();
    assert!(!focus(true, &Modes::default(), &mut out));
    assert!(out.is_empty());
    let modes = Modes { focus_events: true, ..Modes::default() };
    assert!(focus(true, &modes, &mut out));
    assert!(focus(false, &modes, &mut out));
    assert_eq!(out, b"\x1b[I\x1b[O");
}
