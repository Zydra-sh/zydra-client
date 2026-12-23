// SPDX-License-Identifier: AGPL-3.0-only
//! What a window sends with a prompt (spec 4.6), the same on both desktops:
//! a terminal's title, folder, foreground command, screen and scrollback,
//! cleaned and capped; a picture of a graphical window; each only when it
//! changed since that window's last prompt. And the harness names the chat
//! shows and the commands that sign one in.

use std::collections::HashMap;
use std::hash::Hash;

use crate::text;
use crate::wire::Context;

/// History lines a terminal sends above its screen, at most.
pub const SCROLLBACK: usize = 200;
/// A terminal's context, at most (the newest lines kept).
pub const CONTEXT_LIMIT: usize = 16 * 1024;

/// What the chat calls a harness.
pub fn label_of(harness: &str) -> &'static str {
    match harness {
        "codex" => "Codex",
        "opencode" => "OpenCode",
        "hermes" => "Hermes",
        _ => "Claude Code",
    }
}

/// What Hermes does without asking, said where it is chosen and in its chats:
/// its adapter asks for file edits and for the commands its own list finds
/// risky, and has no mode that asks for all (0.23.6). So no job runs in it.
pub const HERMES_ASKS: &str = "Hermes asks before it edits files and before commands it finds risky. It runs other commands without asking.";

/// The command that signs `harness` in on this machine, in a terminal.
pub fn login_command(harness: &str) -> (&'static str, &'static [&'static str]) {
    match harness {
        "codex" => ("codex", &["login"]),
        _ => ("claude", &["auth", "login"]),
    }
}

/// llm-agents at the rev the image pins (flake.lock's `llm-agents`; move
/// both together), and its binary cache as its flake's `nixConfig` names it.
const LLM_AGENTS: &str = "github:numtide/llm-agents.nix/733d5b0fa81d5aad7c623dca8d8170ce411fba1d";
const LLM_AGENTS_CACHE: &str = "https://cache.numtide.com";
const LLM_AGENTS_KEY: &str = "niks3.numtide.com-1:DTx8wZduET09hRmMtKdQDxNNthLQETkc/yaX7M4qK0g=";

/// The command (argv) that installs `harness`'s ACP adapter into the
/// user's Nix profile, in a terminal: numtide's llm-agents builds it and
/// its cache serves it prebuilt. The cloud image carries Claude Code's
/// adapter; Codex's comes this way, since building it pulls a 0.5 GB codex
/// of its own. Nix gets exactly that cache and its key, never the flake's
/// whole `nixConfig` (`--accept-flake-config` would let a later llm-agents
/// commit set any option); stdin is no terminal, so Nix doesn't stop to ask
/// about each `nixConfig` setting (it did on scratch, 2026-12-20).
pub fn install_command(harness: &str) -> Vec<String> {
    let package = match harness {
        "codex" => "codex-acp",
        "opencode" => "opencode",
        "hermes" => "hermes-agent",
        _ => "claude-agent-acp",
    };
    let line = format!("nix --option extra-substituters {LLM_AGENTS_CACHE} --option extra-trusted-public-keys {LLM_AGENTS_KEY} profile install {LLM_AGENTS}#{package} </dev/null");
    vec!["sh".into(), "-c".into(), line]
}

/// What a terminal window sends with a prompt: its title, folder and
/// foreground command, then its screen and up to [`SCROLLBACK`] lines above
/// it, cleaned of escape sequences, bidi and zero-width characters, the
/// newest [`CONTEXT_LIMIT`] bytes.
pub fn terminal_context(title: &str, folder: Option<&str>, command: Option<&str>, screen: &str) -> String {
    let mut head = format!("Window: {}\n", text::plain(title));
    if let Some(folder) = folder {
        head.push_str(&format!("Folder: {}\n", text::plain(folder)));
    }
    if let Some(command) = command {
        head.push_str(&format!("Foreground command: {}\n", text::plain(command)));
    }
    head.push_str("Screen and scrollback:\n");
    let body = text::plain(screen);
    let room = CONTEXT_LIMIT.saturating_sub(head.len());
    let mut start = body.len().saturating_sub(room);
    while !body.is_char_boundary(start) {
        start += 1;
    }
    // Whole lines only.
    if start > 0 {
        start = body[start..].find('\n').map_or(body.len(), |newline| start + newline + 1);
    }
    head.push_str(&body[start..]);
    head
}

/// Process `pid`'s command line (Linux `/proc`), capped.
pub fn command_line(pid: u32) -> Option<String> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let line = String::from_utf8_lossy(&bytes).split('\0').filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then(|| text::cap(&line, 1024).to_owned())
}

/// The terminal an Emacs view draws on: `pid` (a window's foreground
/// process) is `emacsclient`, and its stdin is a terminal, by the name
/// `emacsclient -t` gave the daemon (ZPKM v2 spec 6).
pub fn emacs_view(pid: u32) -> Option<String> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let program = bytes.split(|byte| *byte == 0).next()?;
    if program.rsplit(|byte| *byte == b'/').next()? != b"emacsclient" {
        return None;
    }
    let tty = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    let tty = tty.to_str()?;
    (tty.starts_with("/dev/pts/") && tty[9..].bytes().all(|byte| byte.is_ascii_digit()) && tty.len() > 9).then(|| tty.to_owned())
}

/// What the desktop's Emacs daemon says of the view on `tty`: the named
/// function `zydra-context` (the zpkm-emacs package) answers the selected
/// window's file, major mode, line and active region as JSON, printed as
/// a Lisp string (so decoded twice). `server` is what `emacsclient -s`
/// takes: the local desktop's daemon is `zydra`, the cloud desktop's a
/// socket path. At most a second; `None` when there is no daemon, no frame
/// on that terminal, or the answer doesn't parse.
pub fn emacs_context(emacsclient: &std::path::Path, server: &str, tty: &str) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    #[derive(serde::Deserialize)]
    struct View {
        file: Option<String>,
        mode: String,
        line: u64,
        region: Option<String>,
    }
    let form = format!("(zydra-context \"{tty}\")");
    let mut child = Command::new(emacsclient)
        .args(["-s", server, "--eval", &form])
        .env_remove("ALTERNATE_EDITOR")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = String::new();
    child.stdout.take()?.take(256 * 1024).read_to_string(&mut out).ok()?;
    if !status.success() {
        return None;
    }
    let json: String = serde_json::from_str(out.trim_end()).ok()?;
    let view: View = serde_json::from_str(&json).ok()?;
    let mut text = match &view.file {
        Some(file) => format!("Emacs view: {} ({}), line {}\n", text::plain(file), text::plain(&view.mode), view.line),
        None => format!("Emacs view: a {} buffer with no file, line {}\n", text::plain(&view.mode), view.line),
    };
    if let Some(region) = view.region.filter(|region| !region.is_empty()) {
        text.push_str("Selected text:\n");
        text.push_str(&text::plain(text::cap(&region, CONTEXT_LIMIT)));
        text.push('\n');
    }
    Some(text)
}

/// A terminal's context with, for an Emacs view (`pid` its foreground
/// process), what the daemon (`emacsclient -s server`) says of the view
/// first.
pub fn with_emacs(pid: Option<u32>, terminal: String, emacsclient: &std::path::Path, server: &str) -> String {
    match pid.and_then(emacs_view).and_then(|tty| emacs_context(emacsclient, server, &tty)) {
        Some(emacs) => format!("{emacs}\n{terminal}"),
        None => terminal,
    }
}

/// A cheap fingerprint, so an unchanged window is not sent twice.
pub fn fingerprint(text: &str) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// What each window sent last, by the desktop's window key `W`, so an
/// unchanged window goes with one prompt only.
#[derive(Debug)]
pub struct Sent<W> {
    text: HashMap<W, u64>,
    picture: HashMap<W, u64>,
}

impl<W> Default for Sent<W> {
    fn default() -> Self {
        Self { text: HashMap::new(), picture: HashMap::new() }
    }
}

impl<W: Eq + Hash + Clone> Sent<W> {
    /// Window `window`'s text (agentd window id `id`) as context, or none
    /// when it didn't change since its last prompt.
    pub fn text_once(&mut self, window: &W, id: &str, context: String) -> Vec<Context> {
        let print = fingerprint(&context);
        if self.text.get(window) == Some(&print) {
            return Vec::new();
        }
        self.text.insert(window.clone(), print);
        vec![Context::Text { uri: format!("zydra://window/{id}/text"), text: context }]
    }

    /// Window `window`'s picture (base64 PNG) as context, unless it is the
    /// one sent last.
    pub fn picture_once(&mut self, window: &W, id: &str, data: String) -> Vec<Context> {
        let print = fingerprint(&data);
        if self.picture.get(window) == Some(&print) {
            return Vec::new();
        }
        self.picture.insert(window.clone(), print);
        vec![Context::Image { uri: format!("zydra://window/{id}/picture"), data }]
    }

    /// The window closed.
    pub fn forget(&mut self, window: &W) {
        self.text.remove(window);
        self.picture.remove(window);
    }
}

/// A file an agent offered (`offer_file`), checked and hashed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// The file, every link resolved.
    pub path: std::path::PathBuf,
    /// The name it is offered under ([`text::clean_name`]).
    pub name: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

impl Offer {
    /// The SHA-256 as the client protocol's `FileOffer` carries it.
    pub fn sha256_hex(&self) -> String {
        self.sha256.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// The tool's answer to the agent once the button shows.
    pub fn answer(&self) -> String {
        format!("The user sees a download button for {} ({}) in the chat; pressing it saves the file on their own computer after they confirm.", self.name, text::size_words(self.size))
    }
}

/// Checks an `offer_file` call, the same on both desktops: `path` must be
/// an absolute path to a regular file (links followed) under one of
/// `roots` (the home folder, the window's folder), at most
/// `zydra_proto::control::MAX_FILE_SIZE`. The resolved file is opened
/// through no link and without waiting, so a name swapped for a link or a
/// FIFO since the check is refused. Reads the file whole for its SHA-256:
/// call it off the event loop.
#[cfg(unix)]
pub fn prepare_offer(path: &str, name: Option<&str>, roots: &[std::path::PathBuf]) -> Result<Offer, String> {
    use sha2::Digest;
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    // A relative path would be read from the desktop's folder, not the agent's.
    if !std::path::Path::new(path).is_absolute() {
        return Err(format!("{path} is not an absolute path"));
    }
    let real = std::fs::canonicalize(path).map_err(|error| format!("{path}: {error}"))?;
    let roots: Vec<std::path::PathBuf> = roots.iter().filter_map(|root| std::fs::canonicalize(root).ok()).collect();
    if !roots.iter().any(|root| real.starts_with(root)) {
        return Err(format!("{path} is outside the home folder and the window's folder"));
    }
    let not_a_file = || format!("{path} is not a file");
    let mut file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(&real).map_err(|error| match error.raw_os_error() {
        Some(libc::ELOOP) => not_a_file(),
        _ => format!("{path}: {error}"),
    })?;
    let metadata = file.metadata().map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err(not_a_file());
    }
    if metadata.len() > zydra_proto::control::MAX_FILE_SIZE {
        return Err(format!("{path} is larger than 2 GiB"));
    }
    let own = real.file_name().and_then(|name| name.to_str()).unwrap_or("download");
    let name = text::clean_name(name.unwrap_or(own));
    let mut hash = sha2::Sha256::new();
    let mut buffer = vec![0u8; 1 << 16];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buffer).map_err(|error| error.to_string())?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > zydra_proto::control::MAX_FILE_SIZE {
            return Err(format!("{path} is larger than 2 GiB"));
        }
        hash.update(&buffer[..read]);
    }
    Ok(Offer { path: real, name, size, sha256: hash.finalize().into() })
}

/// Files are offered by the local desktop and the guest, both Unix: the
/// last open goes through no link, which only Unix promises here.
#[cfg(not(unix))]
pub fn prepare_offer(path: &str, _name: Option<&str>, _roots: &[std::path::PathBuf]) -> Result<Offer, String> {
    Err(format!("{path}: files are offered from Linux and macOS desktops only"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offered_file_must_be_a_file_under_home_or_the_window_folder() {
        let dir = std::env::temp_dir().join(format!("zydra-offer-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("work")).unwrap();
        std::fs::write(dir.join("work/report.txt"), b"abc").unwrap();
        std::fs::write(dir.join("secret"), b"x").unwrap();
        std::os::unix::fs::symlink(dir.join("secret"), dir.join("work/link")).unwrap();
        let roots = [dir.join("work")];
        let offer = prepare_offer(dir.join("work/report.txt").to_str().unwrap(), Some("../r.txt"), &roots).unwrap();
        assert_eq!((offer.name.as_str(), offer.size), ("r.txt", 3));
        assert_eq!(offer.sha256_hex(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(offer.path.ends_with("work/report.txt"));
        assert!(prepare_offer(dir.join("secret").to_str().unwrap(), None, &roots).unwrap_err().contains("outside"));
        assert!(prepare_offer(dir.join("work/link").to_str().unwrap(), None, &roots).unwrap_err().contains("outside"), "a link out is outside");
        assert!(prepare_offer(dir.join("work").to_str().unwrap(), None, &roots).unwrap_err().contains("not a file"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_terminals_context_is_capped_cleaned_and_names_the_window() {
        let screen: String = (0..2000).map(|line| format!("\u{1B}[31merror\u{1B}[0m line {line} \u{202E}x\u{200B}\n")).collect();
        let context = terminal_context("cargo test", Some("/home/me/work"), Some("cargo test"), &screen);
        assert!(context.len() <= CONTEXT_LIMIT, "{}", context.len());
        assert!(context.starts_with("Window: cargo test\nFolder: /home/me/work\nForeground command: cargo test\nScreen and scrollback:\n"));
        assert!(context.trim_end().ends_with("error line 1999 x"), "the newest lines stay");
        assert!(!context.contains('\u{1B}') && !context.contains('\u{202E}') && !context.contains('\u{200B}'));
        let body = &context[context.find("scrollback:\n").unwrap() + 12..];
        assert!(body.starts_with("error line "), "whole lines only: {:?}", &body[..30]);
    }

    #[test]
    fn unchanged_window_text_is_not_sent_twice() {
        let mut sent = Sent::default();
        assert_eq!(sent.text_once(&3, "w3", "same".into()).len(), 1);
        assert!(sent.text_once(&3, "w3", "same".into()).is_empty());
        assert_eq!(sent.text_once(&3, "w3", "changed".into()).len(), 1);
        assert_eq!(sent.text_once(&4, "w4", "same".into()).len(), 1, "per window");
        assert_eq!(sent.picture_once(&3, "w3", "same".into()).len(), 1, "a picture is not text");
        sent.forget(&3);
        assert_eq!(sent.text_once(&3, "w3", "changed".into()).len(), 1, "a closed window starts over");
    }

    /// A pty pair's slave, by name, open: a terminal for a test process.
    fn pty() -> (std::fs::File, String) {
        use std::os::fd::FromRawFd;
        // SAFETY: plain libc pty calls on a descriptor this test owns.
        unsafe {
            let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(master >= 0 && libc::grantpt(master) == 0 && libc::unlockpt(master) == 0);
            let name = std::ffi::CStr::from_ptr(libc::ptsname(master)).to_string_lossy().into_owned();
            std::mem::forget(std::fs::File::from_raw_fd(master));
            (std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap(), name)
        }
    }

    #[test]
    fn an_emacsclient_on_a_terminal_is_an_emacs_view_by_that_terminals_name() {
        use std::os::unix::process::CommandExt;
        let (slave, name) = pty();
        // A shell named emacsclient (a multicall coreutils `sleep` refuses
        // another name), which stays the process (`; :` keeps it from
        // exec'ing sleep), once its command line is in place.
        let named = |arg0: &str| {
            let mut command = std::process::Command::new("sh");
            command.arg0(arg0).args(["-c", "sleep 30; :"]);
            command
        };
        let started = |child: std::process::Child, arg0: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !std::fs::read(format!("/proc/{}/cmdline", child.id())).is_ok_and(|line| line.starts_with(arg0.as_bytes())) {
                assert!(std::time::Instant::now() < deadline, "{arg0} never started");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child
        };
        let mut view = started(named("emacsclient").stdin(slave.try_clone().unwrap()).spawn().unwrap(), "emacsclient");
        let mut other = started(named("sh").stdin(slave).spawn().unwrap(), "sh");
        let mut piped = started(named("/nix/store/x/bin/emacsclient").stdin(std::process::Stdio::piped()).spawn().unwrap(), "/nix/store/x/bin/emacsclient");
        assert_eq!(emacs_view(view.id()), Some(name));
        assert_eq!(emacs_view(other.id()), None, "not emacsclient");
        assert_eq!(emacs_view(piped.id()), None, "no terminal on its stdin");
        for child in [&mut view, &mut other, &mut piped] {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    #[test]
    fn the_daemons_answer_becomes_the_views_file_line_and_selection() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("zydra-emacs-context-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        // As zydra-context prints it: a Lisp string holding ASCII JSON.
        let answer = r#""{\"file\": \"/home/u/notes/20261221T101500--plan__work.org\", \"mode\": \"org-mode\", \"line\": 4, \"region\": \"line four \\u00e9 \\\"quoted\\\"\"}""#;
        let good = script("good", &format!("[ \"$1 $2 $3 $4\" = '-s /run/user/1000/zydra-emacs/server --eval (zydra-context \"/dev/pts/7\")' ] || exit 3\ncat <<'END'\n{answer}\nEND"));
        // The cloud desktop names its daemon by its socket.
        let text = emacs_context(&good, "/run/user/1000/zydra-emacs/server", "/dev/pts/7").expect("an answer");
        assert_eq!(text, "Emacs view: /home/u/notes/20261221T101500--plan__work.org (org-mode), line 4\nSelected text:\nline four \u{e9} \"quoted\"\n");
        let no_file = script("nofile", r#"echo '"{\"file\": null, \"mode\": \"org-agenda-mode\", \"line\": 2, \"region\": null}"'"#);
        assert_eq!(emacs_context(&no_file, "zydra", "/dev/pts/7").as_deref(), Some("Emacs view: a org-agenda-mode buffer with no file, line 2\n"));
        let refused = script("refused", "echo '*ERROR*: zydra-context: no Emacs frame on /dev/pts/7' >&2; exit 1");
        assert_eq!(emacs_context(&refused, "zydra", "/dev/pts/7"), None);
        let hung = script("hung", "exec sleep 30");
        let started = std::time::Instant::now();
        assert_eq!(emacs_context(&hung, "zydra", "/dev/pts/7"), None);
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "a hung daemon costs about a second");
        assert_eq!(emacs_context(&dir.join("missing"), "zydra", "/dev/pts/7"), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
