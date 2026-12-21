// SPDX-License-Identifier: AGPL-3.0-only
//! The update nudge in the app: `zydra` fetches `latest.json` (here from a
//! local server through
//! `ZYDRA_CLIENT_LATEST_URL`), the local menu shows the line, and the exit
//! prints it; a second launch the same day fetches nothing, keeps the menu
//! line and prints nothing on exit. The day boundary itself is
//! `update::tests::the_nudge_checks_and_shows_once_a_day`, with the clock
//! injected.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::pty::{DEADLINE, Pty};

const LINE: &str = concat!("zydra 99.0.0 is out (this is ", env!("CARGO_PKG_VERSION"), ")");

/// Answers every request with `latest.json` and counts them.
fn serve_latest() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/client/latest.json", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let counted = count.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut request = [0; 4096];
            let _ = stream.read(&mut request);
            counted.fetch_add(1, Ordering::SeqCst);
            let body = r#"{"version":"99.0.0","minimum":"0.1.0"}"#;
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        }
    });
    (url, count)
}

/// `zydra` with nothing to connect with (no key, a closed port), so it
/// stops at the first-run prompt, with the update check on.
fn zydra(home: &Path, url: &str) -> Pty {
    let args = ["--host", "127.0.0.1", "--port", "9", "--fallback-port", "9"].map(OsStr::new);
    let env = [("ZYDRA_NO_UPDATE_CHECK", OsStr::new("0")), ("ZYDRA_CLIENT_LATEST_URL", OsStr::new(url))];
    Pty::spawn(Path::new(env!("CARGO_BIN_EXE_zydra")), &args, home, &env, 120, 30)
}

fn folded(pty: &Pty) -> String {
    pty.contents().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Opens the local menu once the check is written, and returns whether it
/// shows the line.
fn menu_shows_the_line(pty: &mut Pty, check: &Path) -> bool {
    let deadline = Instant::now() + DEADLINE;
    while !check.exists() {
        assert!(Instant::now() < deadline, "no update check written; the screen:\n{}", pty.contents());
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(200));
    pty.until("the first-run card", |screen| screen.contents().contains("15-minute demo"));
    pty.write(b"\x1bZ");
    pty.until("the menu", |screen| screen.contents().contains("Detach"));
    let shown = folded(pty).contains(LINE);
    pty.write(b"\x1b");
    pty.until("the menu closed", |screen| !screen.contents().contains("Detach"));
    shown
}

#[test]
fn the_menu_and_the_exit_say_a_newer_version_is_out_once_a_day() {
    let (url, requests) = serve_latest();
    let home = std::env::temp_dir().join(format!("zydra-update-nudge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let check = if cfg!(target_os = "macos") { home.join("Library/Application Support/sh.zydra.zydra/update-check") } else { home.join(".config/zydra/update-check") };

    let mut first = zydra(&home, &url);
    assert!(menu_shows_the_line(&mut first, &check), "{}", first.contents());
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    first.write(b"q");
    assert_eq!(first.wait(), 0);
    let after = String::from_utf8_lossy(&first.raw()).into_owned();
    let exit = after.rsplit("\x1b[?1049l").next().unwrap_or_default();
    assert!(exit.contains(LINE), "the exit line: {exit:?}");

    let mut second = zydra(&home, &url);
    assert!(menu_shows_the_line(&mut second, &check), "{}", second.contents());
    second.write(b"q");
    assert_eq!(second.wait(), 0);
    let after = String::from_utf8_lossy(&second.raw()).into_owned();
    assert!(!after.rsplit("\x1b[?1049l").next().unwrap_or_default().contains(LINE), "the exit line shows once a day");
    assert_eq!(requests.load(Ordering::SeqCst), 1, "one fetch a day");
    std::fs::remove_dir_all(home).unwrap();
}
