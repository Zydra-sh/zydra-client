// SPDX-License-Identifier: AGPL-3.0-only
//! Local integrations, end to end: `zydra` in a pseudo-terminal against the
//! fake front door (`common::fake_server`), the terminal
//! answering the probe as Kitty 0.40.1 does (OSC 99 notifications, OSC 52
//! and OSC 22 pointer shapes).
//!
//! - A `Copy` from the server reaches this computer's clipboard: through
//!   arboard where a display is present (read back with arboard), as OSC 52
//!   without one.
//! - A stream with C0, C1 and ESC in a window title, pane rows, a
//!   notification, link targets and a close reason leaves, on every tier,
//!   output whose escape sequences are all the client's own: no OSC 52, no
//!   title change, no DCS but a Sixel image, OSC 8 only for the http link,
//!   notifications and pointer shapes in the client's own words. The local
//!   menu shows the hostile title as text.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::fake_server::{FakeServer, Setup, Stream, key, write_key};
use common::pty::{Pty, shows_the_shell};
use zydra_proto::control::{Close, close};
use zydra_proto::mirror::Mirror;
use zydra_proto::pane::{Hyperlink, Pane, PaneDelta, PaneOp};
use zydra_proto::scene::{Content, Notification, PointerShape, Scene, SceneDelta, SceneOp};
use zydra_proto::{ClipboardMessage, ClipboardTarget, Control, Message, Row, Run, Style};

const ENROLLED: u8 = 1;
const COLS: u16 = 100;
const ROWS: u16 = 30;
/// Kitty 0.40.1's answers to the probe that matter here: XTVERSION, the
/// OSC 99 support reply and DA1. No `CSI ? u`, so keys stay legacy
/// (Alt+Shift+Z is `ESC Z`).
const KITTY_REPLIES: &[u8] = b"\x1bP>|kitty(0.40.1)\x1b\\\x1b]99;i=zydra-q:p=?;p=title,body:o=always,unfocused\x1b\\\x1b[?62;52;c";
/// The probe's last query: what the client writes after it is its own
/// drawing.
const DA1: &[u8] = b"\x1b[c";
const ALT_Z: &[u8] = b"\x1bZ";

/// Every hostile string: an OSC 0 title, an OSC 52 clipboard write, a DCS,
/// C1 CSI and OSC as UTF-8, ST, BEL, BS and SO. 38 characters, so as a row
/// it fits the recording's 43-column pane beside 5 one-cell links (each
/// control takes a cell, as `unicode-width` counts it).
const HOSTILE: &str = "T0\u{1b}]0;pw\u{7}\u{1b}]52;c;aGk=\u{7}\u{1b}P+q\u{1b}\\\u{9b}2J\u{9d}x\u{9c}\u{7}\u{8}\u{e}T1";
const HOSTILE_TITLE: &str = "W\u{1b}]2;pwned-title\u{7}\u{9d}0;x\u{9c}Z";
const SAFE_LINK: &str = "https://zydra.sh/safe-link";

/// What [`zydra`'s `CellText`] keeps of `text`: no C0, DEL or C1.
fn visible(text: &str) -> String {
    text.chars().filter(|char| !matches!(u32::from(*char), 0x00..=0x1f | 0x7f..=0x9f)).collect()
}

/// A private home holding the enrolled key and the fake server's host key.
struct Home(PathBuf);

impl Home {
    fn new(name: &str, server: &FakeServer) -> Self {
        let home = std::env::temp_dir().join(format!("zydra-local-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        write_key(&home, "identity", &key(ENROLLED));
        std::fs::write(home.join("known_hosts"), server.known_hosts()).unwrap();
        Self(home)
    }

    /// `zydra` against `server` in a pseudo-terminal that answers the
    /// probe as Kitty, with `env` added to its environment.
    fn zydra(&self, server: &FakeServer, extra: &[&str], env: &[(&str, &OsStr)]) -> Pty {
        let port = server.port().to_string();
        let (identity, known_hosts, log) = (self.0.join("identity"), self.0.join("known_hosts"), self.0.join("zydra.log"));
        let mut args: Vec<&OsStr> = ["--host", "127.0.0.1", "--port", &port, "--fallback-port", &port].map(OsStr::new).into();
        args.extend([OsStr::new("--identity"), identity.as_os_str(), OsStr::new("--known-hosts"), known_hosts.as_os_str()]);
        args.extend([OsStr::new("--log"), log.as_os_str()]);
        args.extend(extra.iter().map(OsStr::new));
        // Kitty's replies come with the DA1 answer, in the order a terminal
        // sends them, so the probe's DA1 fence never ends before them (it
        // did on GitHub's macos-15: the client probed no Kitty and sent no
        // pointer shapes).
        let pty = Pty::spawn_answering(Path::new(env!("CARGO_BIN_EXE_zydra")), &args, &self.0, env, COLS, ROWS, KITTY_REPLIES);
        until_raw(&pty, "the alternate screen", |raw| contains(raw, b"\x1b[?1049h"));
        pty
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.0.join("zydra.log")).unwrap_or_default()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

fn until_raw(pty: &Pty, what: &str, done: impl Fn(&[u8]) -> bool) {
    let deadline = Instant::now() + common::pty::DEADLINE;
    while !done(&pty.raw()) {
        assert!(Instant::now() < deadline, "no {what}; the output:\n{:?}", String::from_utf8_lossy(&pty.raw()));
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// [`Pty::until`] that also shows the client's log on failure.
fn until_screen(pty: &Pty, home: &Home, what: &str, done: impl Fn(&vt100::Screen) -> bool) {
    let deadline = Instant::now() + common::pty::DEADLINE;
    while !pty.screen(&done) {
        assert!(
            Instant::now() < deadline,
            "no {what}; the screen:\n{}\nthe log:\n{}\nthe output's end:\n{:?}",
            pty.contents(),
            home.log(),
            String::from_utf8_lossy(&pty.raw()[pty.raw().len().saturating_sub(4000)..])
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

async fn serve() -> FakeServer {
    FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![Stream::load("desktop")] }).await
}

fn copy(text: &str) -> Message {
    Message::Clipboard(ClipboardMessage::Copy { target: ClipboardTarget::Clipboard, text: text.into() })
}

/// The OSC 52 the client writes for `text`.
fn osc52(text: &str) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = b"\x1b]52;c;".to_vec();
    for chunk in text.as_bytes().chunks(3) {
        let group = chunk.iter().enumerate().fold(0u32, |group, (index, byte)| group | u32::from(*byte) << (16 - 8 * index));
        for index in 0..4 {
            out.push(if index <= chunk.len() { ALPHABET[(group >> (18 - 6 * index) & 63) as usize] } else { b'=' });
        }
    }
    out.extend_from_slice(b"\x1b\\");
    out
}

/// Linux and the BSDs only: on macOS (and Windows) the system clipboard is
/// always there, so a copy never falls back to OSC 52 (`display_present` in
/// src/local/clipboard.rs). GitHub's macos-15 runner failed it, 2026-12-12.
#[cfg(not(target_os = "macos"))]
#[tokio::test(flavor = "multi_thread")]
async fn without_a_display_a_copy_goes_to_the_terminal_as_osc_52() {
    let server = serve().await;
    let home = Home::new("osc52", &server);
    let mut zydra = home.zydra(&server, &[], &[]);
    until_screen(&zydra, &home, "the shell's screen", shows_the_shell);
    let text = "zydra copy \u{2713} \u{1b}]2;x\u{7} line\nnext";
    server.send(&copy(text));
    until_raw(&zydra, "the OSC 52", |raw| contains(raw, &osc52(text)));
    // The menu's Detach leaves; the desktop keeps running.
    zydra.write(ALT_Z);
    until_screen(&zydra, &home, "the menu", |screen| screen.contents().contains("Detach · the desktop keeps running"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert!(home.log().contains("to Clipboard: Terminal"), "{}", home.log());
}

/// arboard on the display this test runs under: Wayland's data control
/// protocol or X11. Skipped (with a line on stderr) without a display.
#[tokio::test(flavor = "multi_thread")]
async fn with_a_display_a_copy_reaches_the_system_clipboard() {
    let display: Vec<(&str, std::ffi::OsString)> = ["WAYLAND_DISPLAY", "DISPLAY", "XDG_RUNTIME_DIR", "XAUTHORITY"]
        .into_iter()
        .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
        .collect();
    if !display.iter().any(|(name, _)| matches!(*name, "WAYLAND_DISPLAY" | "DISPLAY")) {
        eprintln!("no display: the arboard check needs WAYLAND_DISPLAY or DISPLAY");
        return;
    }
    let mut clipboard = arboard::Clipboard::new().expect("this test's own clipboard connection");
    let server = serve().await;
    let home = Home::new("arboard", &server);
    let env: Vec<(&str, &OsStr)> = display.iter().map(|(name, value)| (*name, value.as_os_str())).collect();
    let mut zydra = home.zydra(&server, &[], &env);
    until_screen(&zydra, &home, "the shell's screen", shows_the_shell);
    let text = format!("zydra clipboard check {} \u{2713}", std::process::id());
    server.send(&copy(&text));
    // Read back while zydra runs: it serves the selection until it quits.
    let deadline = Instant::now() + common::pty::DEADLINE;
    loop {
        if clipboard.get_text().ok().as_deref() == Some(text.as_str()) {
            break;
        }
        assert!(Instant::now() < deadline, "the clipboard never held the copy; log:\n{}", home.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!contains(&zydra.raw(), b"\x1b]52;"), "no OSC 52 when the system clipboard took it");
    zydra.write(ALT_Z);
    until_screen(&zydra, &home, "the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
    assert!(home.log().contains("to Clipboard: System"), "{}", home.log());
}

/// The scene and pane deltas that follow what `stream` left: a hostile
/// title on the focused window, a hostile notification, the pointer as a
/// hand, and the focused pane's first row with hostile text and four
/// links, one of them safe.
fn hostile_deltas(stream: &Stream) -> Vec<Message> {
    let mut mirror = Mirror::new();
    for message in stream.messages() {
        mirror.apply(&message);
    }
    let scene = mirror.scene().expect("the recording's scene");
    let window = scene.windows.iter().find(|window| Some(window.handle) == scene.focus).expect("a focused window");
    let Content::Cells { pane } = window.content else { panic!("the focused window shows a pane") };
    let revision = mirror.pane(pane).expect("the focused pane").revision();
    let notification = Notification { id: 990_001, window: None, app: format!("app{HOSTILE}"), title: format!("N{HOSTILE}"), body: format!("B{HOSTILE}") };
    let scene = Message::Scene(Scene::Delta(SceneDelta {
        revision: scene.revision + 1,
        ops: vec![
            SceneOp::Title { window: window.handle, title: HOSTILE_TITLE.into() },
            SceneOp::Notify(notification),
            SceneOp::Pointer(PointerShape::HAND),
        ],
    }));
    let run = |text: &str, cols: u16, link: u32| Run { style: Style::default(), text: text.into(), cols, link };
    let links = [
        (9001, format!("https://ok.example/{HOSTILE}")),
        (9002, "javascript:alert(1)".to_owned()),
        (9003, SAFE_LINK.to_owned()),
        (9004, "\u{9d}8;;https://evil.example/\u{9c}".to_owned()),
        (9005, "file:///etc/passwd".to_owned()),
    ];
    let mut ops: Vec<PaneOp> = links.iter().map(|(id, uri)| PaneOp::Link(Hyperlink { id: *id, uri: uri.clone() })).collect();
    // The recording's pane is 43 columns wide: a row past it would be cut
    // to blanks by the mirror.
    let cols = u16::try_from(HOSTILE.chars().count()).unwrap();
    assert!(cols + 5 <= 43);
    let mut runs = vec![run(HOSTILE, cols, 0)];
    runs.extend(links.iter().zip(["A", "B", "C", "D", "E"]).map(|((id, _), text)| run(text, 1, *id)));
    ops.push(PaneOp::Rows { first: 0, rows: vec![Row { runs, wrapped: false }] });
    let pane = Message::Pane(Pane::Delta(PaneDelta { pane, revision: revision + 1, ops }));
    // The deltas fit what the recording left: a mirror takes them whole.
    let deltas = vec![scene, pane];
    for delta in &deltas {
        assert_eq!(mirror.apply(delta).resync, [], "{delta:?}");
    }
    deltas
}

/// One unit of the client's output.
#[derive(Debug)]
enum Unit<'a> {
    Text(char),
    Control(u8),
    /// ESC and one final byte.
    Escape(u8),
    /// Any CSI: the client's own, as nothing from the stream holds ESC.
    Csi,
    Osc(&'a [u8]),
    Dcs(&'a [u8]),
    Apc(&'a [u8]),
    /// SOS or PM.
    Other(&'a [u8]),
}

/// Splits `bytes` into text and escape sequences; an error for bytes no
/// terminal reads the same way (bad UTF-8, an unfinished sequence, ESC or
/// a control inside a string).
fn units(mut bytes: &[u8]) -> Result<Vec<Unit<'_>>, String> {
    let mut units = Vec::new();
    while let Some(&first) = bytes.first() {
        if first != 0x1b {
            if first < 0x20 || first == 0x7f {
                units.push(Unit::Control(first));
                bytes = &bytes[1..];
                continue;
            }
            let length = match first {
                0x00..=0x7f => 1,
                0xc0..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf7 => 4,
                _ => return Err(format!("a stray byte {first:#x}")),
            };
            let text = bytes.get(..length).and_then(|text| std::str::from_utf8(text).ok()).ok_or_else(|| format!("bad UTF-8 at {:?}", &bytes[..bytes.len().min(4)]))?;
            units.push(Unit::Text(text.chars().next().unwrap()));
            bytes = &bytes[length..];
            continue;
        }
        let Some(&kind) = bytes.get(1) else { return Err("a lone ESC at the end".into()) };
        match kind {
            b'[' => {
                let end = bytes[2..].iter().position(|byte| (0x40..=0x7e).contains(byte)).ok_or("an unfinished CSI")? + 2;
                if bytes[2..end].iter().any(|byte| !(0x20..=0x3f).contains(byte)) {
                    return Err(format!("a CSI with stray bytes: {:?}", String::from_utf8_lossy(&bytes[..=end])));
                }
                units.push(Unit::Csi);
                bytes = &bytes[end + 1..];
            }
            b']' | b'P' | b'_' | b'^' | b'X' => {
                let body = &bytes[2..];
                let mut end = None;
                for (index, byte) in body.iter().enumerate() {
                    match byte {
                        0x07 if kind == b']' => {
                            end = Some((index, 1));
                            break;
                        }
                        0x1b if body.get(index + 1) == Some(&b'\\') => {
                            end = Some((index, 2));
                            break;
                        }
                        0x1b => return Err("ESC inside a string sequence".into()),
                        0x00..=0x1f | 0x7f => return Err(format!("control {byte:#x} inside a string sequence")),
                        _ => {}
                    }
                }
                let (length, terminator) = end.ok_or("an unfinished string sequence")?;
                let content = &body[..length];
                if std::str::from_utf8(content).map_err(|_| "a string sequence that is not UTF-8")?.chars().any(|char| char.is_control()) {
                    return Err("a C1 control inside a string sequence".into());
                }
                units.push(match kind {
                    b']' => Unit::Osc(content),
                    b'P' => Unit::Dcs(content),
                    b'_' => Unit::Apc(content),
                    _ => Unit::Other(content),
                });
                bytes = &body[length + terminator..];
            }
            final_byte => {
                units.push(Unit::Escape(final_byte));
                bytes = &bytes[2..];
            }
        }
    }
    Ok(units)
}

/// What a parse of the client's drawing found, after the probe.
#[derive(Debug, Default)]
struct Found {
    links: Vec<String>,
    pointers: Vec<String>,
    notifications: Vec<String>,
    /// The presenter's own image sequences: Sixel DCS, iTerm2 OSC 1337,
    /// Kitty APC.
    images: usize,
}

/// Checks every escape sequence after the probe is one the client writes
/// itself; returns the links, pointer names and notifications.
fn client_sequences_only(raw: &[u8], tier: &str) -> Found {
    let start = raw.windows(DA1.len()).position(|window| window == DA1).expect("the probe's DA1") + DA1.len();
    let units = units(&raw[start..]).unwrap_or_else(|error| panic!("{error}; the output:\n{:?}", String::from_utf8_lossy(raw)));
    let mut found = Found::default();
    for unit in &units {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        match unit {
            Unit::Text(char) => assert!(!(0x80..=0x9f).contains(&u32::from(*char)), "a C1 control {char:?} as text"),
            Unit::Control(byte) => assert!(matches!(byte, b'\r' | b'\n' | b'\x08'), "control {byte:#x} in the output"),
            Unit::Escape(byte) => assert!(matches!(byte, b'7' | b'8' | b'=' | b'>'), "ESC {:?} in the output", char::from(*byte)),
            Unit::Csi => {}
            Unit::Osc(body) => {
                let body = text(body);
                let (number, rest) = body.split_once(';').unwrap_or((body.as_str(), ""));
                match number {
                    "8" => {
                        let (params, target) = rest.split_once(';').expect("OSC 8 params;target");
                        assert!(params.is_empty(), "OSC 8 params {params:?}");
                        if !target.is_empty() {
                            found.links.push(target.to_owned());
                        }
                    }
                    "22" => found.pointers.push(rest.to_owned()),
                    "99" => found.notifications.push(rest.to_owned()),
                    "1337" if tier == "iterm" && rest.starts_with("File=") => found.images += 1,
                    _ => panic!("OSC {body:?} in the output"),
                }
            }
            Unit::Dcs(body) => {
                let params_end = body.iter().position(|byte| !matches!(byte, b'0'..=b'9' | b';')).unwrap_or(body.len());
                assert!(tier == "sixel" && body.get(params_end) == Some(&b'q'), "DCS {:?} in the output", text(body));
                found.images += 1;
            }
            Unit::Apc(body) => {
                assert!(tier == "kitty" && body.first() == Some(&b'G'), "APC {:?} in the output", text(body));
                found.images += 1;
            }
            Unit::Other(body) => panic!("SOS or PM {:?} in the output", text(body)),
        }
    }
    found
}

async fn hostile_stream_draws_only_the_clients_sequences(tier: &str) {
    let stream = Stream::load("desktop");
    let deltas = hostile_deltas(&stream);
    let server = FakeServer::start(Setup { accepted: key(ENROLLED).public_key().clone(), streams: vec![stream] }).await;
    let home = Home::new(&format!("hostile-{tier}"), &server);
    let mut zydra = home.zydra(&server, &["--tier", tier], &[]);
    until_screen(&zydra, &home, "the shell's screen", shows_the_shell);
    for delta in &deltas {
        server.send(delta);
    }
    until_screen(&zydra, &home, "the hostile row as text", |screen| {
        let text = screen.contents();
        ["T0", "]0;pw", "]52;c;aGk=", "P+q", "T1"].iter().all(|part| text.contains(part))
    });
    until_raw(&zydra, "the notification", |raw| contains(raw, b"\x1b]99;"));

    // The plain view's window list shows the title as text.
    zydra.write(ALT_Z);
    until_screen(&zydra, &home, "the menu", |screen| screen.contents().contains("Plain view · off"));
    zydra.write(b"p");
    zydra.write(ALT_Z);
    until_screen(&zydra, &home, "the window list", |screen| screen.contents().contains("Plain view · on"));
    let title = visible(HOSTILE_TITLE);
    let listed = zydra.contents();
    // Its row in the list: the chip with its digit is a picture in the Kitty tier.
    assert!(listed.lines().any(|line| line.contains(&title) && (tier == "kitty" || (1..=9).any(|number| line.contains(&format!("[{number}]"))))), "{listed}");
    zydra.write(ALT_Z);
    until_screen(&zydra, &home, "the menu closed", |screen| !screen.contents().contains("Plain view"));

    // A close reason is shown as text too. (`LEFT` now ends a cloud client
    // with its own line; a protocol error stops on the Disconnected card.)
    server.send(&Message::Control(Control::Close(Close { code: close::PROTOCOL_ERROR, reason: format!("R{HOSTILE}") })));
    until_screen(&zydra, &home, "the close reason", |screen| screen.contents().contains("Disconnected") && screen.contents().contains("reconnect"));
    zydra.write(b"q");
    assert_eq!(zydra.wait(), 0, "{}", home.log());

    let found = client_sequences_only(&zydra.raw(), tier);
    // Every redraw of the row writes it again; no other target ever.
    assert!(!found.links.is_empty() && found.links.iter().all(|link| link == SAFE_LINK), "only the safe link is written: {found:?}");
    assert!(found.pointers.iter().any(|name| name == "pointer"), "{found:?}");
    assert_eq!(found.pointers.last().map(String::as_str), Some(""), "the pointer is given back on quit: {found:?}");
    let expected = [format!("a=-focus:o=unfocused:d=0;{}", visible(&format!("N{HOSTILE}"))), format!("a=-focus:p=body;{}", visible(&format!("B{HOSTILE}")))];
    assert_eq!(found.notifications, expected, "{found:?}");
    // The image tiers drew the recording's pixel window: their own image
    // sequences went through the same check.
    if matches!(tier, "sixel" | "iterm") {
        assert!(found.images > 0, "{tier}: no image sequence in the output");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_stream_draws_only_the_clients_sequences_in_the_text_tier() {
    hostile_stream_draws_only_the_clients_sequences("text").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_stream_draws_only_the_clients_sequences_in_the_kitty_tier() {
    hostile_stream_draws_only_the_clients_sequences("kitty").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_stream_draws_only_the_clients_sequences_in_the_iterm_tier() {
    hostile_stream_draws_only_the_clients_sequences("iterm").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hostile_stream_draws_only_the_clients_sequences_in_the_sixel_tier() {
    hostile_stream_draws_only_the_clients_sequences("sixel").await;
}

#[test]
fn the_output_parser_catches_what_the_stream_must_never_cause() {
    for (bytes, rejected) in [
        (&b"\x1b]52;c;aGk=\x1b\\"[..], true),
        (b"\x1b]0;title\x07", true),
        (b"\x1bP+q\x1b\\", true),
        (b"\x1b^pm\x1b\\", true),
        (b"a\xc2\x9b2J", true),
        (b"\x07", true),
        (b"\x1b]8;;https://a/\x1b]0;x\x1b\\", true),
        (b"\x1b[1;2H\x1b]8;;https://a/\x1b\\x\x1b]8;;\x1b\\\x1b]22;pointer\x1b\\\r\n", false),
    ] {
        let outcome = std::panic::catch_unwind(|| client_sequences_only(&[DA1, bytes].concat(), "text"));
        assert_eq!(outcome.is_err(), rejected, "{:?}", String::from_utf8_lossy(bytes));
    }
}
