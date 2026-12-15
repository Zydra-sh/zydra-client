// SPDX-License-Identifier: AGPL-3.0-only
//! First run and sign-in against the fake front door, `zydra` in a
//! pseudo-terminal with no `--identity`, no
//! SSH agent and no `~/.ssh`:
//! - no key at all shows the first-run prompt and opens nothing; `d` makes
//!   the client's own key (owner-only), signs a terminal session with it
//!   alone, and the next launch signs with it first;
//! - `zydra login` opens the web app in `$BROWSER`, asks for the key code,
//!   refuses text without one, and opens the terminal session as
//!   `key-<code>` with the own key alone; the own key then comes before a
//!   key that opened a desktop earlier.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use common::fake_server::{FakeServer, Setup, Stream, TERMINAL_GREETING, fingerprint, key, write_key};
use common::pty::{Home, Pty, shows_the_shell};

const COLS: u16 = 120;
const ROWS: u16 = 30;
const PROMPT: &str = "15-minute demo";
const CODE: &str = "AbCdEfGhIjKlMnOpQrSt_-";

/// The client's config directory under `home` (the `directories` crate's
/// place for `sh.zydra.zydra`).
fn config_dir(home: &Path) -> PathBuf {
    if cfg!(target_os = "macos") { home.join("Library/Application Support/sh.zydra.zydra") } else { home.join(".config/zydra") }
}

/// `zydra` against `server` with no key of its own choosing: no
/// `--identity`, no agent, no `~/.ssh`.
fn zydra(home: &Home, server: &FakeServer, extra: &[&str], env: &[(&str, &OsStr)]) -> Pty {
    let port = server.port().to_string();
    let (known_hosts, log) = (home.0.join("known_hosts"), home.0.join("zydra.log"));
    let mut args: Vec<&OsStr> = extra.iter().map(OsStr::new).collect();
    args.extend(["--host", "127.0.0.1", "--port", &port, "--fallback-port", &port].map(OsStr::new));
    args.extend([OsStr::new("--known-hosts"), known_hosts.as_os_str(), OsStr::new("--log"), log.as_os_str()]);
    Pty::spawn(Path::new(env!("CARGO_BIN_EXE_zydra")), &args, &home.0, env, COLS, ROWS)
}

/// Whether the screen holds `text`, lines and spaces folded to single
/// spaces and anything but ASCII (a card's edges) dropped: a card wraps
/// at spaces.
fn shows(text: &'static str) -> impl Fn(&vt100::Screen) -> bool {
    move |screen| folded(screen).contains(text)
}

fn folded(screen: &vt100::Screen) -> String {
    let ascii: String = screen.contents().chars().map(|char| if char.is_ascii() { char } else { ' ' }).collect();
    ascii.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_key_the_demo_makes_the_own_key_and_the_next_launch_signs_with_it() {
    let server = FakeServer::start(Setup { accepted: key(1).public_key().clone(), streams: vec![Stream::load("desktop")] }).await;
    let home = Home::new("login-demo", &server, 1);
    let own = config_dir(&home.0).join("id_ed25519");

    let mut first = zydra(&home, &server, &[], &[]);
    first.until("the first-run prompt", shows(PROMPT));
    assert!(first.screen(shows("No SSH key to sign in with")), "{}", first.contents());
    assert!(first.screen(shows("sign in")), "{}", first.contents());
    let seen = server.seen();
    assert_eq!((seen.tcp_connections, seen.pty_channels), (0, 0), "{seen:#?}");
    assert!(!own.exists(), "no key made before the user asked");

    first.write(b"d");
    let seen = server.until("the demo's terminal session", |seen| seen.pty_channels == 1).await;
    let made = russh::keys::PrivateKey::from_openssh(std::fs::read_to_string(&own).expect("the own key")).unwrap();
    let own_fingerprint = fingerprint(made.public_key());
    assert_eq!(seen.signed, [own_fingerprint.clone()], "the own key alone signed: {seen:#?}");
    assert_eq!(seen.users, ["zydra"]);
    assert_eq!(seen.subsystems + seen.refusals, 0, "{seen:#?}");
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&own).unwrap().permissions().mode() & 0o777, 0o600);
    }
    first.until("the end of the terminal session", shows("Terminal session ended"));
    assert!(String::from_utf8_lossy(&first.raw()).contains(std::str::from_utf8(TERMINAL_GREETING).unwrap()));
    first.write(b"q");
    assert_eq!(first.wait(), 0, "{}", home.log());

    // The next launch signs with the own key first; the server refuses it
    // (no paid account), and the prompt shows again with nothing opened.
    let mut second = zydra(&home, &server, &[], &[]);
    second.until("the refusal's prompt", shows(PROMPT));
    let seen = server.seen();
    assert_eq!(seen.signed, [own_fingerprint.clone(), own_fingerprint], "{seen:#?}");
    assert_eq!((seen.refusals, seen.pty_channels), (1, 1), "{seen:#?}");
    second.write(b"q");
    assert_eq!(second.wait(), 0, "{}", home.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn zydra_login_adds_the_own_key_with_the_key_code_and_signs_with_it_first() {
    // The own key exists already and the server takes it, as the host does
    // once the user said yes to the key code. A default key opened a
    // desktop before and is remembered.
    let server = FakeServer::start(Setup { accepted: key(1).public_key().clone(), streams: vec![Stream::load("desktop")] }).await;
    let home = Home::new("login-code", &server, 1);
    let config = config_dir(&home.0);
    std::fs::create_dir_all(&config).unwrap();
    write_key(&config, "id_ed25519", &key(1));
    std::fs::create_dir_all(home.0.join(".ssh")).unwrap();
    write_key(&home.0.join(".ssh"), "id_ed25519", &key(9));
    let earlier = fingerprint(key(9).public_key());
    std::fs::write(config.join("remembered"), format!("127.0.0.1 port= key={earlier}\n")).unwrap();
    let opened = home.0.join("browser-opened");
    let browser = home.0.join("browser");
    std::fs::write(&browser, format!("#!/bin/sh\nprintf '%s' \"$1\" > '{}'\n", opened.display())).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut zydra = zydra(&home, &server, &["login"], &[("BROWSER", browser.as_os_str())]);
    zydra.until("the key code question", shows("Paste the key code"));
    assert!(zydra.screen(shows("In the page your browser opened https://127.0.0.1/view")), "{}", zydra.contents());
    let deadline = std::time::Instant::now() + common::pty::DEADLINE;
    while std::fs::read_to_string(&opened).unwrap_or_default() != "https://127.0.0.1/view" {
        assert!(std::time::Instant::now() < deadline, "the browser was not given the page");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert_eq!(server.seen().tcp_connections, 0, "nothing connects before the code");

    // Text without a code is asked again; Esc goes back to the first-run
    // card and s asks again.
    zydra.write(b"no code here\r");
    zydra.until("the second ask", shows("That holds no key code."));
    zydra.write(b"\x1b");
    zydra.until("the prompt after Esc", shows("No key code given"));
    zydra.write(b"s");
    zydra.until("the question again", shows("Paste the key code"));

    // The whole command the page shows, pasted.
    zydra.write(format!("\x1b[200~ssh key-{CODE}@zydra.sh\x1b[201~\r").as_bytes());
    let seen = server.until("the key code's terminal session", |seen| seen.pty_channels == 1).await;
    let own = fingerprint(key(1).public_key());
    assert_eq!(seen.signed, [own.clone()], "the own key alone: {seen:#?}");
    assert_eq!(seen.users, [format!("key-{CODE}")]);
    zydra.until("the end of the terminal session", shows("Terminal session ended"));

    // The own key is the remembered key now: it opens the desktop first,
    // before the default key remembered earlier.
    zydra.write(b"r");
    zydra.until("the desktop", shows_the_shell);
    let seen = server.seen();
    assert_eq!(seen.signed, [own.clone(), own], "{seen:#?}");
    assert_eq!(seen.users[1], "zydra");
    assert_eq!((seen.subsystems, seen.refusals), (1, 0), "{seen:#?}");
    zydra.write(b"\x1bZ");
    zydra.until("the menu", shows("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0, "{}", home.log());
}
