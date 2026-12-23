// SPDX-License-Identifier: AGPL-3.0-only
//! `zydra ssh [USER@]HOST`: the desktop on a machine of the user's own,
//! through the user's own OpenSSH (`ssh`, or `--ssh-program`), so
//! `~/.ssh/config`, the agent, `known_hosts`, ProxyJump and FIDO keys all
//! apply as they do for `ssh HOST`. None of the cloud's rules do: no
//! pinned host keys, no demo, no `zydra login`.
//!
//! Before the terminal turns into the desktop, [`prepare`] runs two short
//! ssh commands: `ssh -G` (a keepalive where the user's config sets none,
//! so a dead link is noticed and the client reconnects) and a probe that
//! finds the zydra on HOST that speaks this version. When there is none it
//! asks first, then copies this binary (a static Linux build, of HOST's
//! architecture) to `~/.local/bin/zydra` there, the SHA-256 checked on
//! HOST before the copy takes that name; otherwise it says how to install
//! zydra there.
//!
//! The protocol then runs over `ssh -T HOST zydra relay -s NAME`
//! (`crate::mux::relay`), which starts or attaches HOST's local desktop
//! and copies bytes. Reconnecting runs that command again; the desktop and
//! its shells keep running between connections. Every command goes to the
//! user's shell there as `sh -c 'SCRIPT' zydra-ssh WORDS...`, so it reads
//! the same in bash, zsh and fish.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Result, anyhow, bail};

use super::passthrough::{Passthrough, PtyRequest};
use super::system_ssh::{self, SystemSshTransport};
use super::{Opened, Prompt, SharedPrompt, Stop, Transport, TtyPrompt};
use crate::cli::{Args, OtherVersion, Remote, Target};

/// `zydra relay`'s exit status when the desktop there runs another
/// version and the client did not say what to do (`--other-version`).
pub const RELAY_OTHER_VERSION: u8 = 98;
/// The start of the relay's last stderr line then; the version follows.
pub const RELAY_RUNS: &str = "zydra relay: the desktop here runs zydra ";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// ssh's exit status when it could not connect or log in.
const SSH_FAILED: u32 = 255;
/// Where the copy goes, from the home directory there.
const INSTALL_DIR: &str = ".local/bin";
const INSTALL_HELP: &str = "https://github.com/zydra-sh/zydra-client#install";
/// The keepalive added where `ssh -G` says the config sets none: a link
/// that went dead ends ssh within about 45 s, and the client reconnects.
const KEEPALIVE: [&str; 2] = ["ServerAliveInterval=15", "ServerAliveCountMax=3"];

/// Every zydra on PATH there and in `~/.local/bin`, with what its
/// `--version` says, then the system's name and architecture, the runtime
/// directory and, under systemd, whether the user lingers.
const PROBE: &str = r#"for z in "$HOME/.local/bin/zydra" "$(command -v zydra)"; do if [ -n "$z" ] && [ -f "$z" ] && [ -x "$z" ]; then echo "zydra-path $z"; echo "zydra-version $("$z" --version 2>/dev/null | head -n 1)"; fi; done; echo "zydra-system $(uname -s) $(uname -m)"; echo "zydra-runtime $XDG_RUNTIME_DIR"; if [ -d /run/systemd/system ] && command -v loginctl >/dev/null 2>&1; then echo "zydra-linger $(loginctl show-user "$(id -un)" --property=Linger --value 2>/dev/null)"; fi"#;
/// stdin to `~/$2/zydra`, by way of a new temporary file (`mktemp`) that
/// takes the real name only once its SHA-256 is `$1`.
const INSTALL: &str = r#"d="$HOME/$2"; mkdir -p "$d" || exit 1; t=$(mktemp "$d/.zydra-copy.XXXXXX") || exit 1; if ! cat > "$t"; then rm -f "$t"; exit 1; fi; s=$(sha256sum "$t" 2>/dev/null || shasum -a 256 "$t" 2>/dev/null); s=${s%% *}; if [ -z "$s" ]; then rm -f "$t"; echo "zydra-install: no sha256sum or shasum to check the copy with" >&2; exit 3; fi; if [ "$s" != "$1" ]; then rm -f "$t"; echo "zydra-install: the SHA-256 of the copy is $s, not $1" >&2; exit 3; fi; chmod 755 "$t" && mv -f "$t" "$d/zydra" && echo "zydra-installed $d/zydra""#;
/// `$1 WORDS...`: the relay.
const RUN: &str = r#"z=$1; shift; exec "$z" "$@""#;

/// A command for the user's shell there: `sh -c 'SCRIPT' zydra-ssh WORDS`.
fn remote(script: &str, words: &[&str]) -> String {
    debug_assert!(!script.contains('\''), "a script goes inside single quotes");
    let mut command = format!("sh -c '{script}' zydra-ssh");
    for word in words {
        command.push(' ');
        command.push_str(&quote(word));
    }
    command
}

/// `word` for a POSIX shell: as it is when every character is plain, else
/// in single quotes.
fn quote(word: &str) -> String {
    if !word.is_empty() && word.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/._-+=:@%,".contains(&byte)) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// What the probe found on the other machine.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Probe {
    pub found: Vec<Found>,
    /// `uname -s` and `uname -m` there.
    pub os: String,
    pub arch: String,
    /// `XDG_RUNTIME_DIR` there, where the desktop's socket goes.
    pub runtime: String,
    /// Under systemd: `loginctl`'s Linger for the user (`yes`, `no`).
    pub linger: Option<String>,
}

/// One zydra there.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Found {
    pub path: String,
    /// The version its `--version` names, when it names one.
    pub version: Option<String>,
}

impl Probe {
    /// What the probe printed. The other machine's words reach this
    /// terminal in questions, so control characters are dropped first.
    pub fn parse(text: &str) -> Self {
        let mut probe = Self::default();
        let text: String = text.chars().filter(|char| *char == '\n' || !char.is_control()).collect();
        // The path the next version line is about: none for a path found
        // twice (on PATH and in ~/.local/bin), which keeps its first.
        let mut current = None;
        for line in text.lines() {
            if let Some(path) = line.strip_prefix("zydra-path ") {
                current = (!probe.found.iter().any(|found| found.path == path)).then_some(probe.found.len());
                if current.is_some() {
                    probe.found.push(Found { path: path.to_owned(), version: None });
                }
            } else if let Some(said) = line.strip_prefix("zydra-version ") {
                let mut words = said.split_whitespace();
                let version = (words.next() == Some("zydra")).then(|| words.next()).flatten().map(str::to_owned);
                if let Some(found) = current.take().map(|index| &mut probe.found[index]) {
                    found.version = version;
                }
            } else if let Some(runtime) = line.strip_prefix("zydra-runtime ") {
                probe.runtime = runtime.trim().to_owned();
            } else if let Some(linger) = line.strip_prefix("zydra-linger ") {
                probe.linger = Some(linger.trim().to_owned());
            } else if let Some(system) = line.strip_prefix("zydra-system ") {
                let mut words = system.split_whitespace();
                probe.os = words.next().unwrap_or_default().to_owned();
                probe.arch = words.next().unwrap_or_default().to_owned();
            }
        }
        probe
    }

    /// systemd removes `/run/user/UID` once the user's last login ends,
    /// unless the user lingers: the desktop would run on with its socket
    /// gone, and the next `zydra ssh` would start another one.
    fn loses_socket(&self) -> bool {
        self.linger.as_deref() == Some("no") && self.runtime.starts_with("/run/user/")
    }

    /// The first zydra there of this version.
    fn matching(&self) -> Option<&Found> {
        self.found.iter().find(|found| found.version.as_deref() == Some(VERSION))
    }

    /// The first zydra there of another version.
    fn other(&self) -> Option<(&Found, &str)> {
        self.found.iter().find_map(|found| Some((found, found.version.as_deref().filter(|version| *version != VERSION)?)))
    }
}

/// This zydra, as a copy for another machine.
#[derive(Clone, Debug)]
pub struct Build {
    pub binary: PathBuf,
    /// `std::env::consts::ARCH`.
    pub arch: &'static str,
    /// A static Linux build: one file that runs on any Linux of its
    /// architecture.
    pub copyable: bool,
}

impl Build {
    fn this() -> Option<Self> {
        let binary = std::env::current_exe().ok()?;
        Some(Self { binary, arch: std::env::consts::ARCH, copyable: cfg!(all(target_os = "linux", target_env = "musl")) })
    }

    /// It runs on the machine the probe saw.
    fn fits(&self, probe: &Probe) -> bool {
        let arch = |name: &str| match name {
            "amd64" => "x86_64".to_owned(),
            "arm64" => "aarch64".to_owned(),
            other => other.to_owned(),
        };
        self.copyable && probe.os == "Linux" && arch(&probe.arch) == arch(self.arch)
    }
}

/// The user's ssh with the command line's options and destination.
struct Ssh {
    program: PathBuf,
    /// `system_ssh::arguments`: options, `--`, the destination.
    words: Vec<OsString>,
    /// `[USER@]HOST`, for messages.
    host: String,
}

impl Ssh {
    fn new(args: &Args) -> Self {
        Self { program: program(args), words: system_ssh::arguments(args), host: args.destination() }
    }

    /// Runs `command` there with stdin from `input` (else nothing) and
    /// returns its stdout; its stderr goes into the error.
    fn run(&self, command: &str, input: Option<&Path>) -> Result<String, String> {
        let stdin = match input {
            Some(path) => Stdio::from(std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?),
            None => Stdio::null(),
        };
        let output = Command::new(&self.program)
            .arg("-T")
            .args(&self.words)
            .arg(command)
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|error| format!("{}: {error}", self.program.display()))?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }
        // The other machine's words, printed on this terminal: no control
        // characters.
        let said: String = String::from_utf8_lossy(&output.stderr).chars().filter(|char| *char == '\n' || !char.is_control()).collect();
        let said = said.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ");
        let status = output.status.code().map_or_else(|| "a signal".to_owned(), |code| format!("exit status {code}"));
        Err(format!("ssh {} ended with {status}{}{said}", self.host, if said.is_empty() { "" } else { ": " }))
    }

    /// The keepalive options to add: none when the config sets its own
    /// (`ssh -G` prints the options it would use, without connecting).
    fn keepalive(&self) -> Vec<String> {
        let Ok(output) = Command::new(&self.program).arg("-G").args(&self.words).stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
        keepalive(&String::from_utf8_lossy(&output.stdout))
    }
}

fn program(args: &Args) -> PathBuf {
    args.ssh_program.clone().unwrap_or_else(|| "ssh".into())
}

/// [`KEEPALIVE`] when `ssh -G`'s output sets no `serveraliveinterval`.
fn keepalive(config: &str) -> Vec<String> {
    let set = config.lines().any(|line| line.strip_prefix("serveraliveinterval ").is_some_and(|value| value.trim() != "0"));
    if set || !config.lines().any(|line| line.starts_with("serveraliveinterval ")) { Vec::new() } else { KEEPALIVE.map(str::to_owned).to_vec() }
}

/// `zydra ssh`'s steps before the desktop: the keepalive, and the zydra on
/// HOST (found, or copied after asking). Does nothing for other targets.
pub fn prepare(args: &mut Args) -> Result<(), String> {
    let Target::Ssh(remote) = &args.target else { return Ok(()) };
    let mut remote = remote.clone();
    remote.options = Ssh::new(args).keepalive();
    args.target = Target::Ssh(remote.clone());
    let build = Build::this().ok_or("zydra ssh: this program's own path is unknown")?;
    remote.zydra = Some(find_or_install(&Ssh::new(args), &mut TtyPrompt, &build)?);
    args.target = Target::Ssh(remote);
    Ok(())
}

/// [`prepare`] asking on `prompt`: a source from `config.toml` (`crate::sources`)
/// is prepared while the client already draws, so its questions come as the
/// client's own cards.
pub fn prepare_with(args: &mut Args, prompt: &mut dyn Prompt) -> Result<(), String> {
    let Target::Ssh(remote) = &args.target else { return Ok(()) };
    let mut remote = remote.clone();
    remote.options = Ssh::new(args).keepalive();
    args.target = Target::Ssh(remote.clone());
    let build = Build::this().ok_or("zydra ssh: this program's own path is unknown")?;
    remote.zydra = Some(find_or_install(&Ssh::new(args), prompt, &build)?);
    args.target = Target::Ssh(remote);
    Ok(())
}

/// The path of the zydra on HOST that speaks this version: found, copied
/// there after `prompt` said yes, or the one of another version the user
/// chose to use anyway.
fn find_or_install(ssh: &Ssh, prompt: &mut dyn Prompt, build: &Build) -> Result<String, String> {
    let probe = Probe::parse(&ssh.run(&remote(PROBE, &[]), None)?);
    let host = &ssh.host;
    if probe.loses_socket() {
        let question = format!(
            "On {host} your desktop's socket goes in {}, which systemd removes when your last login there ends: after a dropped connection the desktop would run on out of reach, and zydra ssh would start a new one. `loginctl enable-linger` on {host} keeps it.\nEnter: go on   q: quit",
            probe.runtime
        );
        if prompt.choose(&question, "\rq") == Some('q') {
            return Err(format!("Nothing was started on {host}."));
        }
    }
    if let Some(found) = probe.matching() {
        return Ok(found.path.clone());
    }
    let other = probe.other();
    let copy = build.fits(&probe);
    let situation = match other {
        Some((found, version)) => format!("{host} has zydra {version} ({}); this is zydra {VERSION}, and zydra ssh runs the same version there.", found.path),
        None => format!("{host} has no zydra; zydra ssh runs zydra {VERSION} there (zydra relay)."),
    };
    let mut hints = Vec::new();
    let mut keys = String::new();
    if copy {
        let size = std::fs::metadata(&build.binary).map_or(0, |metadata| metadata.len());
        hints.push(format!("Enter: copy this zydra ({} {}, {:.1} MB) to ~/{INSTALL_DIR}/zydra there", probe.os, probe.arch, size as f64 / 1e6));
        keys.push('\r');
    }
    if let Some((_, version)) = other {
        hints.push(format!("a: use its zydra {version} anyway"));
        keys.push('a');
    }
    let instructions = format!("{situation} Install zydra {VERSION} there ({INSTALL_HELP}), then run zydra ssh again.");
    if keys.is_empty() {
        return Err(instructions);
    }
    hints.push("q: quit".into());
    keys.push('q');
    match prompt.choose(&format!("{situation}\n{}", hints.join("   ")), &keys) {
        Some('\r') => {
            let path = install(ssh, build)?;
            prompt.notice(&format!("Copied zydra {VERSION} to {host}:{path}, its SHA-256 checked there."));
            let probe = Probe::parse(&ssh.run(&remote(PROBE, &[]), None)?);
            match probe.matching() {
                Some(found) => Ok(found.path.clone()),
                None => Err(format!("Copied zydra to {host}:{path}, but it does not run there as zydra {VERSION}.")),
            }
        }
        Some('a') => Ok(other.map(|(found, _)| found.path.clone()).unwrap_or_default()),
        _ => Err(instructions),
    }
}

/// Copies `build` to `~/.local/bin/zydra` on HOST; returns its path there.
fn install(ssh: &Ssh, build: &Build) -> Result<String, String> {
    let sha256 = sha256(&build.binary).map_err(|error| format!("{}: {error}", build.binary.display()))?;
    let said = ssh.run(&remote(INSTALL, &[&sha256, INSTALL_DIR]), Some(&build.binary))?;
    said.lines().find_map(|line| line.strip_prefix("zydra-installed ")).map(str::to_owned).ok_or_else(|| format!("ssh {}: the copy did not say where it went", ssh.host))
}

/// A file's SHA-256 in lowercase hex.
fn sha256(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = vec![0; 1 << 16];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        context.update(&buffer[..read]);
    }
    Ok(context.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The protocol over `ssh -T HOST zydra relay -s NAME`.
pub struct OwnTransport {
    ssh: SystemSshTransport,
    prompt: SharedPrompt,
    host: String,
    zydra: String,
    session: String,
    /// The user's answer to a desktop of another version there.
    other: Option<OtherVersion>,
}

impl OwnTransport {
    pub fn new(args: &Args, remote: &Remote, prompt: SharedPrompt) -> Result<Self> {
        let zydra = remote.zydra.clone().ok_or_else(|| anyhow!("no zydra was found on {}", args.destination()))?;
        Ok(Self { ssh: SystemSshTransport::new(program(args), args), prompt, host: args.destination(), zydra, session: remote.session.clone(), other: None })
    }

    fn command(&self) -> String {
        let mut words = vec![self.zydra.as_str(), "relay", "-s", self.session.as_str()];
        if let Some(other) = self.other {
            words.extend(["--other-version", other.word()]);
        }
        remote(RUN, &words)
    }

    /// Asks what to do about a desktop of `version` there, as `zydra` asks
    /// about the local one.
    fn ask(&self, version: &str) -> Result<OtherVersion> {
        let question = format!("The desktop on {} runs zydra {version}; this is zydra {VERSION}.\nEnter: attach anyway   r: restart it (your shells close)   q: quit", self.host);
        let (interactive, answer) = {
            let mut prompt = self.prompt.lock().expect("prompt lock");
            (prompt.interactive(), prompt.choose(&question, "\rrq"))
        };
        match answer {
            Some('\r') => Ok(OtherVersion::Attach),
            Some('r') => Ok(OtherVersion::Restart),
            // Without a terminal (`--dump`) the client attaches.
            None if !interactive => Ok(OtherVersion::Attach),
            _ => bail!(Stop(format!("The desktop on {} runs zydra {version}; nothing was changed.", self.host))),
        }
    }
}

/// The version after the relay's [`RELAY_RUNS`] in its stderr.
fn other_version(said: &str) -> Option<&str> {
    let (_, after) = said.rsplit_once(RELAY_RUNS)?;
    after.split_whitespace().next()
}

impl Transport for OwnTransport {
    async fn open(&mut self, hello: &[u8]) -> Result<Opened> {
        loop {
            self.ssh.set_command(self.command());
            let opened = self.ssh.open(hello).await?;
            let Opened::Refused { hint, status } = opened else {
                // A restart happens once; later connections find this
                // version running.
                if self.other == Some(OtherVersion::Restart) {
                    self.other = None;
                }
                return Ok(opened);
            };
            let said = hint.as_str().trim();
            if status == Some(u32::from(RELAY_OTHER_VERSION))
                && self.other.is_none()
                && let Some(version) = other_version(said)
            {
                self.other = Some(self.ask(version)?);
                continue;
            }
            // ssh could not reach HOST or log in: the session retries.
            if status == Some(SSH_FAILED) || status.is_none() {
                bail!("{}", if said.is_empty() { "ssh ended" } else { said });
            }
            let status = status.map_or_else(String::new, |status| format!(" (exit status {status})"));
            bail!(Stop(format!("zydra relay on {} stopped{status}: {said}", self.host)));
        }
    }

    async fn passthrough(&mut self, pty: &PtyRequest) -> Result<Passthrough> {
        self.ssh.passthrough(pty).await
    }

    async fn close(&mut self) {
        self.ssh.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_fit_in_single_quotes_and_words_are_quoted() {
        for script in [PROBE, INSTALL, RUN] {
            assert!(!script.contains('\''), "{script}");
        }
        assert_eq!(remote(RUN, &["/home/me/.local/bin/zydra", "relay", "-s", "local"]), format!("sh -c '{RUN}' zydra-ssh /home/me/.local/bin/zydra relay -s local"));
        assert_eq!(quote("/home/my files/zydra"), "'/home/my files/zydra'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
    }

    #[test]
    fn the_probe_lists_each_zydra_once_with_its_version() {
        let text = "zydra-path /h/.local/bin/zydra\nzydra-version zydra 0.0.1 (local desktop preview)\x1b]0;owned\x07\nzydra-path /usr/bin/zydra\nzydra-version \nzydra-path /h/.local/bin/zydra\nzydra-version zydra 0.0.1\nzydra-system Linux aarch64\n";
        let probe = Probe::parse(text);
        assert_eq!(
            probe,
            Probe {
                found: vec![Found { path: "/h/.local/bin/zydra".into(), version: Some("0.0.1".into()) }, Found { path: "/usr/bin/zydra".into(), version: None }],
                os: "Linux".into(),
                arch: "aarch64".into(),
                ..Probe::default()
            }
        );
        assert_eq!(probe.matching(), None);
        // The other machine's words reach this terminal: no escapes.
        assert_eq!(Probe::parse("zydra-path /x\x1b[2J\x07\n").found[0].path, "/x[2J");
        assert_eq!(probe.other().map(|(found, version)| (found.path.as_str(), version)), Some(("/h/.local/bin/zydra", "0.0.1")));
        let build = Build { binary: "/z".into(), arch: "aarch64", copyable: true };
        assert!(build.fits(&probe));
        assert!(build.fits(&Probe { arch: "arm64".into(), ..probe.clone() }));
        assert!(!build.fits(&Probe { os: "Darwin".into(), ..probe.clone() }));
        assert!(!Build { copyable: false, ..build.clone() }.fits(&probe));
        assert!(!Build { arch: "x86_64", ..build }.fits(&probe));
    }

    /// systemd without lingering removes the runtime directory, and the
    /// desktop's socket with it, when the last login ends.
    #[test]
    fn a_runtime_directory_systemd_removes_is_noticed() {
        let probe = |text: &str| Probe::parse(text);
        assert!(probe("zydra-runtime /run/user/1000\nzydra-linger no\n").loses_socket());
        assert!(!probe("zydra-runtime /run/user/1000\nzydra-linger yes\n").loses_socket());
        assert!(!probe("zydra-runtime /run/user/1000\n").loses_socket(), "no systemd: nothing removes it");
        assert!(!probe("zydra-runtime \nzydra-linger no\n").loses_socket(), "no runtime directory: the socket goes in /tmp");
    }

    #[test]
    fn a_keepalive_is_added_only_where_the_config_sets_none() {
        assert_eq!(keepalive("user me\nserveraliveinterval 0\nserveralivecountmax 3\n"), KEEPALIVE.map(str::to_owned).to_vec());
        assert!(keepalive("serveraliveinterval 30\n").is_empty());
        assert!(keepalive("").is_empty(), "an ssh without -G gets nothing added");
    }

    #[test]
    fn the_relays_other_version_is_read_from_its_last_line() {
        assert_eq!(other_version(&format!("Warning: Permanently added 'box'.{RELAY_RUNS}0.1.0")), Some("0.1.0"));
        assert_eq!(other_version("zydra relay: no such file"), None);
    }

    /// The answers a test gives, and the questions it was asked.
    #[derive(Default)]
    struct Answers {
        answers: Vec<char>,
        asked: Vec<String>,
        notices: Vec<String>,
    }

    impl Prompt for Answers {
        fn interactive(&self) -> bool {
            true
        }
        fn passphrase(&mut self, _key: &Path) -> Option<String> {
            None
        }
        fn confirm(&mut self, _question: &str) -> bool {
            false
        }
        fn notice(&mut self, line: &str) {
            self.notices.push(line.to_owned());
        }
        fn choose(&mut self, question: &str, keys: &str) -> Option<char> {
            self.asked.push(question.to_owned());
            let answer = self.answers.pop()?;
            assert!(keys.contains(answer), "{answer:?} is not one of {keys:?}");
            Some(answer)
        }
    }

    /// A machine in a directory: a stand-in for ssh that runs the remote
    /// command here with HOME at `home`, and a PATH without any real zydra.
    /// It is a Linux box of this build's architecture (its `uname` says
    /// so) on every system the tests run on.
    #[cfg(unix)]
    struct Machine {
        dir: PathBuf,
    }

    #[cfg(unix)]
    impl Machine {
        fn new(name: &str, corrupt: bool) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("zydra-own-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("home")).unwrap();
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            let uname = format!("#!/bin/sh\ncase \"$1\" in -s) echo Linux;; -m) echo {};; *) exit 1;; esac\n", std::env::consts::ARCH);
            std::fs::write(dir.join("bin/uname"), uname).unwrap();
            std::fs::set_permissions(dir.join("bin/uname"), std::fs::Permissions::from_mode(0o755)).unwrap();
            // The copy arrives with a byte more when `corrupt`.
            let stdin = if corrupt { r#"{ cat; echo x; } | "# } else { "" };
            let ssh = format!(
                "#!/bin/sh\n[ \"$1\" = -G ] && {{ echo 'serveraliveinterval 0'; exit 0; }}\nwhile [ \"$1\" != -- ]; do shift; done\nshift 2\nP=; IFS=:; for d in $PATH; do [ -x \"$d/zydra\" ] || P=\"$P${{P:+:}}$d\"; done; unset IFS\n{stdin}HOME={home} XDG_RUNTIME_DIR={home}/run PATH=\"{bin}:$P\" exec sh -c \"$1\"\n",
                home = dir.join("home").display(),
                bin = dir.join("bin").display()
            );
            std::fs::write(dir.join("ssh"), ssh).unwrap();
            std::fs::set_permissions(dir.join("ssh"), std::fs::Permissions::from_mode(0o755)).unwrap();
            Self { dir }
        }

        fn ssh(&self) -> Ssh {
            Ssh { program: self.dir.join("ssh"), words: vec!["--".into(), "box".into()], host: "box".into() }
        }

        /// An executable that says it is zydra `version`.
        fn zydra(&self, path: &Path, version: &str) {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("#!/bin/sh\necho 'zydra {version} (local desktop preview)'\n")).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn installed(&self) -> PathBuf {
            self.dir.join("home/.local/bin/zydra")
        }

        /// This build, as a stand-in that says this version.
        fn build(&self, copyable: bool) -> Build {
            let binary = self.dir.join("this-zydra");
            self.zydra(&binary, VERSION);
            Build { binary, arch: std::env::consts::ARCH, copyable }
        }
    }

    #[cfg(unix)]
    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// No zydra there: the client asks, then copies itself, checked; the
    /// next time it finds that copy and asks nothing.
    #[cfg(unix)]
    #[test]
    fn a_missing_zydra_is_copied_only_after_asking() {
        let machine = Machine::new("copy", false);
        let build = machine.build(true);
        let mut prompt = Answers { answers: vec!['\r'], ..Answers::default() };
        let path = find_or_install(&machine.ssh(), &mut prompt, &build).unwrap();
        assert_eq!(path, machine.installed().display().to_string());
        assert_eq!(std::fs::read(machine.installed()).unwrap(), std::fs::read(&build.binary).unwrap());
        assert_eq!(prompt.asked.len(), 1);
        assert!(prompt.asked[0].starts_with("box has no zydra;"), "{}", prompt.asked[0]);
        assert!(prompt.asked[0].contains("Enter: copy this zydra"), "{}", prompt.asked[0]);
        assert!(prompt.notices[0].contains("SHA-256 checked there"), "{:?}", prompt.notices);
        let mut again = Answers::default();
        assert_eq!(find_or_install(&machine.ssh(), &mut again, &build).unwrap(), path);
        assert!(again.asked.is_empty(), "{:?}", again.asked);
    }

    /// q (or no terminal): nothing is copied, and the error says how to
    /// install zydra there.
    #[cfg(unix)]
    #[test]
    fn declining_copies_nothing_and_says_how_to_install() {
        let machine = Machine::new("decline", false);
        let build = machine.build(true);
        for answers in [vec!['q'], vec![]] {
            let mut prompt = Answers { answers, ..Answers::default() };
            let error = find_or_install(&machine.ssh(), &mut prompt, &build).unwrap_err();
            assert!(error.contains(INSTALL_HELP), "{error}");
            assert!(!machine.installed().exists());
        }
    }

    /// A copy that arrives changed never takes the name zydra.
    #[cfg(unix)]
    #[test]
    fn a_copy_with_another_checksum_is_removed() {
        let machine = Machine::new("corrupt", true);
        let build = machine.build(true);
        let mut prompt = Answers { answers: vec!['\r'], ..Answers::default() };
        let error = find_or_install(&machine.ssh(), &mut prompt, &build).unwrap_err();
        assert!(error.contains("SHA-256"), "{error}");
        assert!(!machine.installed().exists());
        let left: Vec<_> = std::fs::read_dir(machine.dir.join("home/.local/bin")).unwrap().collect();
        assert!(left.is_empty(), "the temporary copy stays behind: {left:?}");
    }

    /// Another version there: replace it with this one (Enter) or use it
    /// as it is (a). A build that cannot be copied offers only the latter.
    #[cfg(unix)]
    #[test]
    fn another_version_is_replaced_or_used_as_the_user_says() {
        let machine = Machine::new("other", false);
        machine.zydra(&machine.installed(), "0.0.1");
        let build = machine.build(true);
        let mut prompt = Answers { answers: vec!['a'], ..Answers::default() };
        assert_eq!(find_or_install(&machine.ssh(), &mut prompt, &build).unwrap(), machine.installed().display().to_string());
        assert!(prompt.asked[0].contains("has zydra 0.0.1"), "{}", prompt.asked[0]);
        assert!(prompt.asked[0].contains("a: use its zydra 0.0.1 anyway"), "{}", prompt.asked[0]);
        let mut prompt = Answers { answers: vec!['a'], ..Answers::default() };
        find_or_install(&machine.ssh(), &mut prompt, &machine.build(false)).unwrap();
        assert!(!prompt.asked[0].contains("Enter"), "{}", prompt.asked[0]);
        let mut prompt = Answers { answers: vec!['\r'], ..Answers::default() };
        find_or_install(&machine.ssh(), &mut prompt, &build).unwrap();
        assert_eq!(std::fs::read(machine.installed()).unwrap(), std::fs::read(&build.binary).unwrap(), "replaced by this version");
    }

    /// A build that is not a static Linux one never offers a copy: without
    /// any zydra there it says how to install one, asking nothing.
    #[cfg(unix)]
    #[test]
    fn a_build_that_does_not_fit_only_says_how_to_install() {
        let machine = Machine::new("nofit", false);
        let build = machine.build(false);
        let mut prompt = Answers::default();
        let error = find_or_install(&machine.ssh(), &mut prompt, &build).unwrap_err();
        assert!(error.contains("box has no zydra") && error.contains(INSTALL_HELP), "{error}");
        assert!(prompt.asked.is_empty());
    }

    /// The relay says the desktop there runs another version: the client
    /// asks, then runs the relay again with the answer.
    #[cfg(unix)]
    #[test]
    fn the_desktop_of_another_version_is_asked_about_then_attached() {
        use std::os::unix::fs::PermissionsExt;
        let machine = Machine::new("relay", false);
        // A stand-in relay: refuses without --other-version, then echoes.
        let relay = machine.dir.join("relay");
        std::fs::write(&relay, format!("#!/bin/sh\ncase \"$*\" in *--other-version\\ attach*) head -c 5; printf WELCOME;; *) echo '{RELAY_RUNS}0.0.1' >&2; exit {RELAY_OTHER_VERSION};; esac\n")).unwrap();
        std::fs::set_permissions(&relay, std::fs::Permissions::from_mode(0o755)).unwrap();
        let args = Args { host: "box".into(), ssh_program: Some(machine.dir.join("ssh")), ..Args::default() };
        let remote = Remote { session: "local".into(), zydra: Some(relay.display().to_string()), options: Vec::new() };
        let answers: SharedPrompt = std::sync::Arc::new(std::sync::Mutex::new(Answers { answers: vec!['\r'], ..Answers::default() }));
        let mut transport = OwnTransport::new(&args, &remote, answers).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            match transport.open(b"hello").await.unwrap() {
                Opened::Protocol { mut rx, .. } => {
                    let mut all = Vec::new();
                    while let Some(bytes) = rx.recv().await {
                        all.extend(bytes);
                    }
                    assert_eq!(all, b"helloWELCOME");
                }
                other => panic!("{other:?}"),
            }
        });
        assert_eq!(transport.other, Some(OtherVersion::Attach));
    }
}
