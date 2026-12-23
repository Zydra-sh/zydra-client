// SPDX-License-Identifier: AGPL-3.0-only
//! The daily usage report from the real program: `zydra` in a
//! pseudo-terminal against the fake front door, its reports going to a
//! receiver on this machine (`ZYDRA_TELEMETRY_URL`; a development build
//! sends nowhere else). A first run says so and sends nothing, for a new
//! user and for one who had an earlier version; the next launch sends one
//! report, the third none; every switch the Privacy Policy and the README
//! name stops it; and a receiver that is away or never answers costs
//! neither start nor exit. The days, the log and the lists are
//! `src/telemetry/tests.rs`'s, with the clock injected.
#![cfg(unix)]

mod common;

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::fake_server::{FakeServer, Setup, Stream, key};
use common::pty::{DEADLINE, Home, Pty, shows_the_shell};
use zydra_proto::usage::Usage;

const NOTICE: &str = "zydra sends a small daily usage report (no account, no ID, no file names). See what's sent: zydra telemetry status. Turn it off: zydra telemetry off";
const TOAST: &str = "Off: zydra telemetry off";
const ALTERNATE: &[u8] = b"\x1b[?1049h";

async fn serve() -> FakeServer {
    FakeServer::start(Setup { accepted: key(1).public_key().clone(), streams: vec![Stream::load("desktop")] }).await
}

/// The stand-in for zydra.sh: every request's head and body.
struct Receiver {
    url: String,
    requests: Arc<Mutex<Vec<(String, String)>>>,
}

impl Receiver {
    /// `answers`: replies 204, else holds the connection without a word.
    fn start(answers: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/client/usage", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let received = requests.clone();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for mut stream in listener.incoming().flatten() {
                let (mut request, mut chunk) = (Vec::new(), [0; 4096]);
                let parts = loop {
                    let Ok(read @ 1..) = stream.read(&mut chunk) else { break None };
                    request.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&request).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                    let length = head.lines().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length:").and_then(|value| value.trim().parse().ok()));
                    if body.len() >= length.unwrap_or(0) {
                        break Some((head.to_owned(), body.to_owned()));
                    }
                };
                received.lock().unwrap().extend(parts);
                if answers {
                    let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
                } else {
                    held.push(stream);
                }
            }
        });
        Self { url, requests }
    }

    fn bodies(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().map(|(_, body)| body.clone()).collect()
    }
}

fn config(home: &Home) -> PathBuf {
    home.0.join(if cfg!(target_os = "macos") { "Library/Application Support/sh.zydra.zydra" } else { ".config/zydra" })
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// `zydra` on the fake front door's desktop, its reports going to `url`.
fn zydra(home: &Home, server: &FakeServer, url: &str, env: &[(&str, &str)]) -> Pty {
    let port = server.port().to_string();
    let (identity, known_hosts, log) = (home.0.join("identity"), home.0.join("known_hosts"), home.0.join("zydra.log"));
    let mut args: Vec<&OsStr> = ["--host", "127.0.0.1", "--port", &port, "--fallback-port", &port].map(OsStr::new).into();
    args.extend([OsStr::new("--identity"), identity.as_os_str(), OsStr::new("--known-hosts"), known_hosts.as_os_str(), OsStr::new("--log"), log.as_os_str()]);
    let env: Vec<(&str, &OsStr)> = [("ZYDRA_TELEMETRY_URL", url)].iter().chain(env).map(|(name, value)| (*name, OsStr::new(*value))).collect();
    Pty::spawn(Path::new(env!("CARGO_BIN_EXE_zydra")), &args, &home.0, &env, 120, 30)
}

/// Opens the desktop, detaches, and returns what the terminal got.
fn open_and_leave(home: &Home, server: &FakeServer, url: &str, env: &[(&str, &str)]) -> String {
    let mut zydra = zydra(home, server, url, env);
    zydra.until("the desktop", shows_the_shell);
    leave(&mut zydra);
    String::from_utf8_lossy(&zydra.raw()).into_owned()
}

fn leave(zydra: &mut Pty) {
    zydra.write(b"\x1bZ");
    zydra.until("the menu", |screen| screen.contents().contains("Detach"));
    zydra.write(b"d");
    assert_eq!(zydra.wait(), 0);
}

fn telemetry(home: &Home, word: &str, env: &[(&str, &str)]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zydra")).args(["telemetry", word]).env_clear().env("HOME", &home.0).envs(env.iter().copied()).output().unwrap()
}

fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !done() {
        assert!(Instant::now() < deadline, "no {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The first run: the line before the desktop, the toast over it, no
/// report. Then one report, then none that day.
fn notice_then_one_report(home: &Home, server: &FakeServer, receiver: &Receiver) -> Usage {
    let mut first = zydra(home, server, &receiver.url, &[]);
    first.until("the notice over the desktop", |screen| shows_the_shell(screen) && screen.contents().contains(TOAST));
    let raw = first.raw();
    let before = raw.windows(ALTERNATE.len()).position(|window| window == ALTERNATE).unwrap();
    assert!(String::from_utf8_lossy(&raw[..before]).contains(NOTICE), "the line comes before the desktop");
    until("telemetry.json", || read(&config(home).join("telemetry.json")).contains("\"notice_shown\": true"));
    leave(&mut first);
    // The line is in sight again once the desktop is gone.
    let after: String = first.contents().split('\n').collect();
    assert!(after.contains("Turn it off: zydra telemetry off"), "{after}");
    assert_eq!(receiver.bodies(), Vec::<String>::new(), "the first run sends nothing");
    assert!(!config(home).join("telemetry.jsonl").exists());

    let second = zydra(home, server, &receiver.url, &[]);
    until("a report", || !receiver.bodies().is_empty());
    let mut second = second;
    second.until("the desktop", shows_the_shell);
    leave(&mut second);
    let raw = String::from_utf8_lossy(&second.raw()).into_owned();
    assert!(!raw.contains("usage report"), "said once");

    open_and_leave(home, server, &receiver.url, &[]);
    let bodies = receiver.bodies();
    assert_eq!(bodies.len(), 1, "one report a day");
    let (head, _) = receiver.requests.lock().unwrap()[0].clone();
    assert!(head.starts_with("POST /api/client/usage HTTP/1.1"), "{head}");
    // Nothing in the head but what HTTP and the version need.
    let names: Vec<String> = head.lines().skip(1).filter_map(|line| line.split_once(':')).map(|(name, _)| name.to_ascii_lowercase()).collect();
    for name in &names {
        assert!(["host", "user-agent", "accept", "content-type", "content-length", "accept-encoding"].contains(&name.as_str()), "{head}");
    }
    let sent: Usage = serde_json::from_str(&bodies[0]).unwrap();
    sent.check().unwrap();
    // telemetry.jsonl has that body.
    let log = read(&config(home).join("telemetry.jsonl"));
    let entry: serde_json::Value = serde_json::from_str(log.trim_end()).unwrap();
    assert_eq!(entry["body"], serde_json::from_str::<serde_json::Value>(&bodies[0]).unwrap());
    sent
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_user_sees_the_notice_then_one_report_a_day_goes() {
    let server = serve().await;
    let home = Home::new("telemetry-new", &server, 1);
    let receiver = Receiver::start(true);
    let sent = notice_then_one_report(&home, &server, &receiver);
    assert_eq!((sent.install_age.as_str(), sent.new_week, sent.new_month, sent.report), ("day", true, true, None));
    // What this day's runs left for tomorrow's report: the cloud desktop,
    // the text tier, a terminal off the list, three sessions.
    let usage = std::fs::read_dir(config(&home).join("usage")).unwrap().flatten().map(|entry| read(&entry.path())).collect::<String>();
    let count = |line: &str| usage.lines().filter(|seen| seen.starts_with(line)).count();
    assert!(count("mode cloud") >= 1 && count("tier text") >= 1 && count("terminal other") >= 1, "{usage}");
    assert_eq!((count("session "), count("mode local")), (3, 0), "{usage}");
    assert!(usage.lines().all(|line| ["mode ", "tier ", "terminal ", "session "].iter().any(|known| line.starts_with(known))), "{usage}");
}

/// 0.2.x left a config.toml without the switch, and its other files.
#[tokio::test(flavor = "multi_thread")]
async fn a_user_of_an_earlier_version_sees_the_same_notice_before_anything_goes() {
    let server = serve().await;
    let home = Home::new("telemetry-upgrade", &server, 1);
    let dir = config(&home);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.toml"), "# Zydra sends no analytics, so there is nothing to turn off for that.\nwallpaper = \"dusk\"\n# update_check = true\n").unwrap();
    std::fs::write(dir.join("update-check"), "checked=1 shown=0 latest=0.2.1\n").unwrap();
    let receiver = Receiver::start(true);
    notice_then_one_report(&home, &server, &receiver);
}

#[tokio::test(flavor = "multi_thread")]
async fn every_switch_stops_the_notice_and_the_report() {
    let server = serve().await;
    let receiver = Receiver::start(true);
    for (name, env, setting) in [
        ("dnt", &[("DO_NOT_TRACK", "1")][..], ""),
        ("variable", &[("ZYDRA_NO_TELEMETRY", "1")], ""),
        ("ci", &[("CI", "true")], ""),
        ("config", &[], "telemetry = false\n"),
        ("command", &[], ""),
    ] {
        for noticed in [false, true] {
            let home = Home::new(&format!("telemetry-off-{name}-{noticed}"), &server, 1);
            let dir = config(&home);
            std::fs::create_dir_all(dir.join("usage")).unwrap();
            std::fs::write(dir.join("config.toml"), setting).unwrap();
            if noticed {
                std::fs::write(dir.join("telemetry.json"), "{\"notice_shown\":true,\"first_day\":\"2026-12-20\"}").unwrap();
                std::fs::write(dir.join("usage/2026-12-20.log"), "mode cloud\n").unwrap();
            }
            if name == "command" {
                let output = telemetry(&home, "off", &[]);
                assert!(output.status.success(), "{output:?}");
            }
            let raw = open_and_leave(&home, &server, &receiver.url, env);
            assert!(!raw.contains("usage report"), "{name}: a notice for what is off");
            assert!(!dir.join("usage").exists(), "{name}: the day files stay");
            assert!(!dir.join("telemetry.jsonl").exists(), "{name}");
            let status = String::from_utf8(telemetry(&home, "status", &[env, &[("ZYDRA_TELEMETRY_URL", receiver.url.as_str())]].concat()).stdout).unwrap();
            assert!(status.starts_with("The daily usage report: off ("), "{name}: {status}");
        }
    }
    assert_eq!(receiver.bodies(), Vec::<String>::new());
}

/// Without the test receiver this development build has no report at all,
/// as in every other test here.
#[tokio::test(flavor = "multi_thread")]
async fn a_development_build_sends_nothing_to_zydra_sh() {
    let server = serve().await;
    let home = Home::new("telemetry-dev", &server, 1);
    std::fs::create_dir_all(config(&home)).unwrap();
    std::fs::write(config(&home).join("telemetry.json"), "{\"notice_shown\":true}").unwrap();
    for url in ["", "https://zydra.sh/api/client/usage"] {
        open_and_leave(&home, &server, url, &[]);
        assert!(!config(&home).join("telemetry.jsonl").exists() && !config(&home).join("usage").exists());
    }
    let status = String::from_utf8(telemetry(&home, "status", &[]).stdout).unwrap();
    assert!(status.starts_with("The daily usage report: off (this is a development build)"), "{status}");
}

/// Offline (nothing listens) or with a receiver that never answers, zydra
/// starts, works and leaves as ever, without a word.
#[tokio::test(flavor = "multi_thread")]
async fn a_receiver_that_is_away_or_silent_delays_and_says_nothing() {
    let server = serve().await;
    let closed = format!("http://{}/x", TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap());
    let silent = Receiver::start(false);
    for (name, url) in [("away", &closed), ("silent", &silent.url)] {
        let home = Home::new(&format!("telemetry-{name}"), &server, 1);
        std::fs::create_dir_all(config(&home)).unwrap();
        std::fs::write(config(&home).join("telemetry.json"), "{\"notice_shown\":true}").unwrap();
        let mut zydra = zydra(&home, &server, url, &[]);
        zydra.until("the desktop", shows_the_shell);
        until("the report's log line", || !read(&config(&home).join("telemetry.jsonl")).is_empty());
        if name == "silent" {
            until("the report", || !silent.bodies().is_empty());
        }
        zydra.write(b"\x1bZ");
        zydra.until("the menu", |screen| screen.contents().contains("Detach"));
        let leaving = Instant::now();
        zydra.write(b"d");
        assert_eq!(zydra.wait(), 0);
        // The report's own limit is 5 s; it is not waited for.
        assert!(leaving.elapsed() < Duration::from_secs(4), "{name}: {:?}", leaving.elapsed());
        assert!(!String::from_utf8_lossy(&zydra.raw()).contains("usage report"), "{name}");
        // The day is spent: no second try.
        open_and_leave(&home, &server, url, &[]);
        assert_eq!(read(&config(&home).join("telemetry.jsonl")).lines().count(), 1, "{name}");
    }
    assert_eq!(silent.bodies().len(), 1);
}

/// The local desktop: its kind and the listed programs in its windows are
/// recorded, a program off the list leaves no trace, and Settings' switch
/// ends it.
#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
async fn a_local_desktop_records_listed_programs_until_settings_turns_it_off() {
    use std::os::unix::fs::PermissionsExt;
    let server = serve().await;
    let receiver = Receiver::start(true);
    for (program, listed) in [("lazygit", true), ("my-secret-tool", false)] {
        let home = Home::new(&format!("telemetry-local-{listed}"), &server, 1);
        let run = home.0.join("run");
        std::fs::create_dir_all(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir_all(config(&home)).unwrap();
        std::fs::write(config(&home).join("telemetry.json"), "{\"notice_shown\":true}").unwrap();
        // The window's program: a script goes by its own name.
        let shell = home.0.join(program);
        std::fs::write(&shell, "#!/bin/sh\necho local-ready\nwhile read line; do echo \"$line\"; done\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let open = || {
            let env = [("ZYDRA_TELEMETRY_URL", OsStr::new(&receiver.url)), ("XDG_RUNTIME_DIR", run.as_os_str()), ("ZYDRA_LOCAL_SHELL", shell.as_os_str())];
            let pty = Pty::spawn(Path::new(env!("CARGO_BIN_EXE_zydra")), &[], &home.0, &env, 120, 40);
            pty.until("the local desktop", |screen| screen.contents().contains("local-ready"));
            pty
        };
        let recorded = || std::fs::read_dir(config(&home).join("usage")).into_iter().flatten().flatten().map(|entry| read(&entry.path())).collect::<String>();
        let mut zydra = open();
        until("the desktop's kind", || recorded().contains("mode local\n"));
        if listed {
            until("the program", || recorded().contains("program lazygit\n"));
        } else {
            // The first look comes with the server's first 5 s tick.
            std::thread::sleep(Duration::from_secs(8));
        }
        let facts = recorded();
        assert_eq!(facts.contains("program "), listed, "{facts}");
        assert!(!facts.contains("secret") && !facts.contains("mode cloud"), "{facts}");
        // Alt+M, Settings: the last row is the report's.
        zydra.write(b"\x1bm");
        zydra.until("the menu", |screen| screen.contents().contains("Quit Zydra"));
        zydra.write(b",");
        zydra.until("Settings", |screen| screen.contents().contains("Daily usage report"));
        zydra.write(b"\x1b[F\r");
        until("the switch in config.toml", || read(&config(&home).join("config.toml")).lines().any(|line| line == "telemetry = false"));
        zydra.write(b"\x1b");
        zydra.until("the main page", |screen| screen.contents().contains("Quit Zydra"));
        zydra.write(b"d");
        assert_eq!(zydra.wait(), 0);
        let sent = receiver.bodies().len();
        let mut again = open();
        assert!(!config(&home).join("usage").exists(), "off deletes what was recorded");
        again.write(b"\x1bm");
        again.until("the menu", |screen| screen.contents().contains("Quit Zydra"));
        again.write(b"q");
        assert_eq!(again.wait(), 0);
        assert_eq!(receiver.bodies().len(), sent);
    }
}
