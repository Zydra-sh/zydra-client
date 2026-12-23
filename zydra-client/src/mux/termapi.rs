// SPDX-License-Identifier: AGPL-3.0-only
//! terminal-browser's terminal API ("Terminal support" in its README), so
//! `terminal-browser --split right`, `tode --split right` and their
//! send-to-agent features drive the local desktop's windows. The desktop
//! listens on a socket of its own and names it in every window's
//! `TERMINAL_BROWSER_TERMINAL_SOCKET`; each request is one connection:
//! a JSON line in, a JSON line out. A thread here reads the request and
//! hands it to the server's loop (`Event::TermApi`), which answers from its
//! windows; the answer goes back on the same connection.
//!
//! A pane is `{ "id": handle, "tab": workspace row }`, both strings.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

use super::server::Event;

/// The methods the server answers (`hello` lists them).
pub const METHODS: [&str; 7] = ["getCurrentPane", "split", "listPanes", "neighbor", "sendText", "pasteKey", "focusPane"];

/// How long a request waits for the server's loop.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// The longest request line read, in bytes (`sendText` carries pages).
const MAX_REQUEST: u64 = 8 << 20;

static PATH: OnceLock<PathBuf> = OnceLock::new();

/// The socket every window's environment names, once listening.
pub fn path() -> Option<&'static PathBuf> {
    PATH.get()
}

/// Listens at `path` and sends each request to the server's loop.
pub fn listen(path: PathBuf, events: Sender<Event>) -> std::io::Result<()> {
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    let _ = PATH.set(path);
    let own = super::socket::own_uid();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if !super::socket::admit(super::socket::peer_uid(&stream), own) {
                continue;
            }
            let events = events.clone();
            thread::spawn(move || {
                let Ok(writer) = stream.try_clone() else { return };
                let mut line = String::new();
                if BufReader::new(std::io::Read::take(stream, MAX_REQUEST)).read_line(&mut line).is_err() {
                    return;
                }
                let Ok(request) = serde_json::from_str::<Value>(&line) else { return };
                let id = request["id"].clone();
                let (reply, answer) = mpsc::channel();
                let outcome = if events.send(Event::TermApi(request, reply)).is_ok() {
                    answer.recv_timeout(ANSWER_WAIT).unwrap_or_else(|_| Err("the desktop did not answer".into()))
                } else {
                    Err("the desktop is closing".into())
                };
                let message = match outcome {
                    Ok(result) => json!({ "id": id, "result": result }),
                    Err(error) => json!({ "id": id, "error": { "message": error } }),
                };
                let mut writer = writer;
                let _ = writer.write_all(format!("{message}\n").as_bytes());
            });
        }
    });
    Ok(())
}

/// A pane as the API names it.
pub fn pane(handle: u32, row: usize) -> Value {
    json!({ "id": handle.to_string(), "tab": row.to_string() })
}

/// The window handle of an API pane: `split` and `neighbor` name a pane
/// object (`{ "id", "tab" }`), `sendText`, `pasteKey` and `focusPane` its
/// id alone (terminal-browser's `target.pane`).
pub fn handle_of(pane: &Value) -> Option<u32> {
    pane.as_str().or_else(|| pane["id"].as_str())?.parse().ok()
}

/// What `pid` and its ancestors have for stdin, nearest first:
/// `getCurrentPane` for a caller under a nested PTY that no window owns
/// finds the terminal it runs in among them.
pub fn ancestor_ttys(pid: u32) -> Vec<PathBuf> {
    let mut ttys = Vec::new();
    let mut pid = pid;
    for _ in 0..64 {
        if pid <= 1 {
            break;
        }
        ttys.extend(super::process::stdin(pid));
        let Some(parent) = super::process::parent(pid) else { break };
        pid = parent;
    }
    ttys
}

/// A process's command line, arguments joined by spaces.
pub fn command_line(pid: u32) -> Option<String> {
    let words = super::process::argv(pid)?;
    (!words.is_empty()).then(|| words.join(" "))
}

/// The process group of `pid` (`getpgid`), while it runs.
pub fn process_group(pid: u32) -> Option<u32> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: getpgid only reads the process table.
    let group = unsafe { libc::getpgid(pid) };
    u32::try_from(group).ok().filter(|group| *group > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panes_round_trip_and_a_process_finds_its_terminal() {
        assert_eq!(handle_of(&pane(7, 2)), Some(7));
        assert_eq!(pane(7, 2), json!({ "id": "7", "tab": "2" }));
        assert_eq!(handle_of(&json!({ "id": "x" })), None);
        assert_eq!(handle_of(&json!("7")), Some(7), "an id alone, as sendText names its pane");
        let input = std::env::temp_dir().join(format!("zydra-termapi-{}", std::process::id()));
        std::fs::write(&input, "").unwrap();
        let input = std::fs::canonicalize(&input).unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").stdin(std::fs::File::open(&input).unwrap()).spawn().unwrap();
        // spawn can return before the child's exec shows: until then its
        // command line reads empty (or as this test's), so wait for it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while command_line(child.id()).as_deref() != Some("sleep 30") && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let found = (ancestor_ttys(child.id()), command_line(child.id()));
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&input);
        assert_eq!(found.0.first(), Some(&input), "{:?}", found.0);
        assert_eq!(found.1.as_deref(), Some("sleep 30"));
    }
}
