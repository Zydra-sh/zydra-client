// SPDX-License-Identifier: AGPL-3.0-only
use super::*;
use zydra_proto::input::mods::{ALT, CTRL, SHIFT};

fn run(parser: &mut Parser, chunks: &[&[u8]]) -> Vec<Event> {
    let mut out = Vec::new();
    for chunk in chunks {
        parser.feed(chunk, &mut out);
    }
    parser.flush(&mut out);
    out
}

fn parse(bytes: &[u8]) -> Vec<Event> {
    run(&mut Parser::new(), &[bytes])
}

fn kitty_parser() -> Parser {
    let mut parser = Parser::new();
    parser.set_kitty_flags(31);
    parser
}

fn key(name: &str, code: &str, mods: u8, text: &str, action: KeyAction) -> Event {
    Event::Key(Key { key: name.into(), code: code.into(), mods, text: text.into(), action })
}

fn tap(name: &str, code: &str, mods: u8, text: &str) -> [Event; 2] {
    [key(name, code, mods, text, KeyAction::Press), key(name, code, mods, text, KeyAction::Release)]
}

fn paste(text: &str) -> Event {
    Event::Text { text: text.into(), paste: true }
}

/// Feeds `bytes` whole, split in two at every position, and one byte at a
/// time; each must give `expected`.
fn split_anywhere(make: impl Fn() -> Parser, bytes: &[u8], expected: &[Event]) {
    assert_eq!(run(&mut make(), &[bytes]), expected, "whole");
    for at in 0..=bytes.len() {
        let (first, second) = bytes.split_at(at);
        assert_eq!(run(&mut make(), &[first, second]), expected, "split at {at}");
    }
    let bytes: Vec<&[u8]> = bytes.chunks(1).collect();
    assert_eq!(run(&mut make(), &bytes), expected, "byte by byte");
}

/// The replies the probe asks for, as the terminals in `probe.rs`'s tests
/// send them, plus a late DA1 and colour report: none may become input.
const REPLIES: &[&[u8]] = &[
    b"\x1bP>|kitty(0.48.2)\x1b\\",
    b"\x1b_Gi=1879048196;OK\x1b\\",
    b"\x1b]1337;ReportCellSize=17.0;8.0;2.0\x07",
    b"\x1b]99;i=zydra-q:p=?;p=title,body,icon:o=always,unfocused\x1b\\",
    b"\x1b[?2;0;800;528S",
    b"\x1b[?1016;2$y",
    b"\x1b[?2026;2$y",
    b"\x1b[4;720;1440t",
    b"\x1b[6;18;9t",
    b"\x1bP1$r0;38:2::18:52:86m\x1b\\",
    b"\x1b[?62;52;c",
    b"\x1b]11;rgb:1010/1212/1616\x1b\\",
    b"\x1b[>1;4000;29c",
    b"\x1b[12;40R",
];

#[test]
fn a_mixed_legacy_stream_decodes_the_same_however_it_is_split() {
    let mut bytes = Vec::new();
    let mut expected = Vec::new();
    bytes.extend_from_slice("aé\x03\r".as_bytes());
    expected.extend(tap("a", "KeyA", 0, "a"));
    expected.extend(tap("é", "", 0, "é"));
    expected.extend(tap("c", "KeyC", CTRL, ""));
    expected.extend(tap("Enter", "Enter", 0, ""));
    for reply in REPLIES {
        bytes.extend_from_slice(reply);
    }
    bytes.extend_from_slice(b"\x1b[A\x1bOP\x1b[1;5C\x1b[15~\x1bx\x1b[Z");
    expected.extend(tap("ArrowUp", "ArrowUp", 0, ""));
    expected.extend(tap("F1", "F1", 0, ""));
    expected.extend(tap("ArrowRight", "ArrowRight", CTRL, ""));
    expected.extend(tap("F5", "F5", 0, ""));
    expected.extend(tap("x", "KeyX", ALT, ""));
    expected.extend(tap("Tab", "Tab", SHIFT, ""));
    bytes.extend_from_slice(b"\x1b[200~first line\r\nsecond\tline\rthird\x1b[201~");
    expected.push(paste("first line\nsecond\tline\nthird"));
    bytes.extend_from_slice(b"\x1b[<0;10;5M\x1b[<32;11;5M\x1b[<0;11;5m\x1b[<35;12;6M\x1b[<64;12;6M\x1b[<65;1;1M");
    let pos = |col, row| Pos { col, row, pixel: None };
    expected.push(Event::Mouse(Mouse { pos: pos(9, 4), button: Button::Left, action: PointerAction::Press, mods: 0 }));
    expected.push(Event::Mouse(Mouse { pos: pos(10, 4), button: Button::Left, action: PointerAction::Move, mods: 0 }));
    expected.push(Event::Mouse(Mouse { pos: pos(10, 4), button: Button::Left, action: PointerAction::Release, mods: 0 }));
    expected.push(Event::Mouse(Mouse { pos: pos(11, 5), button: Button::None, action: PointerAction::Move, mods: 0 }));
    expected.push(Event::Wheel(Wheel { pos: pos(11, 5), dx: 0, dy: 1, mods: 0 }));
    expected.push(Event::Wheel(Wheel { pos: pos(0, 0), dx: 0, dy: -1, mods: 0 }));
    bytes.extend_from_slice(b"\x1b[O\x1b[I\x1b");
    expected.push(Event::Focus(false));
    expected.push(Event::Focus(true));
    // The trailing lone ESC is Escape once no byte follows in time.
    expected.extend(tap("Escape", "Escape", 0, ""));
    split_anywhere(Parser::new, &bytes, &expected);
}

#[test]
fn a_kitty_stream_reports_releases_and_a_release_repeats_its_press() {
    let mut bytes = Vec::new();
    let mut expected = Vec::new();
    bytes.extend_from_slice(b"\x1b[97;;97u\x1b[97;1:2;97u\x1b[97;1:3u");
    expected.push(key("a", "KeyA", 0, "a", KeyAction::Press));
    expected.push(key("a", "KeyA", 0, "a", KeyAction::Repeat));
    expected.push(key("a", "KeyA", 0, "a", KeyAction::Release));
    // AltGr+Q on a German layout: the release carries no text, and repeats
    // the press's @.
    bytes.extend_from_slice(b"\x1b[113;1;64u\x1b[113;1:3u");
    expected.push(key("@", "KeyQ", 0, "@", KeyAction::Press));
    expected.push(key("@", "KeyQ", 0, "@", KeyAction::Release));
    // Arrows keep their legacy form under the protocol, with event types.
    bytes.extend_from_slice(b"\x1b[1;5A\x1b[1;5:3A\x1b[27u\x1b[27;1:3u");
    expected.push(key("ArrowUp", "ArrowUp", CTRL, "", KeyAction::Press));
    expected.push(key("ArrowUp", "ArrowUp", CTRL, "", KeyAction::Release));
    expected.push(key("Escape", "Escape", 0, "", KeyAction::Press));
    expected.push(key("Escape", "Escape", 0, "", KeyAction::Release));
    // An IME commit of two characters is text, and the paste is one Text.
    bytes.extend_from_slice(b"\x1b[0;;26085:26412u\x1b[200~two\nlines\x1b[201~");
    expected.push(Event::Text { text: "日本".into(), paste: false });
    expected.push(paste("two\nlines"));
    // Alt+Shift+Z, the local escape chord.
    bytes.extend_from_slice(b"\x1b[122:90;4u\x1b[122:90;4:3u");
    expected.push(key("Z", "KeyZ", ALT | SHIFT, "", KeyAction::Press));
    expected.push(key("Z", "KeyZ", ALT | SHIFT, "", KeyAction::Release));
    for reply in REPLIES {
        bytes.extend_from_slice(reply);
    }
    split_anywhere(kitty_parser, &bytes, &expected);
    let events = run(&mut kitty_parser(), &[b"\x1b[122:90;4u"]);
    let Event::Key(chord) = &events[0] else { panic!("{events:?}") };
    assert!(keymap::is_escape_chord(chord));
}

#[test]
fn legacy_terminals_get_a_synthesized_release_for_every_key() {
    assert_eq!(parse(b"\x1b[1;5A"), tap("ArrowUp", "ArrowUp", CTRL, ""));
    // A Kitty sequence while the flags lack event types is a tap too.
    assert_eq!(parse(b"\x1b[99;5u"), tap("c", "KeyC", CTRL, ""));
    assert_eq!(parse(b"Q"), tap("Q", "KeyQ", SHIFT, "Q"));
    // Plain bytes never get a release from the terminal, flags or not.
    assert_eq!(run(&mut kitty_parser(), &[b"x"]), tap("x", "KeyX", 0, "x"));
}

#[test]
fn a_kitty_flags_report_sets_the_flags_and_is_not_input() {
    let mut parser = Parser::new();
    assert!(run(&mut parser, &[b"\x1b[?31u"]).is_empty());
    assert_eq!(parser.kitty_flags(), 31);
    assert_eq!(run(&mut parser, &[b"\x1b[97;;97u"]), [key("a", "KeyA", 0, "a", KeyAction::Press)]);
}

#[test]
fn escape_waits_for_the_rest_of_a_sequence_until_flushed() {
    let mut parser = Parser::new();
    let mut out = Vec::new();
    parser.feed(b"\x1b", &mut out);
    assert!(out.is_empty() && parser.timeout() == Some(ESCAPE_TIMEOUT));
    parser.feed(b"[", &mut out);
    assert!(out.is_empty() && parser.timeout() == Some(ESCAPE_TIMEOUT));
    parser.feed(b"B", &mut out);
    assert_eq!(out, tap("ArrowDown", "ArrowDown", 0, ""));
    assert_eq!(parser.timeout(), None);
    // ESC and an introducer alone are that Alt key.
    assert_eq!(parse(b"\x1b["), tap("[", "BracketLeft", ALT, ""));
    assert_eq!(parse(b"\x1bP"), tap("P", "KeyP", ALT | SHIFT, ""));
    // A reply cut short is dropped, never typed.
    assert!(parse(b"\x1b]11;rgb:1010/12").is_empty());
    assert!(parse(b"\x1b[?62;4").is_empty());
    // Two ESCs: Escape, then whatever the second starts.
    let mut both = tap("Escape", "Escape", 0, "").to_vec();
    both.extend(tap("ArrowUp", "ArrowUp", 0, ""));
    assert_eq!(parse(b"\x1b\x1b[A"), both);
}

/// A reply cut off by the escape timeout or by `MAX_SEQUENCE`: the rest of
/// it, arriving later, is dropped too, never typed.
#[test]
fn the_tail_of_a_cut_off_reply_is_not_typed() {
    let x = tap("x", "KeyX", 0, "x");
    let cases: [(&[u8], &[u8]); 3] = [
        // DA1 split after the escape timeout.
        (b"\x1b[?62;4", b";22cx"),
        // A colour report (OSC, ended by ST, then by BEL).
        (b"\x1b]11;rgb:1010/12", b"12/1414\x1b\\x"),
        (b"\x1b]11;rgb:1010/12", b"12/1414\x07x"),
    ];
    for (head, tail) in cases {
        let mut parser = Parser::new();
        let mut out = Vec::new();
        parser.feed(head, &mut out);
        parser.flush(&mut out);
        parser.feed(tail, &mut out);
        assert_eq!(out, x, "{head:?} {tail:?}");
    }
    // A DCS reply longer than MAX_SEQUENCE.
    let mut parser = Parser::new();
    let mut out = Vec::new();
    let mut long = b"\x1bP>|".to_vec();
    long.resize(MAX_SEQUENCE + 10, b'a');
    parser.feed(&long, &mut out);
    parser.feed(b"more text\x1b\\x", &mut out);
    assert_eq!(out, x);
    // A CSI tail ends at its final byte, and anything that cannot be part
    // of it ends it too: an arrow key right after a cut-off reply is typed.
    let mut parser = Parser::new();
    let mut out = Vec::new();
    parser.feed(b"\x1b[?62;4", &mut out);
    parser.flush(&mut out);
    parser.feed(b";2\x1b[A", &mut out);
    assert_eq!(out, tap("ArrowUp", "ArrowUp", 0, ""));
}

/// Once no byte came for the drain timeout (the next flush), input is
/// typed again.
#[test]
fn a_drained_tail_ends_after_its_timeout() {
    let mut parser = Parser::new();
    let mut out = Vec::new();
    parser.feed(b"\x1b[12", &mut out);
    parser.flush(&mut out);
    assert_eq!(parser.timeout(), Some(DRAIN_TIMEOUT));
    parser.flush(&mut out);
    assert_eq!(parser.timeout(), None);
    parser.feed(b"3", &mut out);
    assert_eq!(out, tap("3", "Digit3", 0, "3"));
}

#[test]
fn an_open_paste_is_never_flushed_and_long_pastes_go_in_pieces() {
    let mut parser = Parser::new();
    let mut out = Vec::new();
    parser.feed(b"\x1b[200~one\r", &mut out);
    assert_eq!(parser.timeout(), None);
    parser.flush(&mut out);
    assert!(out.is_empty());
    parser.feed(b"\ntwo\x1b[20", &mut out);
    parser.feed(b"1~z", &mut out);
    let mut expected = vec![paste("one\ntwo")];
    expected.extend(tap("z", "KeyZ", 0, "z"));
    assert_eq!(out, expected);

    // Over the protocol's limit: pieces of at most MAX_TEXT bytes, cut after
    // a line feed, together the whole text.
    let line = "é".repeat(100) + "\n";
    let text = line.repeat(5 * MAX_TEXT / line.len());
    let mut bytes = b"\x1b[200~".to_vec();
    bytes.extend_from_slice(text.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~");
    for chunk_size in [bytes.len(), 4096, 333] {
        let mut parser = Parser::new();
        let chunks: Vec<&[u8]> = bytes.chunks(chunk_size).collect();
        let events = run(&mut parser, &chunks);
        let mut joined = String::new();
        for event in &events {
            let Event::Text { text, paste: true } = event else { panic!("{event:?}") };
            assert!(text.len() <= MAX_TEXT && text.ends_with('\n'), "{} bytes", text.len());
            joined.push_str(text);
        }
        assert!(events.len() >= 5);
        assert_eq!(joined, text, "{chunk_size}");
    }

    // Controls a paste may carry are removed; the protocol refuses them.
    assert_eq!(parse(b"\x1b[200~a\x07b\x1b\x7fc\xc2\x9bd\xffe\x1b[201~"), [paste("abcd\u{fffd}e")]);
}

#[test]
fn pixel_mouse_reports_give_the_pixel_and_its_cell() {
    let mut parser = Parser::new();
    parser.set_pixel_mouse(Some((9, 18)));
    let events = run(&mut parser, &[b"\x1b[<2;100;40M\x1b[<20;1;1m\x1b[<128;10;10M\x1b[<67;19;19M"]);
    assert_eq!(
        events,
        [
            Event::Mouse(Mouse {
                pos: Pos { col: 11, row: 2, pixel: Some((99, 39)) },
                button: Button::Right,
                action: PointerAction::Press,
                mods: 0,
            }),
            Event::Mouse(Mouse {
                pos: Pos { col: 0, row: 0, pixel: Some((0, 0)) },
                button: Button::Left,
                action: PointerAction::Release,
                mods: SHIFT | CTRL,
            }),
            Event::Mouse(Mouse {
                pos: Pos { col: 1, row: 0, pixel: Some((9, 9)) },
                button: Button::Back,
                action: PointerAction::Press,
                mods: 0,
            }),
            Event::Wheel(Wheel { pos: Pos { col: 2, row: 1, pixel: Some((18, 18)) }, dx: 1, dy: 0, mods: 0 }),
        ]
    );
}

/// Kitty 0.49.2's reports while a button is held and the pointer leaves
/// its window, as a raw dump of its input showed: pixel reports start at 0
/// on the window's first pixel and go negative past its left and top
/// edges. A drag let go there must still end.
#[test]
fn pixel_reports_at_and_past_the_window_edge_still_move_and_release() {
    let mut parser = Parser::new();
    parser.set_pixel_mouse(Some((13, 29)));
    let events = run(&mut parser, &[b"\x1b[<32;0;300M\x1b[<32;-50;300M\x1b[<0;200;-100m"]);
    let held = |col, row, pixel, action| Event::Mouse(Mouse { pos: Pos { col, row, pixel: Some(pixel) }, button: Button::Left, action, mods: 0 });
    assert_eq!(
        events,
        [held(0, 10, (0, 299), PointerAction::Move), held(0, 10, (0, 299), PointerAction::Move), held(15, 0, (199, 0), PointerAction::Release)]
    );
    // A cell report at or before the first cell is on the first cell.
    let first = Event::Mouse(Mouse { pos: Pos { col: 0, row: 4, pixel: None }, button: Button::Left, action: PointerAction::Press, mods: 0 });
    assert_eq!(parse(b"\x1b[<0;0;5M"), [first]);
}

#[test]
fn x10_reports_release_the_button_they_pressed() {
    let events = parse(b"\x1b[M\x22\x25\x26\x1b[M\x23\x25\x26");
    let pos = Pos { col: 4, row: 5, pixel: None };
    assert_eq!(
        events,
        [
            Event::Mouse(Mouse { pos, button: Button::Right, action: PointerAction::Press, mods: 0 }),
            Event::Mouse(Mouse { pos, button: Button::Right, action: PointerAction::Release, mods: 0 }),
        ]
    );
}

#[test]
fn mac_option_characters_alone_are_alt_chords_and_text_otherwise() {
    let mut parser = Parser::new();
    parser.set_option_chords(true);
    let events = run(&mut parser, &["\u{b8}".as_bytes()]);
    let Event::Key(chord) = &events[0] else { panic!("{events:?}") };
    assert!(keymap::is_escape_chord(chord), "{chord:?}");
    // With text around it in the same read, or in a paste, it is text.
    let events = run(&mut parser, &["a\u{2202}".as_bytes()]);
    assert_eq!(events[2], tap("\u{2202}", "", 0, "\u{2202}")[0]);
    assert_eq!(run(&mut parser, &["\x1b[200~\u{2202}\x1b[201~".as_bytes()]), [paste("\u{2202}")]);
    // Off for terminals that name themselves (a layout may type them).
    assert_eq!(parse("\u{2202}".as_bytes()), tap("\u{2202}", "", 0, "\u{2202}"));
}

#[test]
fn f3_with_modifiers_is_a_key_and_a_position_report_is_not() {
    assert_eq!(parse(b"\x1b[1;2R"), tap("F3", "F3", SHIFT, ""));
    assert!(parse(b"\x1b[12;40R").is_empty());
}

#[test]
fn invalid_and_overlong_input_is_dropped() {
    assert_eq!(parse(b"\xff\xfea"), tap("a", "KeyA", 0, "a"));
    // An overlong CSI is dropped up to its final byte (here `b`); what
    // follows is input again.
    let mut overlong = b"\x1b[".to_vec();
    overlong.extend(std::iter::repeat_n(b'1', MAX_SEQUENCE + 1));
    assert_eq!(run(&mut Parser::new(), &[&overlong, b"bc"]), tap("c", "KeyC", 0, "c"));
}
