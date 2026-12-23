// SPDX-License-Identifier: AGPL-3.0-only
//! Which recognised programs run in this desktop's windows, for the daily
//! usage report (`crate::telemetry`). Every 30 s, while the report is on,
//! each window's foreground process is compared with
//! `zydra_proto::usage::PROGRAMS`; a name on the list is recorded once a
//! day as its word. Anything else is forgotten at once: no name off the
//! list, no arguments, nothing of a cloud desktop, whose processes this
//! computer cannot see.

use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zydra_proto::usage::{is_interpreter, program_word};

use super::{persist, process};
use crate::telemetry;

/// How often the windows are looked at.
const EVERY: Duration = Duration::from_secs(30);

/// Reads the processes on a thread of its own, off the event loop.
pub struct Watch {
    pids: Sender<Vec<u32>>,
    last: Option<Instant>,
}

impl Watch {
    pub fn start() -> Self {
        let (pids, looks) = mpsc::channel::<Vec<u32>>();
        std::thread::spawn(move || {
            // So a crash before the first look is recorded.
            telemetry::watching();
            let mut day = 0;
            let mut seen: Vec<&'static str> = Vec::new();
            while let Ok(pids) = looks.recv() {
                if !telemetry::watching() {
                    seen.clear();
                    continue;
                }
                let today = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() / 86_400);
                if day != today {
                    day = today;
                    seen.clear();
                }
                for word in pids.into_iter().filter_map(recognised) {
                    if !seen.contains(&word) {
                        seen.push(word);
                        telemetry::program(word);
                    }
                }
            }
        });
        Self { pids, last: None }
    }

    /// Looks at the foreground processes `pids` names, if it is time.
    pub fn look(&mut self, pids: impl FnOnce() -> Vec<u32>) {
        if self.last.is_none_or(|last| last.elapsed() >= EVERY) {
            self.last = Some(Instant::now());
            let _ = self.pids.send(pids());
        }
    }
}

/// The listed program a window's foreground process is, if any. An agent
/// or terminal-browser is found as the restored session finds it, behind
/// the shell or runtime that runs it.
fn recognised(pid: u32) -> Option<&'static str> {
    if persist::foreground_browser(pid) {
        return program_word("terminal-browser");
    }
    let argv = process::argv(pid).unwrap_or_default();
    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
    process::name(pid).and_then(|name| word(&name, &argv)).or_else(|| program_word(persist::foreground_agent(pid)?))
}

/// The report's word for a process called `name` run as `argv`: the name's
/// own, else `argv[0]`'s file name's (Linux cuts the name at 15 bytes),
/// else for an interpreter its script's (aider runs as `python3 aider`).
fn word(name: &str, argv: &[&str]) -> Option<&'static str> {
    let file_name = |arg: &str| arg.rsplit('/').next().unwrap_or(arg).trim_start_matches('-').to_owned();
    let first = argv.first().map(|arg| file_name(arg)).unwrap_or_default();
    if is_interpreter(name) || is_interpreter(&first) {
        let script = file_name(argv.iter().skip(1).find(|arg| !arg.starts_with('-'))?);
        let stem = [".py", ".js", ".mjs", ".cjs", ".ts", ".rb", ".pl"].iter().find_map(|extension| script.strip_suffix(extension)).unwrap_or(&script);
        return program_word(stem);
    }
    program_word(name).or_else(|| program_word(&first))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_count_only_from_the_list() {
        assert_eq!(word("hx", &["hx", "src/main.rs"]), Some("helix"));
        assert_eq!(word("nvim", &["nvim"]), Some("nvim"));
        assert_eq!(word("python3", &["/usr/bin/python3", "/home/me/.local/bin/aider", "--model", "x"]), Some("aider"));
        assert_eq!(word("python3.12", &["python3.12", "-m", "aider"]), Some("aider"));
        assert_eq!(word("python3", &["python3", "/home/me/secret-script.py"]), None);
        assert_eq!(word("node", &["node", "/usr/lib/node_modules/thing/cli.js"]), None);
        assert_eq!(word("bash", &["-bash"]), None);
        assert_eq!(word("my-tool", &["/opt/my-tool"]), None);
        // Linux's name stops at 15 bytes; argv[0] has it whole.
        assert_eq!(word("terminal-browse", &["/usr/bin/terminal-browser"]), Some("terminal-browser"));
    }

    /// A process of our own whose name is not on the list says nothing.
    #[test]
    fn a_running_process_off_the_list_is_nothing() {
        assert_eq!(recognised(std::process::id()), None);
    }
}
