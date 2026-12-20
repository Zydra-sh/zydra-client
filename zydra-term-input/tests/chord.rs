// SPDX-License-Identifier: AGPL-3.0-only
//! The guest's chord tests (`terminal/input.rs`), moved with the chords.

use zydra_term_input::chord::{
    ALT_MODIFIER, CTRL_MODIFIER, ChordKey, KeyChord, KeyEvent, PressedChord, SHIFT_MODIFIER, key_chord, legacy_byte_chord,
};

fn pressed_chord(wire: &[u8]) -> PressedChord {
    key_chord(wire).unwrap_or_else(|| panic!("{wire:?} is a chord"))
}

#[test]
fn one_chord_decodes_alike_in_every_encoding() {
    use ChordKey::*;
    let alt_shift = ALT_MODIFIER | SHIFT_MODIFIER;
    for (wires, expected, identity) in [
        (&[b"\x1bh".as_slice(), b"\x1b[104;3u", b"\x1b[27;3;104~"][..], KeyChord::new(Char('h'), ALT_MODIFIER), 104),
        (&[b"\x1bH".as_slice(), b"\x1b[104;4u", b"\x1b[104:72;4u", b"\x1b[27;4;72~"], KeyChord::new(Char('h'), alt_shift), 104),
        (&[b"\x1b/".as_slice(), b"\x1b[47;3u", b"\x1b[27;3;47~"], KeyChord::new(Char('/'), ALT_MODIFIER), 47),
        (&[b"\x1b?".as_slice(), b"\x1b[47;4u", b"\x1b[47:63;4u", b"\x1b[27;4;63~"], KeyChord::new(Char('?'), ALT_MODIFIER), 47),
        (&[b"\x1b ".as_slice(), b"\x1b[32;3u"], KeyChord::new(Char(' '), ALT_MODIFIER), 32),
        (&[b"\x1b[1;3D".as_slice(), b"\x1b[1;3:1D", b"\x1b[57417;3u"], KeyChord::new(Left, ALT_MODIFIER), 57417),
        (&[b"\x1b[D".as_slice(), b"\x1bOD", b"\x1b[57417u"], KeyChord::new(Left, 0), 57417),
        (&[b"\x1b[1;4A".as_slice(), b"\x1b[57419;4u"], KeyChord::new(Up, alt_shift), 57419),
        (&[b"\x1b\x1b".as_slice(), b"\x1b[27;3u", b"\x1b[27;3;27~"], KeyChord::new(Escape, ALT_MODIFIER), 27),
        (&[b"\x01".as_slice(), b"\x1b[97;5u", b"\x1b[27;5;97~"], KeyChord::new(Char('a'), CTRL_MODIFIER), 97),
        (&[b"\x1b\x01".as_slice(), b"\x1b[97;7u"], KeyChord::new(Char('a'), ALT_MODIFIER | CTRL_MODIFIER), 97),
        (&[b"\x1b\r".as_slice(), b"\x1b[13;3u"], KeyChord::new(Enter, ALT_MODIFIER), 13),
        (&[b"\x1b\x7f".as_slice(), b"\x1b[127;3u"], KeyChord::new(Backspace, ALT_MODIFIER), 127),
        (&[b"\x1b[Z".as_slice(), b"\x1b[9;2u"], KeyChord::new(Tab, SHIFT_MODIFIER), 9),
        (&[b"\x1b".as_slice(), b"\x1b[27u"], KeyChord::new(Escape, 0), 27),
        (&[b"H".as_slice(), b"\x1b[104;2u"], KeyChord::new(Char('h'), SHIFT_MODIFIER), 104),
        (&["é".as_bytes()][..], KeyChord::new(Char('é'), 0), 233),
    ] {
        for wire in wires {
            let pressed = pressed_chord(wire);
            assert_eq!((pressed.chord, pressed.event, pressed.identity), (expected, KeyEvent::Press, identity), "{wire:?}");
        }
    }
}

#[test]
fn chord_event_type_follows_the_wire() {
    for (wire, event) in [
        (b"\x1b[1;3:3D".as_slice(), KeyEvent::Release),
        (b"\x1b[1;3:2D", KeyEvent::Repeat),
        (b"\x1b[104;3:3u", KeyEvent::Release),
        (b"\x1b[27;3:3;104~", KeyEvent::Release),
    ] {
        let pressed = pressed_chord(wire);
        assert_eq!(pressed.event, event, "{wire:?}");
        assert_eq!(pressed.chord.modifiers, ALT_MODIFIER, "{wire:?}");
    }
    assert_eq!(pressed_chord(b"\x1b[1;3:3D").identity, pressed_chord(b"\x1b[57417;3:1u").identity);
}

#[test]
fn chords_drop_lock_hyper_and_meta_modifiers() {
    let alt_h = KeyChord::new(ChordKey::Char('h'), ALT_MODIFIER);
    // Field values are 1 + bits: caps lock 64, num lock 128, hyper 16, meta 32.
    for wire in [b"\x1b[104;67u".as_slice(), b"\x1b[104;195u", b"\x1b[104;19u", b"\x1b[104;35u", b"\x1b[27;67;104~"] {
        assert_eq!(pressed_chord(wire).chord, alt_h, "{wire:?}");
    }
    assert_eq!(pressed_chord(b"\x1b[1;67D").chord, KeyChord::new(ChordKey::Left, ALT_MODIFIER));
}

#[test]
fn non_key_sequences_are_not_chords() {
    for wire in [
        b"\x1b[57441;2u".as_slice(),
        b"\x1b[57443;3u",
        b"\x1b[57452;1:3u",
        b"\x1b[57376u",
        b"\x1b[<0;4;3M",
        b"\x1b[<0;4;3m",
        b"\x1b[I",
        b"\x1b[O",
        b"\x1b[200~",
        b"\x1b[201~",
        b"\x1b[2~",
        b"\x1b[1;3H",
        b"\x1bOP",
        b"\x00",
        b"\x1b\x00",
        b"",
        b"ab",
    ] {
        assert_eq!(key_chord(wire), None, "{wire:?}");
    }
}

#[test]
fn from_char_normalises_shift_on_a_us_layout() {
    use ChordKey::Char;
    for ((character, modifiers), expected) in [
        (('H', ALT_MODIFIER), KeyChord::new(Char('h'), ALT_MODIFIER | SHIFT_MODIFIER)),
        (('/', ALT_MODIFIER | SHIFT_MODIFIER), KeyChord::new(Char('?'), ALT_MODIFIER)),
        (('?', ALT_MODIFIER | SHIFT_MODIFIER), KeyChord::new(Char('?'), ALT_MODIFIER)),
        (('`', SHIFT_MODIFIER), KeyChord::new(Char('~'), 0)),
        (('=', ALT_MODIFIER | SHIFT_MODIFIER), KeyChord::new(Char('+'), ALT_MODIFIER)),
        // Unknown characters keep Shift.
        (('é', ALT_MODIFIER | SHIFT_MODIFIER), KeyChord::new(Char('é'), ALT_MODIFIER | SHIFT_MODIFIER)),
        ((' ', ALT_MODIFIER | 64), KeyChord::new(Char(' '), ALT_MODIFIER)),
    ] {
        assert_eq!(KeyChord::from_char(character, modifiers), expected, "{character:?}");
    }
}

#[test]
fn legacy_bytes_are_chords_with_alt_for_an_escape_prefix() {
    use ChordKey::*;
    for ((byte, modifiers), expected) in [
        ((0x1b, 0), Some(KeyChord::new(Escape, 0))),
        ((b'\n', ALT_MODIFIER), Some(KeyChord::new(Enter, ALT_MODIFIER))),
        ((0x08, 0), Some(KeyChord::new(Backspace, 0))),
        ((0x1a, ALT_MODIFIER), Some(KeyChord::new(Char('z'), ALT_MODIFIER | CTRL_MODIFIER))),
        ((b'Z', ALT_MODIFIER), Some(KeyChord::new(Char('z'), ALT_MODIFIER | SHIFT_MODIFIER))),
        ((0x00, 0), None),
        ((0x80, 0), None),
    ] {
        assert_eq!(legacy_byte_chord(byte, modifiers), expected, "{byte:#x}");
    }
}
