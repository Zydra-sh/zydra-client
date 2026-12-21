// SPDX-License-Identifier: AGPL-3.0-only
//! A program that ends at once does not vanish. A window whose launched
//! program (the launcher's Web browser, Code, a command, a GUI app) ends
//! within [`QUICK`] of starting, or any program that crashes, stays open:
//! its output, then a line with how it ended and, for the failures we know,
//! what fixes them (NixOS without nix-ld, a missing library, a program not
//! installed, an Emacs server that is not running...). The local server's
//! log gets the same with the output's last lines.

use std::time::Duration;

/// A launched program that ends sooner than this keeps its window.
pub const QUICK: Duration = Duration::from_secs(10);
/// The output kept for the log and the hints, its last bytes.
pub const TAIL: usize = 8 << 10;

/// How a program ended, from `waitpid`'s status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Code(i32),
    Signal(i32),
}

impl Status {
    pub fn of_wait(status: i32) -> Self {
        if libc::WIFSIGNALED(status) { Self::Signal(libc::WTERMSIG(status)) } else { Self::Code(libc::WEXITSTATUS(status)) }
    }

    pub fn of_exit(status: std::process::ExitStatus) -> Self {
        use std::os::unix::process::ExitStatusExt;
        match status.signal() {
            Some(signal) => Self::Signal(signal),
            None => Self::Code(status.code().unwrap_or(0)),
        }
    }

    /// A crash: the signals a program gets for its own fault.
    pub fn crashed(self) -> bool {
        matches!(self, Self::Signal(libc::SIGSEGV | libc::SIGABRT | libc::SIGBUS | libc::SIGILL | libc::SIGFPE))
    }

    pub fn failed(self) -> bool {
        self != Self::Code(0)
    }

    /// "status 127", "a crash (SIGSEGV)", "signal 15".
    pub fn words(self) -> String {
        match self {
            Self::Code(code) => format!("status {code}"),
            Self::Signal(signal) => {
                let name = match signal {
                    libc::SIGSEGV => "SIGSEGV",
                    libc::SIGABRT => "SIGABRT",
                    libc::SIGBUS => "SIGBUS",
                    libc::SIGILL => "SIGILL",
                    libc::SIGFPE => "SIGFPE",
                    libc::SIGKILL => "SIGKILL",
                    libc::SIGTERM => "SIGTERM",
                    libc::SIGHUP => "SIGHUP",
                    libc::SIGINT => "SIGINT",
                    _ => return format!("signal {signal}"),
                };
                if Self::Signal(signal).crashed() { format!("a crash ({name})") } else { name.to_owned() }
            }
        }
    }
}

/// Whether a window whose program ended stays open. `launched`: a command
/// the launcher ran (not the user's shell); `closing`: the desktop or the
/// user ended it (Alt+W, quit).
pub fn holds(launched: bool, status: Status, ran: Duration, closing: bool) -> bool {
    if closing {
        return false;
    }
    // A crash, or a launched program that could not run at all (126 not
    // executable, 127 not found or not loadable), however long it took
    // to fail on a loaded machine.
    if status.crashed() || (launched && matches!(status, Status::Code(126 | 127))) {
        return true;
    }
    // A shell that ends at once with an error never started (a bad
    // $SHELL, a broken rc file); a shell's later status is its last
    // command's, nothing to keep.
    ran < QUICK && (launched || status.failed())
}

/// Keeps the last [`TAIL`] bytes of a program's output.
pub fn keep(tail: &mut Vec<u8>, bytes: &[u8]) {
    tail.extend_from_slice(bytes);
    if tail.len() > TAIL {
        tail.drain(..tail.len() - TAIL);
    }
}

/// Output as plain text: escape sequences and other controls but newlines
/// and tabs out, carriage returns as line ends.
pub fn plain(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        match char {
            '\x1b' => match chars.next() {
                // CSI: parameters up to a final byte.
                Some('[') => {
                    for char in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&char) {
                            break;
                        }
                    }
                }
                // OSC, DCS, APC, PM, SOS: up to BEL or ST.
                Some(']' | 'P' | '_' | '^' | 'X') => {
                    while let Some(char) = chars.next() {
                        if char == '\x07' || (char == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(char),
            char if char.is_control() => {}
            char => out.push(char),
        }
    }
    out
}

/// The last `lines` non-empty lines of `text`.
pub fn last_lines(text: &str, lines: usize) -> Vec<&str> {
    let kept: Vec<&str> = text.lines().map(str::trim_end).filter(|line| !line.is_empty()).collect();
    kept[kept.len().saturating_sub(lines)..].to_vec()
}

/// What fixes the failures we know, from the program's name, how it ended
/// and its output; None for the rest.
pub fn hint(program: &str, status: Status, output: &str) -> Option<String> {
    let nixos = std::path::Path::new("/etc/NIXOS").exists();
    let musl = std::fs::read_dir("/lib").is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name().to_string_lossy().starts_with("ld-musl-")));
    if musl && let Some(hint) = musl_hint(program, status, output, |path| std::path::Path::new(path).exists()) {
        return Some(hint);
    }
    hint_for(program, status, output, nixos)
}

/// On a musl system (Alpine), a prebuilt glibc program's loader is missing,
/// so the shell reports the program, which is there, as not found
/// (terminal-browser's Electron on Alpine, 2026-12-14): status 127 and
/// `PATH: not found` for a file that `exists`.
fn musl_hint(program: &str, status: Status, output: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
    if status != Status::Code(127) {
        return None;
    }
    let unrunnable = output.lines().filter_map(|line| line.strip_suffix(": not found")).map(|line| line.rsplit(": ").next().unwrap_or(line)).any(|path| path.starts_with('/') && exists(path));
    unrunnable.then(|| format!("{program} is a prebuilt program for glibc Linux, and this system uses musl (Alpine), which cannot run it as built. Run it on a glibc distribution."))
}

fn hint_for(program: &str, status: Status, output: &str, nixos: bool) -> Option<String> {
    let lower = output.to_lowercase();
    // terminal-browser and tode get nixpkgs' libraries from `zydra
    // compat-run` when `nix` is on PATH (`compat`); these show when it is not.
    if lower.contains("could not start dynamically linked executable") || lower.contains("nix.dev/permalink/stub-ld") {
        return Some(format!(
            "{program} is a prebuilt program for other Linux systems, which NixOS runs only with nix-ld. With `nix` on the PATH this desktop started with, Zydra runs terminal-browser and tode with libraries from nixpkgs; otherwise add `programs.nix-ld.enable = true;` to your NixOS configuration and run `sudo nixos-rebuild switch`, then try again."
        ));
    }
    if let Some(at) = lower.find("error while loading shared libraries: ") {
        let library = output[at + "error while loading shared libraries: ".len()..].split(':').next().unwrap_or("").trim().to_owned();
        return Some(if nixos {
            format!("{program} needs {library}, which nix-ld does not give it. With `nix` on the PATH this desktop started with, Zydra gets terminal-browser's and tode's libraries from nixpkgs itself (the log says how it went); otherwise add the package that has it to `programs.nix-ld.libraries` in your NixOS configuration and rebuild.")
        } else {
            format!("{program} needs {library}, which is not installed: install the package that has it.")
        });
    }
    // Chromium or Electron asked for Wayland outright: the private display
    // gives every app X11 (`capture::display::X11_ONLY`), which only an
    // explicit `--ozone-platform=wayland` overrides.
    if lower.contains("failed to initialize wayland platform") || lower.contains("failed to connect to wayland display") {
        return Some(format!(
            "{program} asked for Wayland, but apps here run on an X11 display: something passes it --ozone-platform=wayland (its launcher, a wrapper's flags such as commandLineArgs on NixOS, or a flags file), or its chrome://flags page sets Preferred Ozone platform to Wayland. Use auto or X11 there and open it again."
        ));
    }
    if program == "emacsclient" || lower.contains("emacsclient") {
        if lower.contains("can't find socket") || lower.contains("no socket or alternate editor") || lower.contains("connect: no such file") {
            return Some("emacsclient needs a running Emacs server: start one with `emacs --daemon` (or `services.emacs.enable` on NixOS), or use the entry that starts Emacs itself.".to_owned());
        }
        if lower.contains("t be opened") || lower.contains("could not get terminal name") {
            return Some("Your Emacs server could not open a frame on this desktop's display. Emacs started before Zydra's display reads it again once you restart the server (`emacsclient -e '(kill-emacs)'`), or open the Emacs entry instead.".to_owned());
        }
    }
    if lower.contains("cannot open display") || lower.contains("can't open display") || lower.contains("unable to open display") || lower.contains("cannot open x display") {
        return Some(format!("{program} could not reach this desktop's private display. Turn on \"GUI apps in tiles (preview)\" in Settings, or run it from a terminal opened after turning it on."));
    }
    if status == Status::Code(127) && (lower.contains("not found") || lower.contains("no such file")) {
        return Some(format!("{program} is not installed here, or not on the PATH this desktop started with."));
    }
    if status == Status::Code(126) {
        return Some(format!("{program} is not executable (its permissions, or a file system mounted noexec)."));
    }
    None
}

/// The lines a held window shows under the program's output, as terminal
/// text: a rule, how it ended, the hint, and what the keys do.
pub fn notice(program: &str, status: Status, ran: Duration, hint: Option<&str>) -> String {
    let when = if ran < QUICK { format!("at once ({:.1} s)", ran.as_secs_f64()) } else { format!("after {:.0} s", ran.as_secs_f64()) };
    let mut text = String::from("\x1b[0m\r\n\x1b[2m\u{2500}\u{2500}\u{2500}\x1b[0m\r\n");
    let tone = if status.failed() { "\x1b[1;31m" } else { "\x1b[1m" };
    text.push_str(&format!("{tone}{program} ended {when}, {}.\x1b[0m\r\n", status.words()));
    if let Some(hint) = hint {
        text.push_str(&format!("{hint}\r\n"));
    }
    text.push_str("\x1b[2mEnter or Esc closes this window. Alt+Shift+R runs it again.\x1b[0m");
    text
}

/// One line for the local server's log: what ran, how it ended and its
/// output's last lines.
pub fn log_line(what: &str, command: &str, status: Status, ran: Duration, output: &str) -> String {
    let lines = last_lines(output, 12);
    let tail = if lines.is_empty() { "no output".to_owned() } else { format!("output: {}", lines.join(" | ")) };
    format!("zydra --local-server: {what} ({command}) ended after {:.1} s with {}; {tail}", ran.as_secs_f64(), status.words())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launched_program_that_ends_at_once_holds_its_window_and_a_shell_only_on_an_error() {
        let fast = Duration::from_millis(300);
        let slow = Duration::from_secs(60);
        assert!(holds(true, Status::Code(127), fast, false));
        assert!(holds(true, Status::Code(0), fast, false), "a browser that vanished with no error");
        assert!(!holds(true, Status::Code(0), slow, false));
        assert!(!holds(true, Status::Code(1), slow, false));
        assert!(holds(true, Status::Code(127), slow, false), "a program that never ran");
        assert!(holds(true, Status::Signal(libc::SIGSEGV), slow, false));
        assert!(!holds(true, Status::Code(127), fast, true), "closed by the user");
        assert!(holds(false, Status::Code(1), fast, false));
        assert!(!holds(false, Status::Code(0), fast, false));
        assert!(!holds(false, Status::Code(1), slow, false));
    }

    #[test]
    fn the_hints_name_nix_ld_a_missing_library_a_missing_program_and_the_emacs_server() {
        let stub = "Could not start dynamically linked executable: /home/u/.local/share/terminal-browser/app/electron/pixel\nNixOS cannot run dynamically linked executables intended for generic\nlinux environments out of the box. For more information, see:\nhttps://nix.dev/permalink/stub-ld\n";
        assert!(hint_for("terminal-browser", Status::Code(127), stub, true).unwrap().contains("programs.nix-ld.enable = true;"));
        let library = "/x/electron/pixel: error while loading shared libraries: libnss3.so: cannot open shared object file: No such file or directory";
        assert!(hint_for("terminal-browser", Status::Code(127), library, true).unwrap().contains("libnss3.so"));
        assert!(hint_for("terminal-browser", Status::Code(127), library, true).unwrap().contains("programs.nix-ld.libraries"));
        assert!(hint_for("foo", Status::Code(127), "sh: line 1: foo: command not found", false).unwrap().contains("not installed"));
        // Alpine: the glibc Electron is there, its loader is not; a missing
        // command or a missing file stays "not installed".
        let alpine = "/home/u/.local/share/terminal-browser/app/bin/terminal-browser: exec: line 18: /home/u/.local/share/terminal-browser/app/electron/pixel: not found";
        let there = |path: &str| path.ends_with("/electron/pixel");
        assert!(musl_hint("terminal-browser", Status::Code(127), alpine, there).unwrap().contains("musl"));
        assert_eq!(musl_hint("terminal-browser", Status::Code(127), alpine, |_| false), None);
        assert_eq!(musl_hint("foo", Status::Code(127), "sh: foo: not found", there), None);
        assert_eq!(musl_hint("terminal-browser", Status::Code(1), alpine, there), None);
        assert!(hint_for("emacsclient", Status::Code(1), "emacsclient: can't find socket; have you started the server?", true).unwrap().contains("emacs --daemon"));
        assert!(hint_for("emacsclient", Status::Code(1), "*ERROR*: Display :93 can\u{2019}t be opened", true).is_some());
        assert_eq!(hint_for("htop", Status::Code(0), "", true), None);
    }

    #[test]
    fn a_chromium_that_asks_for_wayland_outright_is_told_where_that_comes_from() {
        // Brave on the owner's NixOS + niri, before the display set XDG_SESSION_TYPE.
        let brave = "[212065:212065:1214/021034.714282:ERROR:ui/ozone/platform/wayland/host/wayland_connection.cc:210] Failed to connect to Wayland display: No such file or directory (2)\n[212065:212065:1214/021034.716654:ERROR:ui/ozone/platform/wayland/ozone_platform_wayland.cc:288] Failed to initialize Wayland platform\n[212065:212065:1214/021034.716732:ERROR:ui/aura/env.cc:246] The platform failed to initialize.  Exiting.\n";
        let hint = hint_for("Brave", Status::Code(0), brave, true).unwrap();
        assert!(hint.contains("--ozone-platform=wayland") && hint.contains("Preferred Ozone platform"), "{hint}");
    }

    #[test]
    fn plain_text_drops_escapes_and_keeps_lines() {
        assert_eq!(plain(b"\x1b[1;31merror\x1b[0m: x\r\n\x1b]0;title\x07next\rover"), "error: x\nnext\nover");
        assert_eq!(last_lines("a\n\nb\nc\n", 2), ["b", "c"]);
        let mut tail = Vec::new();
        keep(&mut tail, &vec![b'a'; TAIL]);
        keep(&mut tail, b"end");
        assert_eq!((tail.len(), &tail[TAIL - 3..]), (TAIL, &b"end"[..]));
    }

    #[test]
    fn statuses_read_as_words() {
        assert_eq!(Status::Code(127).words(), "status 127");
        assert_eq!(Status::Signal(libc::SIGSEGV).words(), "a crash (SIGSEGV)");
        assert_eq!(Status::Signal(libc::SIGTERM).words(), "SIGTERM");
        assert!(notice("tode", Status::Code(1), Duration::from_millis(200), Some("hint")).contains("tode ended at once (0.2 s), status 1."));
    }
}
