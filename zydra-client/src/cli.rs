// SPDX-License-Identifier: AGPL-3.0-only
//! The command line.
//!
//! `zydra` opens the local desktop, `zydra cloud` the cloud one. Any option
//! that only means something for a Zydra host (`--host`, `--port`,
//! `--fallback-port`, `--identity`, `--known-hosts`, `--ssh-program`)
//! opens the cloud desktop too. A build without the local desktop
//! (`--no-default-features`, Windows) opens the cloud desktop always.
//!
//! `zydra ssh [USER@]HOST` opens the desktop on a machine of the user's own
//! (`transport::own`): `-p`, `-i`, `--known-hosts` and `--ssh-program` go
//! to OpenSSH there and never make it the cloud's; `--host` and
//! `--fallback-port` are the cloud's alone. `zydra relay` is what it runs
//! on that machine.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::telemetry::Switch;

/// `zydra --help`: a line on what zydra is, then sections. [`help`] sets
/// the headings and the commands and options in bold on a terminal.
pub const USAGE: &str = "\
zydra: your desktop in the terminal you already use

Desktops
  zydra [OPTIONS]             your local desktop, in this terminal
  zydra ssh [USER@]HOST [OPTIONS]
                              your desktop on a machine of your own, over your
                              own ssh; HOST runs zydra relay
  zydra cloud [OPTIONS]       your Zydra cloud desktop
  zydra ls                    the local desktops running on this computer
  zydra relay [-s NAME]       what zydra ssh runs on HOST: starts or attaches
                              this computer's desktop, over stdin and stdout

Agents
  zydra agent key             make this computer's key for asking another machine's
                              agent, and print the line to add on that machine
  zydra agent send HOST TEXT  ask HOST's agent; the answer is saved as a note in
                              ~/notes, and its path printed

Account and install
  zydra login [OPTIONS]       add this computer's key to an account made on the web
  zydra update                update an install made by the zydra installer
  zydra telemetry on|off|status
                              the daily usage report: turn it on or off, or see
                              the next one and where those sent are kept
  zydra --version             the version
  zydra --licenses            the licences of the software built into zydra
  zydra --print-config        every setting in effect, as config.toml takes them

Options
  -s, --session NAME          the local desktop called NAME (local); each name
                              is a desktop of its own (on HOST with zydra ssh)
  --host [USER@]HOST          the Zydra host (zydra.sh); opens the cloud desktop
  -p, --port PORT             the SSH port to start on (Port in ~/.ssh/config, else 22)
  --fallback-port PORT        also tried when the first port sends no SSH banner
                              within 2 s (443)
  -i, --identity FILE         sign in with this key alone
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

Settings live in config.toml in zydra's config directory (~/.config/zydra on
Linux); the first run writes it with every setting explained. Its [[source]]
tables keep other desktops connected beside this one; Alt+Shift+D shows the
next.

Once a day zydra checks https://zydra.sh/client/latest.json for a newer
version and says so; update_check = false in config.toml or
ZYDRA_NO_UPDATE_CHECK=1 turns that off. It also sends a small usage report with
no account and no ID; zydra telemetry off, DO_NOT_TRACK=1 or
ZYDRA_NO_TELEMETRY=1 turns that off.
";

/// [`USAGE`] as this build means it: a build without the local desktop
/// (Windows, `--no-default-features`) opens the cloud desktop with plain
/// `zydra` and has no `zydra ls`, `zydra relay` or `-s`.
fn usage() -> String {
    if LOCAL_BUILT {
        return USAGE.to_owned();
    }
    let mut text = String::new();
    let mut dropped = false;
    for line in USAGE.lines() {
        // A dropped entry takes its continuation lines with it.
        if dropped && line.starts_with("    ") {
            continue;
        }
        dropped = line.starts_with("  zydra ls ") || line.starts_with("  zydra relay ") || line.starts_with("  -s, --session ");
        if dropped {
            continue;
        }
        if line.starts_with("  zydra [OPTIONS] ") {
            text.push_str("  zydra [OPTIONS]             your Zydra cloud desktop (this build has no local desktop)\n");
        } else {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

/// [`usage`], its headings and its commands and options in bold when
/// `bold`.
pub fn help(bold: bool) -> String {
    let usage = usage();
    if !bold {
        return usage;
    }
    let mut text = String::new();
    for (index, line) in usage.lines().enumerate() {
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
    /// `zydra window`: the desktop in an OS window of its own (the native
    /// window spike, feature `window`).
    Window(Args),
    Update,
    Version,
    Licenses,
    /// `zydra telemetry on|off|status`.
    Telemetry(Switch),
    /// `zydra --print-config`: the settings in effect, as TOML.
    PrintConfig,
    Help,
    /// `zydra ls`: the local desktops running, with their window counts.
    List,
    /// `--local-server SOCKET`: the local desktop's server process, which
    /// the client starts.
    LocalServer {
        socket: PathBuf,
        /// `--updated`: it takes the place of an older zydra's, and says so.
        updated: bool,
    },
    /// `compat-run PROGRAM ARGS...`: how the local desktop starts a prebuilt
    /// pixel app (terminal-browser, tode) on NixOS (`mux::compat`); what
    /// follows is the program's, untouched.
    CompatRun(Vec<OsString>),
    /// `zydra agentd [-s NAME]`: the desktop's agent host (`agentd`), which
    /// the local desktop starts; its arguments are its own.
    Agentd(Vec<OsString>),
    /// `zydra brain`: the notes as a 3D graph (`zydra_brain`), its
    /// arguments its own.
    Brain(Vec<OsString>),
    /// `zydra agent key` and `zydra agent send HOST TEXT` (ZPKM v2 spec
    /// 7.3, `zydra_agentd::agent_cli`): their words, unparsed.
    Agent(Vec<OsString>),
    /// `zydra relay [-s NAME]`: on the machine `zydra ssh` logged in to,
    /// the local desktop called NAME, started if none runs, over stdin and
    /// stdout (`mux::relay`). `other`: what to do when it runs another
    /// version (`--other-version`); without it the relay asks the client.
    Relay { session: String, other: Option<OtherVersion> },
}

/// `zydra relay --other-version attach|restart`: the client's answer to a
/// desktop of another version than the relay's.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OtherVersion {
    Attach,
    Restart,
}

impl OtherVersion {
    /// The word `--other-version` takes.
    pub fn word(self) -> &'static str {
        match self {
            Self::Attach => "attach",
            Self::Restart => "restart",
        }
    }
}

/// Which desktop `zydra` opens.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Target {
    /// The local desktop of this name (`NAME.sock`).
    Local(String),
    /// The cloud desktop on `Args::host`.
    Cloud,
    /// `zydra ssh`: a desktop on the user's own machine `Args::host`.
    Ssh(Remote),
}

/// `zydra ssh`'s desktop on another machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Remote {
    /// Its name there (`-s`).
    pub session: String,
    /// The zydra there that runs `zydra relay`: its path, once
    /// `transport::own::prepare` found or copied it.
    pub zydra: Option<String>,
    /// The ssh options `prepare` adds: a keepalive where the user's config
    /// sets none.
    pub options: Vec<String>,
}

/// What kind of desktop the client shows, for its wording and what it
/// offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Desk {
    Cloud,
    /// The local desktop on this computer, over its socket.
    Local,
    /// The local desktop of another machine, through `zydra relay` over SSH.
    Own,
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

    pub fn desk(&self) -> Desk {
        match self.target {
            Target::Local(_) => Desk::Local,
            Target::Cloud => Desk::Cloud,
            Target::Ssh(_) => Desk::Own,
        }
    }

    /// `[USER@]HOST`, as ssh takes it.
    pub fn destination(&self) -> String {
        match &self.user {
            Some(user) => format!("{user}@{}", self.host),
            None => self.host.clone(),
        }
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
    if arguments.peek().is_some_and(|first| first == "agent") {
        arguments.next();
        return Ok(Command::Agent(arguments.collect()));
    }
    if arguments.peek().is_some_and(|first| first == "agentd") {
        arguments.next();
        return Ok(Command::Agentd(arguments.collect()));
    }
    if arguments.peek().is_some_and(|first| first == "brain") {
        arguments.next();
        return Ok(Command::Brain(arguments.collect()));
    }
    let mut parser = lexopt::Parser::from_args(arguments);
    let mut args = Args::default();
    let mut subcommand: Option<String> = None;
    // `zydra ssh`'s `[USER@]HOST`.
    let mut destination: Option<String> = None;
    let mut session: Option<String> = None;
    let mut telemetry: Option<Switch> = None;
    let mut other_version: Option<OtherVersion> = None;
    // An option that only a Zydra host takes, and the first one only the
    // cloud's host takes (`zydra ssh` refuses it).
    let mut host_option = false;
    let mut cloud_only: Option<&str> = None;
    let mut options = false;
    // An option `zydra relay` does not take.
    let mut not_relay = false;
    let error = |error: lexopt::Error| error.to_string();
    while let Some(argument) = parser.next().map_err(error)? {
        if !matches!(argument, Value(_)) {
            options = true;
            not_relay |= !matches!(argument, Short('s') | Long("session" | "other-version"));
        }
        match argument {
            Short('V') | Long("version") => return Ok(Command::Version),
            Long("licenses") => return Ok(Command::Licenses),
            Long("print-config") => return Ok(Command::PrintConfig),
            Short('h') | Long("help") => return Ok(Command::Help),
            Short('s') | Long("session") => {
                let name = text(parser.value().map_err(error)?, "-s")?;
                if !valid_session(&name) {
                    return Err(format!("-s: {name:?} is not a desktop name (letters, digits, - _ and ., at most 64)"));
                }
                session = Some(name);
            }
            Long("host") => {
                let (user, host) = user_host(text(parser.value().map_err(error)?, "--host")?, "--host")?;
                args.host = host;
                args.user = user;
                host_option = true;
                cloud_only.get_or_insert("--host");
            }
            Short('p') | Long("port") => {
                args.port = Some(port(parser.value().map_err(error)?, "--port")?);
                host_option = true;
            }
            Long("fallback-port") => {
                args.fallback_port = port(parser.value().map_err(error)?, "--fallback-port")?;
                host_option = true;
                cloud_only.get_or_insert("--fallback-port");
            }
            Short('i') | Long("identity") => {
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
            Long("local-server") => {
                let socket = parser.value().map_err(error)?.into();
                return Ok(Command::LocalServer { socket, updated: matches!(parser.next().map_err(error)?, Some(Long("updated"))) });
            }
            Long("other-version") => {
                other_version = Some(match text(parser.value().map_err(error)?, "--other-version")?.as_str() {
                    "attach" => OtherVersion::Attach,
                    "restart" => OtherVersion::Restart,
                    other => return Err(format!("--other-version: {other:?} is not attach or restart")),
                });
            }
            Value(value) if subcommand.is_none() => {
                let value = text(value, "command")?;
                match value.as_str() {
                    "login" | "update" | "cloud" | "ls" | "ssh" | "relay" | "window" | "telemetry" => subcommand = Some(value),
                    other => return Err(format!("unknown command {other:?}; see zydra --help")),
                }
            }
            Value(value) if subcommand.as_deref() == Some("ssh") && destination.is_none() => destination = Some(text(value, "zydra ssh")?),
            Value(value) if subcommand.as_deref() == Some("telemetry") && telemetry.is_none() => {
                telemetry = Some(match text(value, "zydra telemetry")?.as_str() {
                    "on" => Switch::On,
                    "off" => Switch::Off,
                    "status" => Switch::Status,
                    other => return Err(format!("zydra telemetry: {other:?} is not on, off or status")),
                });
            }
            other => return Err(other.unexpected().to_string()),
        }
    }
    if let Some(identity) = &args.identity
        && !identity.is_file()
    {
        return Err(format!("--identity: {} is not a file", identity.display()));
    }
    if other_version.is_some() && subcommand.as_deref() != Some("relay") {
        return Err("--other-version is zydra relay's".into());
    }
    match subcommand.as_deref() {
        Some("relay") if !LOCAL_BUILT => return Err("zydra relay: this zydra is built without the local desktop".into()),
        Some("relay") if not_relay => return Err("zydra relay takes -s NAME and --other-version alone".into()),
        Some("relay") => return Ok(Command::Relay { session: session.unwrap_or_else(|| DEFAULT_SESSION.into()), other: other_version }),
        Some("ssh") => {
            if let Some(option) = cloud_only {
                return Err(format!("{option} is for the cloud desktop; zydra ssh takes [USER@]HOST and -p"));
            }
            let Some(destination) = destination else { return Err("zydra ssh needs a host: zydra ssh [USER@]HOST".into()) };
            let (user, host) = user_host(destination, "zydra ssh")?;
            args.host = host;
            args.user = user;
            args.target = Target::Ssh(Remote { session: session.unwrap_or_else(|| DEFAULT_SESSION.into()), zydra: None, options: Vec::new() });
            return Ok(Command::Run(args));
        }
        _ => {}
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
        Some("telemetry") if options => return Err("zydra telemetry takes no options".into()),
        Some("telemetry") => Command::Telemetry(telemetry.ok_or("zydra telemetry needs on, off or status")?),
        Some("window") => Command::Window(args),
        _ => Command::Run(args),
    })
}

/// `[USER@]HOST` split, for `--host` and `zydra ssh`.
fn user_host(value: String, what: &str) -> Result<(Option<String>, String), String> {
    let (user, host) = match value.rsplit_once('@') {
        Some((user, host)) => (Some(user.to_owned()).filter(|user| !user.is_empty()), host.to_owned()),
        None => (None, value),
    };
    // A host that starts with `-` would read as an ssh option.
    if host.is_empty() || host.starts_with('-') || host.contains(char::is_whitespace) {
        return Err(format!("{what}: bad host {host:?}"));
    }
    Ok((user, host))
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

    #[test]
    fn print_config_prints_the_settings_and_takes_nothing_else() {
        assert_eq!(run(&["--print-config"]), Ok(Command::PrintConfig));
        assert!(help(false).contains("zydra --print-config"));
    }

    #[test]
    fn telemetry_takes_on_off_or_status_alone() {
        assert_eq!(run(&["telemetry", "on"]), Ok(Command::Telemetry(Switch::On)));
        assert_eq!(run(&["telemetry", "off"]), Ok(Command::Telemetry(Switch::Off)));
        assert_eq!(run(&["telemetry", "status"]), Ok(Command::Telemetry(Switch::Status)));
        for (words, said) in [
            (&["telemetry"][..], "needs on, off or status"),
            (&["telemetry", "maybe"], "not on, off or status"),
            (&["telemetry", "off", "on"], "unexpected"),
            (&["telemetry", "off", "--plain"], "no options"),
        ] {
            assert!(run(words).is_err_and(|error| error.contains(said)), "{words:?}: {:?}", run(words));
        }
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
    fn zydra_agent_passes_its_words_on() {
        assert_eq!(run(&["agent", "send", "home", "--help", "-s"]), Ok(Command::Agent(["send", "home", "--help", "-s"].map(OsString::from).to_vec())));
        assert_eq!(run(&["agent"]), Ok(Command::Agent(Vec::new())));
        assert_eq!(run(&["brain", "--dir", "/tmp/n"]), Ok(Command::Brain(["--dir", "/tmp/n"].map(OsString::from).to_vec())));
        assert!(help(false).contains("\n  zydra agent send HOST TEXT  ask HOST's agent"));
        // Brain is ZPKM's, not announced in the public client (Main, 2026-12-22).
        assert!(!help(false).to_lowercase().contains("brain"));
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
        assert_eq!(help(false), usage());
        let bold = help(true);
        assert!(bold.starts_with("zydra: your desktop"), "the first line stays plain");
        assert!(bold.contains("\x1b[1mDesktops\x1b[22m\n"));
        assert!(bold.contains("  \x1b[1mzydra cloud [OPTIONS]\x1b[22m       your Zydra cloud desktop\n"));
        assert!(bold.contains("  \x1b[1m--tier kitty|iterm|sixel|text\x1b[22m\n"));
        assert!(bold.contains("\n                              within 2 s (443)\n"), "continuations stay plain");
    }

    #[test]
    fn help_offers_the_local_desktop_only_where_the_build_has_it() {
        // Windows builds and `--no-default-features` have no local desktop:
        // plain `zydra` opens the cloud desktop there.
        let text = help(false);
        assert_eq!(text.contains("your local desktop"), LOCAL_BUILT, "{text}");
        assert_eq!(text.contains("zydra ls"), LOCAL_BUILT, "{text}");
        assert_eq!(text.contains("--session NAME"), LOCAL_BUILT, "{text}");
        assert!(text.contains("  zydra cloud [OPTIONS]       your Zydra cloud desktop\n"));
        assert_eq!(text.contains("  zydra relay ["), LOCAL_BUILT, "{text}");
        assert!(text.contains("  zydra ssh [USER@]HOST [OPTIONS]\n"), "zydra ssh reaches another machine from any build");
    }

    #[test]
    fn zydra_ssh_takes_a_destination_and_the_options_ssh_takes() {
        let identity = std::env::temp_dir().join(format!("zydra-cli-ssh-identity-{}", std::process::id()));
        std::fs::write(&identity, "").unwrap();
        let Ok(Command::Run(args)) = run(&["ssh", "me@box.lan", "-p", "2222", "-i", identity.to_str().unwrap(), "-s", "work", "--ssh-program", "/s", "--plain"]) else { panic!() };
        std::fs::remove_file(&identity).unwrap();
        assert_eq!(args.target, Target::Ssh(Remote { session: "work".into(), zydra: None, options: Vec::new() }));
        assert_eq!((args.host.as_str(), args.user.as_deref(), args.port, args.ssh_program.as_deref()), ("box.lan", Some("me"), Some(2222), Some(std::path::Path::new("/s"))));
        assert_eq!((args.desk(), args.destination()), (Desk::Own, "me@box.lan".to_owned()));
        assert!(args.plain);
        let Ok(Command::Run(args)) = run(&["--port=22", "ssh", "box"]) else { panic!() };
        assert_eq!(args.target, Target::Ssh(Remote { session: "local".into(), zydra: None, options: Vec::new() }));
        assert_eq!(args.destination(), "box");
        for (words, needle) in [
            (&["ssh"][..], "needs a host"),
            (&["ssh", "a", "b"], "unexpected"),
            (&["ssh", "box", "--host", "zydra.sh"], "--host is for the cloud desktop"),
            (&["ssh", "box", "--fallback-port", "443"], "--fallback-port is for the cloud desktop"),
            (&["ssh", "me@"], "bad host"),
            (&["ssh", "-oProxyCommand=x"], "-o"),
        ] {
            let error = run(words).unwrap_err();
            assert!(error.contains(needle), "{words:?}: {error}");
        }
    }

    #[test]
    fn zydra_relay_takes_a_name_and_the_answer_to_another_version() {
        if !LOCAL_BUILT {
            assert!(run(&["relay"]).unwrap_err().contains("without the local desktop"));
            return;
        }
        assert_eq!(run(&["relay"]), Ok(Command::Relay { session: "local".into(), other: None }));
        assert_eq!(run(&["relay", "-s", "w", "--other-version", "restart"]), Ok(Command::Relay { session: "w".into(), other: Some(OtherVersion::Restart) }));
        assert_eq!(run(&["relay", "--other-version=attach"]), Ok(Command::Relay { session: "local".into(), other: Some(OtherVersion::Attach) }));
        assert!(run(&["relay", "--plain"]).unwrap_err().contains("alone"));
        assert!(run(&["relay", "--other-version", "maybe"]).unwrap_err().contains("not attach or restart"));
        assert!(run(&["--other-version", "attach"]).unwrap_err().contains("relay's"));
    }
}
