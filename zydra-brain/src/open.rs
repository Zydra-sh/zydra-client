// SPDX-License-Identifier: AGPL-3.0-only
//! Opening a note from the graph, in the Notes view's note window
//! (`zydra-emacs-view note ID`, the desktop's Emacs).
//!
//! In the local desktop the window opens below the graph through the
//! desktop's terminal API (`TERMINAL_BROWSER_TERMINAL_SOCKET`, `split`). In
//! the guest the desktop opens it as it opens any terminal an app asks for
//! (`zydra terminal -- ...`). Elsewhere (a plain terminal) it runs here, in
//! this window, and the graph comes back when it ends; with no Notes view
//! installed the note opens in `$VISUAL` or `$EDITOR`.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use crate::term::Term;

/// The Notes view's program.
const VIEW: &str = "zydra-emacs-view";

/// How the caller's desktop opens windows.
pub enum Opener {
    /// The native client: the local desktop's terminal API when it runs
    /// in one, else here.
    Local,
    /// The guest: this program and these arguments, then the command
    /// (`zydra terminal --`).
    Desktop(Vec<String>),
}

impl Opener {
    pub fn hint(&self) -> &'static str {
        if on_path(VIEW).is_some() || matches!(self, Self::Desktop(_)) {
            "Enter, or click it again: open it in Notes"
        } else {
            "Enter, or click it again: open it in your editor"
        }
    }
}

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|dir| dir.join(program)).find(|path| path.is_file()))
}

/// One request on the local desktop's terminal API.
fn term_api(socket: &Path, request: &Value) -> Result<Value, String> {
    let mut stream = UnixStream::connect(socket).map_err(|error| format!("the desktop's terminal API: {error}"))?;
    stream.set_read_timeout(Some(Duration::from_secs(6))).map_err(|error| error.to_string())?;
    stream.write_all(format!("{request}\n").as_bytes()).map_err(|error| error.to_string())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(|error| error.to_string())?;
    let answer: Value = serde_json::from_str(&line).map_err(|error| error.to_string())?;
    match answer.get("error") {
        Some(error) => Err(error["message"].as_str().unwrap_or("the desktop refused").to_owned()),
        None => Ok(answer["result"].clone()),
    }
}

fn tty() -> Option<String> {
    // SAFETY: ttyname returns a static buffer or null.
    let name = unsafe { libc::ttyname(0) };
    (!name.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy().into_owned())
}

/// Opens note `id` (file `file`); the message to show, `{title}` for its
/// title.
pub fn open(opener: &Opener, term: &mut Term, id: &str, file: &Path) -> Result<String, String> {
    let view = on_path(VIEW);
    match opener {
        Opener::Desktop(prefix) => {
            let (program, args) = prefix.split_first().ok_or("no way to open windows")?;
            let status = Command::new(program).args(args).args([VIEW, "note", id]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().map_err(|error| format!("Couldn't ask the desktop: {error}"))?;
            return if status.success() { Ok("Opened {title} in Notes".into()) } else { Err("The desktop didn't open the note".into()) };
        }
        Opener::Local => {
            if let (Some(socket), Some(_)) = (std::env::var_os("TERMINAL_BROWSER_TERMINAL_SOCKET"), &view) {
                let socket = PathBuf::from(socket);
                let caller = json!({ "pid": std::process::id(), "cwd": std::env::var("HOME").unwrap_or_default() });
                let pane = term_api(&socket, &json!({ "id": 1, "method": "getCurrentPane", "params": { "tty": tty() }, "caller": caller }))?;
                let pane = pane.get("pane").filter(|pane| !pane.is_null()).ok_or("The desktop doesn't know this window")?.clone();
                term_api(&socket, &json!({ "id": 2, "method": "split", "params": { "from": pane, "command": [VIEW, "note", id], "direction": "down" }, "caller": caller }))?;
                return Ok("Opened {title} below".into());
            }
        }
    }
    // Here, in this window.
    let mut command = match view {
        Some(view) => {
            let mut command = Command::new(view);
            command.args(["note", id]);
            command
        }
        None => {
            let editor = ["VISUAL", "EDITOR"].into_iter().find_map(|name| std::env::var(name).ok().filter(|value| !value.trim().is_empty())).ok_or("Nothing here opens notes: no Notes view (zydra-emacs-view), no $EDITOR")?;
            let mut words = editor.split_whitespace();
            let mut command = Command::new(words.next().unwrap_or("vi"));
            command.args(words).arg(file);
            command
        }
    };
    term.suspend();
    let status = command.status();
    term.resume().map_err(|error| error.to_string())?;
    match status {
        Ok(_) => Ok("Back from {title}".into()),
        Err(error) => Err(format!("Couldn't open the note: {error}")),
    }
}
