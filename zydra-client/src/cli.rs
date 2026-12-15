// SPDX-License-Identifier: AGPL-3.0-only
//! The command line.
//!
//! `zydra` opens the local desktop, `zydra cloud` the cloud one. Any option
//! that only means something for a Zydra host (`--host`, `--port`,
//! `--fallback-port`, `--identity`, `--known-hosts`, `--ssh-program`)
//! opens the cloud desktop too. A build without the local desktop
//! (`--no-default-features`, Windows) opens the cloud desktop always.

use std::ffi::OsString;
use std::path::PathBuf;

/// `zydra --help`: a line on what zydra is, then sections. [`help`] sets
/// the headings and the commands and options in bold on a terminal.
pub const USAGE: &str = "\
zydra: your desktop in the terminal you already use

Desktops
  zydra [OPTIONS]             your local desktop, in this terminal
  zydra cloud [OPTIONS]       your Zydra cloud desktop
  zydra ls                    the local desktops running on this computer

Account and install
  zydra login [OPTIONS]       add this computer's key to an account made on the web
  zydra update                update an install made by the zydra installer
  zydra --version             the version
  zydra --licenses            the licences of the software built into zydra

Options
  -s, --session NAME          the local desktop called NAME (local); each name
                              is a desktop of its own
  --host [USER@]HOST          the Zydra host (zydra.sh); opens the cloud desktop
  --port PORT                 the SSH port to start on (Port in ~/.ssh/config, else 22)
  --fallback-port PORT        also tried when the first port sends no SSH banner
                              within 2 s (443)
  --identity FILE             sign in with this key alone
  --known-hosts FILE          trust the host keys FILE lists (never for zydra.sh,
                              whose keys are built in)
  --ssh-program PATH          speak through this OpenSSH client instead of the
                              built-in one (FIDO keys, certificates, ProxyJump, Match)
  --tier kitty|iterm|sixel|text
                              draw with this tier instead of the terminal's best
  --plain                     the focused pane alone, as plain text
  --log FILE                  write a log to FILE
  --dump                      print the Welcome and a scene summary, then exit
  -h, --help                  this text
  -V, --version               the version

Once a day zydra checks https://zydra.sh/client/latest.json for a newer
version and says so; ZYDRA_NO_UPDATE_CHECK=1 turns that off.
";

/// [`USAGE`], its headings and its commands and options in bold when
/// `bold`.
pub fn help(bold: bool) -> String {
    if !bold {
        return USAGE.to_owned();
    }
    let mut text = String::new();
    for (index, line) in USAGE.lines().enumerate() {
        let styled = match line.strip_prefix("  ") {
            // A heading.
            None if index > 0 && !line.is_empty() => format!("\x1b[1m{line}\x1b[22m"),
            // A command or an option, its words up to the description.
            Some(entry) if !entry.starts_with(' ') => {
                let end = entry.find("   ").unwrap_or(entry.len());
                format!("  \x1b[1m{}\x1b[22m{}", &entry[..end], &entry[end..])
            }
            _ => line.to_owned(),
        };
        text.push_str(&styled);
        text.push('\n');
    }
    text
}

pub const DEFAULT_HOST: &str = "zydra.sh";
pub const DEFAULT_FALLBACK_PORT: u16 = 443;
/// The local desktop `zydra` opens without `-s`.
pub const DEFAULT_SESSION: &str = "local";
/// Whether this build has the local desktop.
pub const LOCAL_BUILT: bool = cfg!(all(unix, feature = "local"));

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Run(Args),
    Login(Args),
    Update,
    Version,
    Licenses,
    Help,
    /// `zydra ls`: the local desktops running, with their window counts.
    List,
    /// `--local-server SOCKET`: the local desktop's server process, which
    /// the client starts.
    LocalServer(PathBuf),
    /// `compat-run PROGRAM ARGS...`: how the local desktop starts a prebuilt
    /// pixel app (terminal-browser, tode) on NixOS (`mux::compat`); what
    /// follows is the program's, untouched.
    CompatRun(Vec<OsString>),
}

/// Which desktop `zydra` opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    /// The local desktop of this name (`NAME.sock`).
    Local(String),
    /// The cloud desktop on `Args::host`.
    Cloud,
}

/// How the client draws.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Tier {
    Kitty,
    Iterm,
    Sixel,
    Text,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Args {
    pub target: Target,
    /// The logical host: the name given, before any `HostName` mapping.
    pub host: String,
    /// The user part of `--host USER@HOST`.
    pub user: Option<String>,
    pub port: Option<u16>,
    pub fallback_port: u16,
    pub identity: Option<PathBuf>,
    pub known_hosts: Option<PathBuf>,
    pub ssh_program: Option<PathBuf>,
    pub tier: Option<Tier>,
    pub plain: bool,
    pub log: Option<PathBuf>,
    pub dump: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            target: if LOCAL_BUILT { Target::Local(DEFAULT_SESSION.into()) } else { Target::Cloud },
            host: DEFAULT_HOST.into(),
            user: None,
            port: None,
            fallback_port: DEFAULT_FALLBACK_PORT,
            identity: None,
            known_hosts: None,
            ssh_program: None,
            tier: None,
            plain: false,
            log: None,
            dump: false,
        }
    }
}

impl Args {
    /// The same drawing options for the default local desktop.
    pub fn local(&self) -> Self {
        Self { target: Target::Local(DEFAULT_SESSION.into()), ..self.clone() }
    }

    pub fn is_local(&self) -> bool {
        matches!(self.target, Target::Local(_))
    }
}

/// A local desktop's name: 1 to 64 letters, digits, `-`, `_` or `.`, not
/// starting with a dot, so `NAME.sock` stays a plain file in the socket
/// directory.
pub fn valid_session(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('.')
        && name.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// Parses the arguments after the program name.
pub fn parse(arguments: impl IntoIterator<Item = OsString>) -> Result<Command, String> {
    use lexopt::prelude::*;
    let mut arguments = arguments.into_iter().peekable();
    if arguments.peek().is_some_and(|first| first == "compat-run") {
        arguments.next();
        return Ok(Command::CompatRun(arguments.collect()));
    }
    let mut parser = lexopt::Parser::from_args(arguments);
    let mut args = Args::default();
    let mut subcommand: Option<String> = None;
    let mut session: Option<String> = None;
    // An option that only a Zydra host takes.
    let mut host_option = false;
    let mut options = false;
    let error = |error: lexopt::Error| error.to_string();
    while let Some(argument) = parser.next().map_err(error)? {
        if !matches!(argument, Value(_)) {
            options = true;
        }
        match argument {
            Short('V') | Long("version") => return Ok(Command::Version),
            Long("licenses") => return Ok(Command::Licenses),
            Short('h') | Long("help") => return Ok(Command::Help),
            Short('s') | Long("session") => {
                let name = text(parser.value().map_err(error)?, "-s")?;
                if !valid_session(&name) {
                    return Err(format!("-s: {name:?} is not a desktop name (letters, digits, - _ and ., at most 64)"));
                }
                session = Some(name);
            }
            Long("host") => {
                let value = text(parser.value().map_err(error)?, "--host")?;
                let (user, host) = match value.rsplit_once('@') {
                    Some((user, host)) => (Some(user.to_owned()).filter(|user| !user.is_empty()), host.to_owned()),
                    None => (None, value),
                };
                if host.is_empty() || host.contains(char::is_whitespace) {
                    return Err(format!("--host: bad host {host:?}"));
                }
                args.host = host;
                args.user = user;
                host_option = true;
            }
            Long("port") => {
                args.port = Some(port(parser.value().map_err(error)?, "--port")?);
                host_option = true;
            }
            Long("fallback-port") => {
                args.fallback_port = port(parser.value().map_err(error)?, "--fallback-port")?;
                host_option = true;
            }
            Long("identity") => {
                args.identity = Some(parser.value().map_err(error)?.into());
                host_option = true;
            }
            Long("known-hosts") => {
                args.known_hosts = Some(parser.value().map_err(error)?.into());
                host_option = true;
            }
            Long("ssh-program") => {
                args.ssh_program = Some(parser.value().map_err(error)?.into());
                host_option = true;
            }
            Long("tier") => {
                args.tier = Some(match text(parser.value().map_err(error)?, "--tier")?.as_str() {
                    "kitty" => Tier::Kitty,
                    "iterm" => Tier::Iterm,
                    "sixel" => Tier::Sixel,
                    "text" => Tier::Text,
                    other => return Err(format!("--tier: {other:?} is not kitty, iterm, sixel or text")),
                });
            }
            Long("plain") => args.plain = true,
            Long("log") => args.log = Some(parser.value().map_err(error)?.into()),
            Long("dump") => args.dump = true,
            Long("local-server") => return Ok(Command::LocalServer(parser.value().map_err(error)?.into())),
            Value(value) if subcommand.is_none() => {
                let value = text(value, "command")?;
                match value.as_str() {
                    "login" | "update" | "cloud" | "ls" => subcommand = Some(value),
                    other => return Err(format!("unknown command {other:?}; see zydra --help")),
                }
            }
            other => return Err(other.unexpected().to_string()),
        }
    }
    if let Some(identity) = &args.identity
        && !identity.is_file()
    {
        return Err(format!("--identity: {} is not a file", identity.display()));
    }
    let cloud = host_option || matches!(subcommand.as_deref(), Some("cloud" | "login"));
    match &session {
        Some(_) if !LOCAL_BUILT => return Err("-s: this zydra is built without the local desktop".into()),
        Some(_) if cloud => return Err("-s names a local desktop; the cloud desktop has no names".into()),
        _ => {}
    }
    if cloud {
        args.target = Target::Cloud;
    } else if let Some(name) = session {
        args.target = Target::Local(name);
    }
    Ok(match subcommand.as_deref() {
        Some("login") => Command::Login(args),
        Some("update") if !options => Command::Update,
        Some("update") => return Err("zydra update takes no options".into()),
        Some("ls") if !options => Command::List,
        Some("ls") => return Err("zydra ls takes no options".into()),
        _ => Command::Run(args),
    })
}

fn text(value: OsString, what: &str) -> Result<String, String> {
    value.into_string().map_err(|value| format!("{what}: {value:?} is not UTF-8"))
}

fn port(value: OsString, what: &str) -> Result<u16, String> {
    let value = text(value, what)?;
    match value.parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(format!("{what}: {value:?} is not a port")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(words: &[&str]) -> Result<Command, String> {
        parse(words.iter().map(OsString::from))
    }

    fn target(words: &[&str]) -> Target {
        match run(words) {
            Ok(Command::Run(args)) => args.target,
            other => panic!("{words:?}: {other:?}"),
        }
    }

    #[test]
    fn no_arguments_open_the_local_desktop_and_cloud_opens_zydra_sh_on_22_with_443_behind_it() {
        assert_eq!(run(&[]), Ok(Command::Run(Args::default())));
        let expected = if LOCAL_BUILT { Target::Local("local".into()) } else { Target::Cloud };
        assert_eq!(target(&[]), expected);
        assert_eq!(target(&["--plain", "--tier", "text"]), expected);
        let Ok(Command::Run(args)) = run(&["cloud"]) else { panic!() };
        assert_eq!((args.target, args.host.as_str(), args.port, args.fallback_port), (Target::Cloud, "zydra.sh", None, 443));
    }

    #[test]
    fn every_host_option_opens_the_cloud_desktop() {
        for words in [&["--host", "example.com"][..], &["--port", "2222"], &["--fallback-port", "443"], &["--known-hosts", "/kh"], &["--ssh-program", "ssh"], &["cloud", "--plain"]] {
            assert_eq!(target(words), Target::Cloud, "{words:?}");
        }
        let Ok(Command::Login(args)) = run(&["login"]) else { panic!() };
        assert_eq!(args.target, Target::Cloud);
    }

    #[test]
    fn a_session_name_picks_its_local_desktop() {
        if !LOCAL_BUILT {
            assert!(run(&["-s", "work"]).unwrap_err().contains("without the local desktop"));
            return;
        }
        assert_eq!(target(&["-s", "work"]), Target::Local("work".into()));
        assert_eq!(target(&["--session=a.b-c_9", "--plain"]), Target::Local("a.b-c_9".into()));
        for bad in ["", ".hidden", "a/b", "../x", "a b", &"x".repeat(65)] {
            assert!(run(&["-s", bad]).unwrap_err().contains("not a desktop name"), "{bad:?}");
        }
        assert!(run(&["-s", "work", "--host", "zydra.sh"]).unwrap_err().contains("no names"));
        assert!(run(&["cloud", "-s", "work"]).unwrap_err().contains("no names"));
    }

    #[test]
    fn every_option_lands_in_its_field() {
        let identity = std::env::temp_dir().join(format!("zydra-cli-identity-{}", std::process::id()));
        std::fs::write(&identity, "").unwrap();
        let identity_arg = identity.to_str().unwrap();
        let parsed = run(&[
            "--host", "pass-abc@127.0.0.1", "--port", "2222", "--fallback-port=2223", "--identity", identity_arg,
            "--known-hosts", "/kh", "--ssh-program", "/usr/bin/ssh", "--tier", "sixel", "--plain", "--log", "/l", "--dump",
        ]);
        assert_eq!(
            parsed,
            Ok(Command::Run(Args {
                target: Target::Cloud,
                host: "127.0.0.1".into(),
                user: Some("pass-abc".into()),
                port: Some(2222),
                fallback_port: 2223,
                identity: Some(identity.clone()),
                known_hosts: Some("/kh".into()),
                ssh_program: Some("/usr/bin/ssh".into()),
                tier: Some(Tier::Sixel),
                plain: true,
                log: Some("/l".into()),
                dump: true,
            }))
        );
        std::fs::remove_file(identity).unwrap();
    }

    #[test]
    fn subcommands_and_version() {
        let Ok(Command::Login(args)) = run(&["login", "--host", "zydra.sh"]) else { panic!() };
        assert_eq!(args.host, "zydra.sh");
        assert_eq!(run(&["update"]), Ok(Command::Update));
        assert_eq!(run(&["ls"]), Ok(Command::List));
        assert_eq!(run(&["--version"]), Ok(Command::Version));
        assert_eq!(run(&["login", "-V"]), Ok(Command::Version));
        assert_eq!(run(&["-h"]), Ok(Command::Help));
    }

    #[test]
    fn compat_run_passes_every_later_word_to_the_program() {
        let words = ["terminal-browser", "--split", "right", "-h", "--version"];
        let expected = Command::CompatRun(words.iter().map(OsString::from).collect());
        assert_eq!(run(&["compat-run", "terminal-browser", "--split", "right", "-h", "--version"]), Ok(expected));
        // Only as the first word.
        assert!(run(&["ls", "compat-run"]).is_err());
    }

    #[test]
    fn bad_arguments_are_refused_with_a_reason() {
        for (words, needle) in [
            (&["--port", "0"][..], "not a port"),
            (&["--port", "65536"], "not a port"),
            (&["--fallback-port", "x"], "not a port"),
            (&["--tier", "png"], "not kitty"),
            (&["--host", "user@"], "bad host"),
            (&["--identity", "/nonexistent/zydra-key"], "not a file"),
            (&["shell"], "unknown command"),
            (&["login", "update"], "unexpected"),
            (&["update", "--plain"], "no options"),
            (&["ls", "--plain"], "no options"),
            (&["--local"], "--local"),
            (&["--bogus"], "--bogus"),
        ] {
            let error = run(words).unwrap_err();
            assert!(error.contains(needle), "{words:?}: {error}");
        }
    }

    #[test]
    fn help_sets_headings_commands_and_options_in_bold_on_a_terminal() {
        assert_eq!(help(false), USAGE);
        let bold = help(true);
        assert!(bold.starts_with("zydra: your desktop"), "the first line stays plain");
        assert!(bold.contains("\x1b[1mDesktops\x1b[22m\n"));
        assert!(bold.contains("  \x1b[1mzydra cloud [OPTIONS]\x1b[22m       your Zydra cloud desktop\n"));
        assert!(bold.contains("  \x1b[1m--tier kitty|iterm|sixel|text\x1b[22m\n"));
        assert!(bold.contains("\n                              is a desktop of its own\n"), "continuations stay plain");
    }
}
