// SPDX-License-Identifier: AGPL-3.0-only
//! Whether a running local desktop of an older version can restart without
//! asking: only shells wait in it, and its windows come back.
//!
//! The older server cannot be asked (its protocol has no such question), so
//! this reads its processes (`process`). Whatever is not known to be idle
//! counts as running, and the client asks. `zydra relay` always asks: the
//! new desktop would have the SSH login's environment.

use std::path::Path;
use std::time::Duration;

use super::process;
use super::socket::{Info, VERSION};

/// The shells that run every command that takes time as a child. Others
/// (nushell's `cp`, ksh93's `sleep`) run some inside themselves, where it
/// cannot be seen, so a window with one counts as running something.
const SHELLS: [&str; 8] = ["sh", "ash", "bash", "csh", "dash", "fish", "tcsh", "zsh"];
/// What a shell at its prompt may be started with; any other argument is a
/// script or a command it runs.
const PROMPT_ARGS: [&str; 6] = ["-", "-i", "-l", "-il", "-li", "--login"];
/// Between the two looks: a loop in a shell that has no child at one moment
/// has one at another.
const AGAIN: Duration = Duration::from_millis(150);

/// Whether the desktop on `socket` that `info` names may restart on this
/// version without a question.
pub async fn restarts_unasked(socket: &Path, info: &Info) -> bool {
    if !older(&info.version, VERSION) || in_ssh_login() || !windows_come_back() || !idle(socket, info) {
        return false;
    }
    tokio::time::sleep(AGAIN).await;
    idle(socket, info)
}

/// Whether version `running` is before `this`.
pub fn older(running: &str, this: &str) -> bool {
    let numbers = |version: &str| version.split('.').map(|part| part.parse::<u32>().ok()).collect::<Option<Vec<_>>>();
    matches!((numbers(running), numbers(this)), (Some(running), Some(this)) if running < this)
}

/// This client runs in an SSH login: a desktop it starts would lack the
/// display and the agent of the session at the machine.
fn in_ssh_login() -> bool {
    ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"].iter().any(|name| std::env::var_os(name).is_some())
}

/// "Restore my windows after a restart": without it they would be gone. A
/// file that does not read says nothing about what the server had.
fn windows_come_back() -> bool {
    let loaded = crate::settings::path().map(|path| crate::settings::load(&path)).unwrap_or_default();
    loaded.settings.restore && !loaded.broken
}

/// Whether every window of the desktop is a shell at its prompt, with no
/// job, and its agent host runs no agent.
fn idle(socket: &Path, info: &Info) -> bool {
    if !process::argv(info.pid).is_some_and(|argv| is_server(&argv, socket)) {
        return false;
    }
    let Some(children) = children(info.pid) else { return false };
    let mut shells = 0;
    for (child, argv) in children {
        let host = is_host(&argv);
        if !host && !at_prompt(&argv) || process::children_if_known(child).is_none_or(|jobs| !jobs.is_empty()) {
            return false;
        }
        shells += usize::from(!host);
    }
    // Fewer: a window shows something else, such as an ended command's
    // output, which a restart would lose. None: the desktop is still
    // starting, its saved windows maybe not open yet.
    shells > 0 && shells == info.windows
}

/// The server's children with their arguments, without the `nix` that builds
/// pixel apps' libraries: the next server runs it again.
fn children(server: u32) -> Option<Vec<(u32, Vec<String>)>> {
    let children = process::children_if_known(server)?.into_iter().map(|child| (child, process::argv(child).unwrap_or_default()));
    Some(children.filter(|(_, argv)| !argv.iter().any(|arg| super::compat::is_root(arg))).collect())
}

/// `argv` is the server's agent host.
fn is_host(argv: &[String]) -> bool {
    argv.get(1).is_some_and(|arg| arg == "agentd")
}

/// Whether the server still runs a window's program, or may.
pub fn has_windows(server: u32) -> bool {
    children(server).is_none_or(|children| children.iter().any(|(_, argv)| !argv.is_empty() && !is_host(argv)))
}

/// Whether `argv` is the server of the local desktop on `socket`.
pub fn is_server(argv: &[String], socket: &Path) -> bool {
    let [_, serves, on, ..] = argv else { return false };
    let place = |path: &Path| Some((path.parent()?.canonicalize().ok()?, path.file_name()?.to_owned()));
    let on = Path::new(on);
    serves == "--local-server" && (on == socket || place(on).is_some_and(|on| Some(on) == place(socket)))
}

/// Whether `argv` is a shell started for its prompt.
fn at_prompt(argv: &[String]) -> bool {
    let Some((program, args)) = argv.split_first() else { return false };
    let name = program.rsplit('/').next().unwrap_or(program);
    SHELLS.contains(&name.strip_prefix('-').unwrap_or(name)) && args.iter().all(|arg| PROMPT_ARGS.contains(&arg.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_older_version_is_restarted_unasked() {
        assert!(older("0.2.1", "0.3.0") && older("0.9.9", "0.10.0"));
        assert!(!older("0.3.0", "0.3.0") && !older("0.10.0", "0.9.0") && !older("1.0.0-dev", "2.0.0"));
    }

    #[test]
    fn a_shell_waits_at_its_prompt_unless_it_runs_a_script_or_a_command() {
        let at = |words: &[&str]| at_prompt(&words.iter().map(|word| (*word).to_owned()).collect::<Vec<_>>());
        assert!(at(&["/run/current-system/sw/bin/bash"]) && at(&["-zsh"]) && at(&["fish", "-l"]));
        assert!(!at(&[]) && !at(&["bash", "-c", "make; exec bash"]) && !at(&["/bin/sh", "deploy.sh"]) && !at(&["vim"]) && !at(&["cat"]));
        // Their own commands (nushell's cp, ksh93's sleep) are no children.
        for shell in ["nu", "pwsh", "xonsh", "elvish", "ksh", "mksh", "oksh"] {
            assert!(!at(&[shell]), "{shell}");
        }
    }
}
