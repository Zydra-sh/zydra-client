// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

fn kitty_reply(result: &str) -> Vec<u8> {
    format!("\x1b_Gi={KITTY_PROBE_ID};{result}\x1b\\").into_bytes()
}

fn env() -> Env {
    Env { term: Some("xterm-256color".into()), ..Env::default() }
}

struct Expect {
    tier: GraphicsTier,
    terminal: Terminal,
    truecolor: bool,
}

const fn expect(tier: GraphicsTier, terminal: Terminal, truecolor: bool) -> Expect {
    Expect { tier, terminal, truecolor }
}

/// Replies from real terminals in the order they answer, DA1 last. The
/// guest's captures (2026-10-16, nixpkgs builds) answer XTVERSION, the
/// iTerm2 cell size query, the Kitty query, XTSMGRAPHICS and DA1.
fn captured() -> Vec<(&'static str, Vec<Vec<u8>>, Expect)> {
    vec![
        (
            "kitty",
            vec![b"\x1bP>|kitty(0.48.2)\x1b\\".to_vec(), kitty_reply("OK"), b"\x1b[?62;52;c".to_vec()],
            expect(GraphicsTier::Kitty, Terminal::Kitty, true),
        ),
        (
            "wezterm",
            vec![
                b"\x1bP>|WezTerm 0-unstable-2026-03-31\x1b\\".to_vec(),
                b"\x1b]1337;ReportCellSize=16.5;7.5;1.3\x1b\\".to_vec(),
                kitty_reply("OK"),
                b"\x1b[?2;0;800;528S".to_vec(),
                b"\x1b[?65;4;6;18;22;52c".to_vec(),
            ],
            expect(GraphicsTier::Kitty, Terminal::WezTerm, true),
        ),
        (
            "ghostty (the guest's profile table measurement)",
            vec![b"\x1bP>|ghostty 1.3.1\x1b\\".to_vec(), kitty_reply("OK"), b"\x1b[?62;22;52c".to_vec()],
            expect(GraphicsTier::Kitty, Terminal::Ghostty, true),
        ),
        (
            "konsole",
            vec![
                b"\x1bP>|Konsole 26.04.3\x1b\\".to_vec(),
                b"\x1b]1337;ReportCellSize=14.0;10.0;1.0\x07".to_vec(),
                kitty_reply("OK"),
                b"\x1b[?2;0;16384;16384S".to_vec(),
                b"\x1b[?62;1;4c".to_vec(),
            ],
            expect(GraphicsTier::Kitty, Terminal::Konsole, true),
        ),
        (
            "iterm2 (documented replies, no Mac here)",
            vec![
                b"\x1bP>|iTerm2 3.6.6\x1b\\".to_vec(),
                b"\x1b]1337;ReportCellSize=17.0;8.0;2.0\x07".to_vec(),
                b"\x1b[?2;0;2048;2048S".to_vec(),
                b"\x1b[?62;4c".to_vec(),
            ],
            expect(GraphicsTier::Iterm, Terminal::Iterm, true),
        ),
        (
            "foot",
            vec![b"\x1bP>|foot(1.16.2)\x1b\\".to_vec(), b"\x1b[?2;0;1000;1000S".to_vec(), b"\x1b[?62;4;22c".to_vec()],
            expect(GraphicsTier::Sixel, Terminal::Foot, true),
        ),
        (
            "xterm vt340",
            vec![
                b"\x1bP>|XTerm(410)\x1b\\".to_vec(),
                b"\x1b[?2;0;480;312S".to_vec(),
                b"\x1b[?63;1;2;3;4;6;9;15;16;17;22;28;29c".to_vec(),
            ],
            expect(GraphicsTier::Sixel, Terminal::Xterm, false),
        ),
        (
            "windows terminal (documented replies, no Windows here)",
            vec![
                b"\x1bP>|WindowsTerminal 1.24.0\x1b\\".to_vec(),
                b"\x1b[?61;4;6;7;14;21;22;23;24;28;32;42;52c".to_vec(),
            ],
            expect(GraphicsTier::Sixel, Terminal::Windows, true),
        ),
        (
            "tmux in kitty",
            vec![b"\x1bP>|tmux 3.6a\x1b\\".to_vec(), b"\x1b[?2;3;0S".to_vec(), b"\x1b[?1;2;4c".to_vec()],
            expect(GraphicsTier::Text, Terminal::Multiplexer, false),
        ),
        ("alacritty", vec![b"\x1b[?6c".to_vec()], expect(GraphicsTier::Text, Terminal::Unknown, false)),
        (
            "kitty query rejected",
            vec![kitty_reply("ENOTSUP:unsupported"), b"\x1b[?62;c".to_vec()],
            expect(GraphicsTier::Text, Terminal::Unknown, false),
        ),
    ]
}

#[test]
fn recorded_replies_pick_the_tier_and_keys_pass_through_in_order_however_split() {
    let start = Instant::now();
    for (name, replies, expected) in captured() {
        let mut wire = b"ab".to_vec();
        let mut keys = b"ab".to_vec();
        for reply in &replies {
            wire.extend_from_slice(reply);
            wire.extend_from_slice(b"\x1b[A");
            keys.extend_from_slice(b"\x1b[A");
        }
        wire.extend_from_slice(b"\r\x1b");
        keys.extend_from_slice(b"\r\x1b");
        for chunk_size in [wire.len(), 1, 3, 7] {
            let mut probe = Probe::new(env(), start);
            let mut passed = Vec::new();
            for chunk in wire.chunks(chunk_size) {
                if !probe.answered() {
                    assert_eq!(probe.finish(start), None, "{name}: done before DA1");
                }
                passed.extend(probe.feed(chunk));
            }
            assert_eq!(passed, keys, "{name} in {chunk_size} byte reads");
            let found = probe.finish(start).unwrap_or_else(|| panic!("{name}: no answer"));
            assert!(found.answered, "{name}");
            assert_eq!(found.profile.tier, expected.tier, "{name}");
            assert_eq!(found.identity.terminal, expected.terminal, "{name}");
            assert_eq!(found.truecolor, expected.truecolor, "{name}");
            assert_eq!(probe.replies().len(), replies.len(), "{name}");
        }
    }
}

/// What this probe's own request got from real terminals on Xvfb
/// (2026-11-09, nixpkgs builds, read with `examples/probe`), replies in
/// arrival order.
fn recorded_full_request() -> Vec<(&'static str, &'static [u8], Capabilities)> {
    let kitty_notify = NotifySupport { osc: 99, icon: true, unfocused: true };
    let identity = |report: &str| Identity::from_xtversion(report);
    let profile = |report: &str, advertised| Profile::choose(identity(report), advertised);
    let graphics = |kitty, iterm, sixel| Advertised { kitty, iterm, sixel };
    vec![
        (
            "kitty 0.48.2",
            b"\x1bP>|kitty(0.48.2)\x1b\\\x1b_Gi=1879048196;OK\x1b\\\
              \x1b]99;i=zydra-q:p=?;a=focus,report:o=always,unfocused,invisible:u=0,1,2:p=title,body,?,close,icon,alive,buttons:c=1:w=1:s=system,silent,error,info,question,warn,warning\x1b\\\
              \x1b[?1016;2$y\x1b[?2026;2$y\x1b[?1036;0$y\x1b[?1039;0$y\x1b[?0u\x1b[4;1062;1920t\x1b[6;18;15t\
              \x1bP1$r0;38:2:18:52:86m\x1b\\\x1b[?62;52;c",
            Capabilities {
                identity: identity("kitty(0.48.2)"),
                profile: profile("kitty(0.48.2)", graphics(true, false, false)),
                truecolor: true,
                sync_updates: true,
                pixel_mouse: true,
                kitty_keyboard: true,
                cell_pixels: Some((15, 18)),
                text_area_pixels: Some((1920, 1062)),
                notify: kitty_notify,
                osc52: true,
                answered: true,
                ..Capabilities::default()
            },
        ),
        (
            "xterm 410 (-ti vt340)",
            b"\x1bP>|XTerm(410)\x1b\\\x1b[?2;0;1000;456S\x1b[?1016;2$y\x1b[?2026;0$y\x1b[?1036;2$y\x1b[?1039;2$y\
              \x1b[4;456;1200t\x1b[6;19;15t\x1bP1$r0;38:2::18:52:86m\x1b\\\x1b[?63;1;2;3;4;6;9;15;16;17;22;28;29c",
            Capabilities {
                identity: identity("XTerm(410)"),
                profile: profile("XTerm(410)", graphics(false, false, true)),
                truecolor: true,
                pixel_mouse: true,
                meta_sends_escape_off: true,
                alt_sends_escape_off: true,
                cell_pixels: Some((15, 19)),
                text_area_pixels: Some((1200, 456)),
                answered: true,
                ..Capabilities::default()
            },
        ),
        (
            "wezterm 0-unstable-2026-03-31",
            b"\x1bP>|WezTerm 0-unstable-2026-03-31\x1b\\\x1b]1337;ReportCellSize=16.5;7.5;1.3\x1b\\\
              \x1b_Gi=1879048196;OK\x1b\\\x1b[?2;0;800;528S\x1b[?1016;2$y\x1b[?2026;2$y\x1b[?1036;0$y\x1b[?1039;0$y\
              \x1b[4;528;800t\x1b[6;22;10t\x1bP0$r\x1b\\\x1b[?65;4;6;18;22;52c",
            Capabilities {
                identity: identity("WezTerm 0-unstable-2026-03-31"),
                profile: profile("WezTerm 0-unstable-2026-03-31", graphics(true, true, true)),
                truecolor: true,
                sync_updates: true,
                pixel_mouse: true,
                cell_pixels: Some((10, 22)),
                text_area_pixels: Some((800, 528)),
                notify: NotifySupport { osc: 777, ..NotifySupport::default() },
                osc52: true,
                answered: true,
                ..Capabilities::default()
            },
        ),
        (
            "alacritty 0.17",
            b"\x1b[?1016;0$y\x1b[?2026;2$y\x1b[?1036;0$y\x1b[?1039;0$y\x1b[?0u\x1b[4;594;800t\x1b[?6c",
            Capabilities {
                profile: profile("", graphics(false, false, false)),
                sync_updates: true,
                kitty_keyboard: true,
                text_area_pixels: Some((800, 594)),
                answered: true,
                ..Capabilities::default()
            },
        ),
    ]
}

#[test]
fn the_probes_own_recordings_of_real_terminals_give_their_capabilities() {
    let start = Instant::now();
    for (name, wire, expected) in recorded_full_request() {
        for chunk_size in [wire.len(), 1, 5] {
            let mut probe = Probe::new(env(), start);
            let mut passed = Vec::new();
            for chunk in wire.chunks(chunk_size) {
                passed.extend(probe.feed(chunk));
            }
            assert!(passed.is_empty(), "{name}: {:?}", String::from_utf8_lossy(&passed));
            assert_eq!(probe.finish(start), Some(expected), "{name} in {chunk_size} byte reads");
        }
    }
}

#[test]
fn a_terminal_that_never_answers_gets_text_with_256_colours_at_the_deadline() {
    let start = Instant::now();
    let truecolor_env = Env { colorterm: Some("truecolor".into()), ..env() };
    let mut probe = Probe::new(truecolor_env, start);
    // An XTVERSION reply and a reply prefix arrive, DA1 never does.
    probe.heard(start);
    assert_eq!(probe.feed(b"x\x1bP>|kitty(0.48.2)\x1b\\\x1b]11;rgb:10"), b"x");
    assert_eq!(probe.finish(start + DEADLINE - Duration::from_millis(1)), None);
    let found = probe.finish(start + DEADLINE).expect("the deadline ends the probe");
    assert!(!found.answered);
    assert_eq!(found.profile.tier, GraphicsTier::Text);
    assert!(!found.truecolor, "256 colours, whatever COLORTERM says");
    assert!(!found.kitty_keyboard && !found.pixel_mouse && !found.sync_updates);
    // The identity it did learn still decides Option characters.
    assert_eq!(found.identity.terminal, Terminal::Kitty);
    // The held reply prefix goes to the input parser, which drops it.
    assert_eq!(probe.take_pending(), b"\x1b]11;rgb:10");
}

/// The replies Kitty 0.48.2 gives the full request, colours included.
const KITTY_WIRE: &[u8] = b"\x1bP>|kitty(0.48.2)\x1b\\\x1b_Gi=1879048196;OK\x1b\\\x1b[?1016;2$y\x1b[?2026;2$y\x1b[?0u\x1b[6;18;9t\
    \x1b]10;rgb:dddd/dddd/dddd\x1b\\\x1b]11;rgb:0000/0000/0000\x1b\\\x1bP1$r0;38:2:18:52:86m\x1b\\\x1b[?62;52;c";

/// A machine under load or a slow SSH hop: the terminal answers long after
/// the old 300 ms, and the probe waits for DA1 and keeps everything.
#[test]
fn a_late_answer_keeps_the_tier_and_the_colours() {
    let start = Instant::now();
    let mut probe = Probe::new(env(), start);
    assert_eq!(probe.finish(start + Duration::from_millis(800)), None, "still waiting for DA1");
    probe.heard(start + Duration::from_millis(800));
    assert!(probe.feed(KITTY_WIRE).is_empty());
    let found = probe.finish(start + Duration::from_millis(800)).expect("answered");
    assert_eq!(found.profile.tier, GraphicsTier::Kitty);
    assert!(found.truecolor && found.sync_updates && found.kitty_keyboard);
    assert_eq!(found.colors.map(|colors| colors.canvas), Some([0; 3]));
}

/// Kitty starting with the client as its own program sends nothing until
/// its window is up, 3.5 s on a loaded machine: a silent terminal gets
/// `SILENT_DEADLINE`, and once it speaks `DEADLINE` more for DA1.
#[test]
fn a_terminal_silent_for_4_s_keeps_the_tier_and_the_colours() {
    let start = Instant::now();
    let late = start + Duration::from_secs(4);
    let mut probe = Probe::new(env(), start);
    assert_eq!(probe.deadline(), start + SILENT_DEADLINE);
    assert_eq!(probe.finish(late), None, "silent: still waiting at 4 s");
    let (head, tail) = KITTY_WIRE.split_at(12);
    probe.heard(late);
    assert!(probe.feed(head).is_empty());
    assert_eq!(probe.deadline(), late + DEADLINE);
    assert_eq!(probe.finish(late + DEADLINE - Duration::from_millis(1)), None);
    probe.heard(late + Duration::from_millis(5));
    assert!(probe.feed(tail).is_empty());
    let found = probe.finish(late + Duration::from_millis(5)).expect("answered");
    assert_eq!(found.profile.tier, GraphicsTier::Kitty);
    assert!(found.truecolor && found.sync_updates);
    assert_eq!(found.colors.map(|colors| colors.foreground), Some([0xdd; 3]));
    // One that never sends anything gets the text tier at SILENT_DEADLINE.
    let silent = Probe::new(env(), start);
    assert_eq!(silent.finish(start + SILENT_DEADLINE - Duration::from_millis(1)), None);
    assert!(!silent.finish(start + SILENT_DEADLINE).expect("the deadline").answered);
}

/// The same through [`run`], the replies 800 ms late; a reply that comes
/// out of order just after DA1 is still taken, and a key typed then passes.
#[tokio::test(flavor = "current_thread")]
async fn run_waits_for_a_late_da1_and_its_stragglers() {
    let (send, mut input) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(800)).await;
        let _ = send.send(KITTY_WIRE.to_vec());
        let _ = send.send(b"\x1b]4;4;#89b4fa\x1b\\x".to_vec());
        tokio::time::sleep(Duration::from_secs(5)).await;
    });
    let started = Instant::now();
    let (found, _, passed) = run(&mut Vec::new(), &mut input, env(), None).await.expect("the probe");
    assert!(started.elapsed() >= Duration::from_millis(800));
    assert_eq!(found.profile.tier, GraphicsTier::Kitty);
    assert!(found.truecolor && found.sync_updates);
    assert_eq!(found.colors.map(|colors| colors.ui_accent), Some([0x89, 0xb4, 0xfa]), "the straggler counts");
    assert_eq!(passed, b"x");
}

#[test]
fn truecolour_comes_from_colorterm_xtversion_or_the_decrqss_round_trip() {
    let start = Instant::now();
    let answer = |env: Env, replies: &[&[u8]]| {
        let mut probe = Probe::new(env, start);
        for reply in replies {
            assert!(probe.feed(reply).is_empty(), "{:?}", String::from_utf8_lossy(reply));
        }
        assert!(probe.feed(b"\x1b[?62;22c").is_empty());
        probe.finish(start).expect("answered").truecolor
    };
    let colorterm = |value: &str| Env { colorterm: Some(value.into()), ..env() };
    assert!(answer(colorterm("truecolor"), &[]));
    assert!(answer(colorterm("24bit"), &[]));
    assert!(!answer(colorterm("256"), &[]));
    assert!(!answer(env(), &[]));
    assert!(answer(env(), &[b"\x1bP>|foot(1.27.0)\x1b\\"]));
    assert!(!answer(env(), &[b"\x1bP>|XTerm(410)\x1b\\"]));
    // TERM_PROGRAM names a program, but only XTVERSION counts here.
    assert!(!answer(Env { term_program: Some("iTerm.app".into()), ..env() }, &[]));
    // The round trip: the colour set before DECRQSS comes back in any of
    // the forms terminals write.
    for echo in [
        b"\x1bP1$r0;38:2::18:52:86m\x1b\\".as_slice(),
        b"\x1bP1$r0;38:2:18:52:86m\x1b\\",
        b"\x1bP1$r38;2;18;52;86m\x1b\\",
        b"\x1bP1$r0;38:2:0:18:52:86m\x1b\\",
    ] {
        assert!(answer(env(), &[b"\x1bP>|XTerm(410)\x1b\\", echo]), "{:?}", String::from_utf8_lossy(echo));
    }
    // A terminal that kept the nearest palette colour, or has no report.
    for echo in [b"\x1bP1$r0;38;5;24m\x1b\\".as_slice(), b"\x1bP0$r\x1b\\", b"\x1bP1$r0;38:2::18:52:87m\x1b\\"] {
        assert!(!answer(env(), &[echo]), "{:?}", String::from_utf8_lossy(echo));
    }
}

#[test]
fn modes_keyboard_cell_size_and_notifications_come_from_their_replies() {
    let start = Instant::now();
    let mut probe = Probe::new(env(), start);
    for reply in [
        b"\x1bP>|kitty(0.48.2)\x1b\\".as_slice(),
        b"\x1b[?1016;2$y",
        b"\x1b[?2026;4$y",
        // xterm's defaults: metaSendsEscape off, altSendsEscape set by the user.
        b"\x1b[?1036;2$y",
        b"\x1b[?1039;1$y",
        b"\x1b[?0u",
        b"\x1b[6;18;9t",
        b"\x1b[4;720;1440t",
        b"\x1b]99;i=zydra-q:p=?;a=focus,report:o=always,unfocused:p=title,body,icon\x1b\\",
        b"\x1b[?62;52;c",
    ] {
        assert!(probe.feed(reply).is_empty());
    }
    let found = probe.finish(start).expect("answered");
    assert!(found.pixel_mouse && !found.sync_updates && found.kitty_keyboard);
    assert!(found.meta_sends_escape_off && !found.alt_sends_escape_off);
    assert_eq!(found.cell_pixels, Some((9, 18)));
    assert_eq!(found.text_area_pixels, Some((1440, 720)));
    assert_eq!(found.notify, NotifySupport { osc: 99, icon: true, unfocused: true });
    assert!(found.osc52);
    assert!(!found.option_characters());
    // Malformed reports set nothing; someone else's notification reply is
    // not ours, and Windows Terminal gets no OSC 52 writes (the guest's rule).
    let mut probe = Probe::new(env(), start);
    for reply in [
        b"\x1bP>|WindowsTerminal 1.24.0\x1b\\".as_slice(),
        b"\x1b[?1016$y",
        b"\x1b[?;u",
        b"\x1b[6;0;9t",
        b"\x1b[6;18;9;1t",
        b"\x1b]99;i=other:p=?;p=icon\x1b\\",
        b"\x1b[?61;4c",
    ] {
        assert!(probe.feed(reply).is_empty());
    }
    let found = probe.finish(start).expect("answered");
    assert!(!found.pixel_mouse && !found.kitty_keyboard);
    assert_eq!(found.cell_pixels, None);
    assert_eq!(found.notify.osc, 0);
    assert!(!found.osc52);
}

#[test]
fn the_terminals_colours_come_from_its_osc_10_11_and_4_replies() {
    let start = Instant::now();
    let mut probe = Probe::new(env(), start);
    for reply in [
        b"\x1b]10;rgb:dddd/dddd/dddd\x1b\\".as_slice(),
        b"\x1b]11;rgb:1e/1e/2e\x07",
        b"\x1b]4;4;#89b4fa\x1b\\",
        b"\x1b]4;8;rgb:5/5/7\x1b\\",
        b"\x1b]4;1;invalid\x1b\\",
        b"\x1b[?62;52;c",
    ] {
        assert!(probe.feed(reply).is_empty());
    }
    let colors = probe.finish(start).expect("answered").colors.expect("the colours");
    assert_eq!(colors.foreground, [0xdd, 0xdd, 0xdd]);
    assert_eq!(colors.canvas, [0x1e, 0x1e, 0x2e]);
    // The accent is palette 4; the chrome palette 8, one hex digit a channel.
    assert_eq!(colors.ui_accent, [0x89, 0xb4, 0xfa]);
    assert_eq!(colors.chrome, [0x55, 0x55, 0x77, 255]);
    // What it did not report (an invalid report included) stays xterm's.
    assert_eq!(colors.palette[1], zydra_desktop_paint::palette::indexed_color(1));
    // Without its background the terminal's colours are unknown.
    let mut probe = Probe::new(env(), start);
    assert!(probe.feed(b"\x1b]10;rgb:dddd/dddd/dddd\x1b\\\x1b[?62c").is_empty());
    assert_eq!(probe.finish(start).expect("answered").colors, None);
}

#[test]
fn the_environment_names_the_terminal_while_xtversion_does_not() {
    let start = Instant::now();
    let identity = |env: Env| {
        let mut probe = Probe::new(env, start);
        probe.feed(b"\x1b[?62c");
        probe.finish(start).expect("answered").identity.terminal
    };
    assert_eq!(identity(Env { term_program: Some("WezTerm".into()), ..env() }), Terminal::WezTerm);
    assert_eq!(identity(Env { wt_session: true, ..env() }), Terminal::Windows);
    assert_eq!(identity(Env { term_program: Some("Apple_Terminal".into()), ..env() }), Terminal::Unknown);
    let mut probe = Probe::new(Env { term_program: Some("WezTerm".into()), ..env() }, start);
    probe.feed(b"\x1bP>|kitty(0.48.2)\x1b\\\x1b[?62c");
    assert_eq!(probe.finish(start).unwrap().identity.terminal, Terminal::Kitty);
}

#[test]
fn the_request_asks_everything_before_the_da1_sentinel() {
    let request = Probe::request(Some("/zydra-probe"));
    let at = |needle: &[u8]| {
        request
            .windows(needle.len())
            .position(|window| window == needle)
            .unwrap_or_else(|| panic!("{:?} missing", String::from_utf8_lossy(needle)))
    };
    assert!(request.starts_with(b"\x1b[>0q"), "XTVERSION first");
    assert!(request.ends_with(b"\x1b[c"), "DA1 last");
    let da1 = request.len() - 3;
    for query in [
        b"\x1b]1337;ReportCellSize\x1b\\".as_slice(),
        b"a=q,t=d",
        b"\x1b[?2;1;0S",
        b"\x1b]99;i=zydra-q:p=?;\x1b\\",
        b"\x1b[?1016$p",
        b"\x1b[?2026$p",
        b"\x1b[?1036$p",
        b"\x1b[?1039$p",
        b"\x1b[?u",
        b"\x1b[14t",
        b"\x1b[16t",
        b"\x1bP$qm\x1b\\",
    ] {
        assert!(at(query) < da1);
    }
    for query in [b"\x1b]10;?\x1b\\".as_slice(), b"\x1b]11;?\x1b\\", b"\x1b]4;0;?\x1b\\", b"\x1b]4;15;?\x1b\\"] {
        assert!(at(query) < da1);
    }
    // The truecolour test colour is set before DECRQSS and reset after it.
    assert!(at(b"\x1b[38;2;18;52;86m") < at(b"\x1bP$qm") && at(b"\x1bP$qm") < at(b"\x1b[m\x1b[c"));
    // The Kitty queries (`t=d`, then `t=s`) are the only APCs, between a
    // title push and pop: tmux makes an APC the pane's title, and its
    // title stack restores it.
    let apc = at(b"\x1b_G");
    assert_eq!(request.windows(2).filter(|window| *window == b"\x1b_").count(), 2, "two APCs");
    assert!(at(b"\x1b[22;0t") < apc && apc < at(b"a=q,t=d") && at(b"a=q,t=d") < at(b"a=q,t=s") && at(b"a=q,t=s") < at(b"\x1b[23;0t"), "the Kitty queries between a title push and pop");
    assert_eq!(Probe::request(None).windows(2).filter(|window| *window == b"\x1b_").count(), 1, "no shared memory query without its object");
}

#[test]
fn non_terminals_and_dumb_terminals_are_refused_unless_dumping() {
    assert_eq!(preflight(&env(), true, true, false), Ok(()));
    assert_eq!(preflight(&env(), false, true, false), Err(Refusal::NotATerminal));
    assert_eq!(preflight(&env(), true, false, false), Err(Refusal::NotATerminal));
    assert_eq!(preflight(&env(), false, false, true), Ok(()));
    let dumb = Env { term: Some("dumb".into()), ..Env::default() };
    assert_eq!(preflight(&dumb, true, true, false), Err(Refusal::DumbTerminal));
    assert_eq!(preflight(&dumb, false, false, true), Ok(()));
    assert!(Refusal::DumbTerminal.to_string().contains("ssh zydra.sh"));
    // Windows sets no TERM; that is not dumb.
    assert_eq!(preflight(&Env::default(), true, true, false), Ok(()));
}

/// Kitty on this computer reads the shared memory query's pixel and says
/// OK; over SSH it cannot (ENOENT), and a terminal without Kitty graphics
/// never gets shared memory.
#[test]
fn shared_memory_is_used_only_when_the_terminal_read_it() {
    let start = Instant::now();
    let answer = |shm: &str, kitty: &str| {
        let mut probe = Probe::new(env(), start);
        let mut wire = kitty_reply(kitty);
        wire.extend_from_slice(format!("\x1b_Gi={KITTY_SHM_PROBE_ID};{shm}\x1b\\\x1b[?62c").as_bytes());
        assert!(probe.feed(&wire).is_empty());
        probe.finish(start).unwrap().shm
    };
    assert!(answer("OK", "OK"));
    assert!(!answer("ENOENT:no such file", "OK"));
    assert!(!answer("OK", "EINVAL:no graphics"));
    let request = Probe::request(Some("/zydra-1-0"));
    assert!(request.windows(5).any(|window| window == b"a=q,t"), "{:?}", String::from_utf8_lossy(&request));
    assert!(String::from_utf8_lossy(&request).contains("t=s,f=32;L3p5ZHJhLTEtMA=="));
}
