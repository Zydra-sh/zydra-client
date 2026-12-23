// SPDX-License-Identifier: AGPL-3.0-only
//! The client's settings.
//!
//! - [`HostConfig`]: what the `~/.ssh/config` blocks matching the host set,
//!   read the way OpenSSH reads them (first value wins, `Include` followed,
//!   `Match` skipped with a log line).
//! - [`Dirs`]: the client's config directory, holding its own key, its own
//!   `known_hosts` and what it remembers between launches ([`Remembered`]).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// The most nested `Include` files, as OpenSSH allows.
const INCLUDE_DEPTH: usize = 16;

/// What the matching config blocks set for one host. Every field holds the
/// first value found, except `identity_files`, which collects them all in
/// order, as OpenSSH does.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostConfig {
    pub host_name: Option<String>,
    pub port: Option<u16>,
    pub user: Option<String>,
    pub identity_files: Vec<PathBuf>,
    pub identities_only: Option<bool>,
    pub identity_agent: Option<AgentSetting>,
}

/// `IdentityAgent`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AgentSetting {
    /// `none`: no agent.
    None,
    /// `SSH_AUTH_SOCK`: the agent the environment names (on Windows also
    /// Pageant and the OpenSSH pipe).
    Environment,
    /// A socket path (a named pipe on Windows).
    Path(PathBuf),
}

/// What [`HostConfig::load`] needs from the environment.
#[derive(Clone, Debug)]
pub struct Environment {
    pub home: PathBuf,
    pub local_user: String,
}

impl Environment {
    pub fn current() -> Option<Self> {
        let home = directories::BaseDirs::new()?.home_dir().to_path_buf();
        let local_user = std::env::var("USER").or_else(|_| std::env::var("USERNAME")).unwrap_or_default();
        Some(Self { home, local_user })
    }

    pub fn ssh_dir(&self) -> PathBuf {
        self.home.join(".ssh")
    }
}

impl HostConfig {
    /// Reads `~/.ssh/config` for `host`, the name as given before any
    /// `HostName` mapping. A missing file gives the empty config. The log
    /// lines say what was skipped.
    pub fn load(host: &str, env: &Environment) -> (Self, Vec<String>) {
        let mut parser = Parser::new(host, env);
        parser.file(&env.ssh_dir().join("config"), true, 0);
        (parser.finish(), parser.log)
    }

    /// Parses config text as if it were `~/.ssh/config`.
    #[cfg(test)]
    fn parse(text: &str, host: &str, env: &Environment) -> (Self, Vec<String>) {
        let mut parser = Parser::new(host, env);
        parser.text(text, Path::new("config"), true, 0);
        (parser.finish(), parser.log)
    }
}

/// Raw values, expanded at the end, once `HostName` and `User` are known.
#[derive(Default)]
struct Raw {
    host_name: Option<String>,
    port: Option<u16>,
    user: Option<String>,
    identity_files: Vec<String>,
    identities_only: Option<bool>,
    identity_agent: Option<String>,
}

struct Parser<'a> {
    host: String,
    env: &'a Environment,
    raw: Raw,
    log: Vec<String>,
}

impl<'a> Parser<'a> {
    fn new(host: &str, env: &'a Environment) -> Self {
        Self { host: host.to_ascii_lowercase(), env, raw: Raw::default(), log: Vec::new() }
    }

    fn file(&mut self, path: &Path, active: bool, depth: usize) {
        match fs::read_to_string(path) {
            Ok(text) => self.text(&text, path, active, depth),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => self.log.push(format!("ssh config {}: {error}", path.display())),
        }
    }

    /// One file. `active` is whether the lines before its first `Host` or
    /// `Match` apply: true at the top of `~/.ssh/config`, the including
    /// block's state in an included file. A `Host` line in an included file
    /// does not change the including file's state.
    fn text(&mut self, text: &str, path: &Path, mut active: bool, depth: usize) {
        for (number, line) in text.lines().enumerate() {
            let Some((keyword, args)) = split_line(line) else { continue };
            match keyword.as_str() {
                "host" => active = host_matches(&self.host, &args),
                "match" => {
                    active = false;
                    self.log.push(format!(
                        "ssh config {}:{}: skipped a Match block (use --ssh-program ssh for Match)",
                        path.display(),
                        number + 1
                    ));
                }
                "include" if active => {
                    if depth >= INCLUDE_DEPTH {
                        self.log.push(format!("ssh config {}:{}: Include nested too deep", path.display(), number + 1));
                        continue;
                    }
                    for pattern in &args {
                        for included in self.include_paths(pattern) {
                            self.file(&included, active, depth + 1);
                        }
                    }
                }
                _ if active => self.setting(&keyword, &args, path, number + 1),
                _ => {}
            }
        }
    }

    fn setting(&mut self, keyword: &str, args: &[String], path: &Path, line: usize) {
        let Some(value) = args.first() else { return };
        let raw = &mut self.raw;
        match keyword {
            "hostname" => {
                raw.host_name.get_or_insert_with(|| value.clone());
            }
            "port" => {
                if raw.port.is_none() {
                    match value.parse::<u16>() {
                        Ok(port) if port > 0 => raw.port = Some(port),
                        _ => self.log.push(format!("ssh config {}:{line}: bad Port {value:?}", path.display())),
                    }
                }
            }
            "user" => {
                raw.user.get_or_insert_with(|| value.clone());
            }
            "identityfile" => raw.identity_files.push(value.clone()),
            "identitiesonly" => {
                if raw.identities_only.is_none() {
                    raw.identities_only = yes_no(value);
                }
            }
            "identityagent" => {
                raw.identity_agent.get_or_insert_with(|| value.clone());
            }
            _ => {}
        }
    }

    /// `Include` arguments: `~` expanded, relative to `~/.ssh`, with `*`
    /// and `?` in the file name matched against the directory, sorted as
    /// OpenSSH's glob sorts them.
    fn include_paths(&mut self, pattern: &str) -> Vec<PathBuf> {
        let expanded = expand_tilde(pattern, &self.env.home);
        let path = if Path::new(&expanded).is_absolute() { PathBuf::from(expanded) } else { self.env.ssh_dir().join(expanded) };
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return vec![path] };
        if !name.contains(['*', '?']) {
            return vec![path];
        }
        let directory = path.parent().unwrap_or(Path::new("."));
        let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
        let mut found: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_str().is_some_and(|entry| wildcard(name, entry)))
            .map(|entry| entry.path())
            .collect();
        found.sort();
        found
    }

    fn finish(&self) -> HostConfig {
        let raw = &self.raw;
        let host_name = raw.host_name.as_ref().map(|name| name.replace("%h", &self.host).replace("%%", "%"));
        let remote_host = host_name.clone().unwrap_or_else(|| self.host.clone());
        let tokens = Tokens { env: self.env, host: &remote_host, original: &self.host, user: raw.user.as_deref() };
        let identity_agent = raw.identity_agent.as_deref().map(|value| match value {
            "none" => AgentSetting::None,
            "SSH_AUTH_SOCK" => AgentSetting::Environment,
            value => match value.strip_prefix('$') {
                Some(variable) if variable == "SSH_AUTH_SOCK" => AgentSetting::Environment,
                Some(variable) => match std::env::var_os(variable) {
                    Some(path) => AgentSetting::Path(PathBuf::from(path)),
                    None => AgentSetting::None,
                },
                None => AgentSetting::Path(PathBuf::from(tokens.expand(value))),
            },
        });
        HostConfig {
            host_name,
            port: raw.port,
            user: raw.user.clone(),
            identity_files: raw.identity_files.iter().map(|file| PathBuf::from(tokens.expand(file))).collect(),
            identities_only: raw.identities_only,
            identity_agent,
        }
    }
}

/// The `%` tokens of `IdentityFile` and `IdentityAgent`, and `~`.
struct Tokens<'a> {
    env: &'a Environment,
    host: &'a str,
    original: &'a str,
    user: Option<&'a str>,
}

impl Tokens<'_> {
    fn expand(&self, value: &str) -> String {
        let value = expand_tilde(value, &self.env.home);
        let mut out = String::with_capacity(value.len());
        let mut chars = value.chars();
        while let Some(char) = chars.next() {
            if char != '%' {
                out.push(char);
                continue;
            }
            match chars.next() {
                Some('%') => out.push('%'),
                Some('d') => out.push_str(&self.env.home.to_string_lossy()),
                Some('h') => out.push_str(self.host),
                Some('n') => out.push_str(self.original),
                Some('u') => out.push_str(&self.env.local_user),
                Some('r') => out.push_str(self.user.unwrap_or(&self.env.local_user)),
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
                None => out.push('%'),
            }
        }
        out
    }
}

fn expand_tilde(value: &str, home: &Path) -> String {
    match value.strip_prefix("~/") {
        Some(rest) => home.join(rest).to_string_lossy().into_owned(),
        None if value == "~" => home.to_string_lossy().into_owned(),
        None => value.to_owned(),
    }
}

fn yes_no(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

/// A config line as its lowercased keyword and its arguments (`Keyword
/// value`, `Keyword=value`, double quotes grouping words), or `None` for a
/// blank line or a comment.
fn split_line(line: &str) -> Option<(String, Vec<String>)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let end = line.find(|char: char| char.is_whitespace() || char == '=').unwrap_or(line.len());
    let keyword = line[..end].to_ascii_lowercase();
    let mut rest = line[end..].trim_start();
    if let Some(after) = rest.strip_prefix('=') {
        rest = after.trim_start();
    }
    let mut args = Vec::new();
    let mut chars = rest.chars().peekable();
    while chars.peek().is_some() {
        while chars.next_if(|char| char.is_whitespace()).is_some() {}
        let mut arg = String::new();
        let mut quoted = false;
        let mut any = false;
        while let Some(&char) = chars.peek() {
            if char == '"' {
                quoted = !quoted;
                any = true;
                chars.next();
            } else if char.is_whitespace() && !quoted {
                break;
            } else {
                arg.push(char);
                any = true;
                chars.next();
            }
        }
        if any {
            args.push(arg);
        }
    }
    Some((keyword, args))
}

/// `Host` patterns: a negated pattern that matches wins, else any plain one.
fn host_matches(host: &str, patterns: &[String]) -> bool {
    let mut matched = false;
    for pattern in patterns {
        let pattern = pattern.to_ascii_lowercase();
        match pattern.strip_prefix('!') {
            Some(negated) if wildcard(negated, host) => return false,
            Some(_) => {}
            None => matched |= wildcard(&pattern, host),
        }
    }
    matched
}

/// `*` and `?` matching, as OpenSSH's `match_pattern`.
pub(crate) fn wildcard(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|char| *char == '*')
}

/// The client's config directory: its own key, its own `known_hosts` and
/// what it remembers between launches.
#[derive(Clone, Debug)]
pub struct Dirs {
    pub config: PathBuf,
}

/// What worked last time for one logical host.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Remembered {
    /// The port whose banner won the last race that opened a desktop.
    pub port: Option<u16>,
    /// The SHA-256 fingerprint of the key that last opened a desktop.
    pub key: Option<String>,
}

impl Remembered {
    /// What to remember once a desktop opened with `key` (its fingerprint)
    /// through `port`. Either may be unknown (a key file whose public half
    /// is not readable has no fingerprint; `--ssh-program` reports
    /// neither), and then the value remembered before stays.
    pub fn opened(&self, key: Option<String>, port: Option<u16>) -> Self {
        Self { port: port.or(self.port), key: key.or_else(|| self.key.clone()) }
    }
}

impl Dirs {
    /// `~/.config/zydra` on Linux and the BSDs, `~/Library/Application
    /// Support/sh.zydra.zydra` on macOS, `%APPDATA%\zydra\zydra\config` on
    /// Windows.
    pub fn locate() -> Option<Self> {
        let dirs = directories::ProjectDirs::from("sh", "zydra", "zydra")?;
        Some(Self { config: dirs.config_dir().to_path_buf() })
    }

    /// The client's own key (`zydra login` and the demo make it).
    pub fn own_key(&self) -> PathBuf {
        self.config.join("id_ed25519")
    }

    /// Host keys the user accepted at the prompt.
    pub fn known_hosts(&self) -> PathBuf {
        self.config.join("known_hosts")
    }

    fn remembered_path(&self) -> PathBuf {
        self.config.join("remembered")
    }

    pub fn remembered(&self, host: &str) -> Remembered {
        let text = fs::read_to_string(self.remembered_path()).unwrap_or_default();
        text.lines().find_map(|line| parse_remembered(line).filter(|(name, _)| name == host).map(|(_, remembered)| remembered)).unwrap_or_default()
    }

    /// Replaces what is remembered for `host`, keeping the other hosts.
    pub fn remember(&self, host: &str, remembered: &Remembered) -> io::Result<()> {
        let text = fs::read_to_string(self.remembered_path()).unwrap_or_default();
        let mut out = String::new();
        for line in text.lines() {
            if parse_remembered(line).is_some_and(|(name, _)| name != host) {
                out.push_str(line);
                out.push('\n');
            }
        }
        out.push_str(&format!(
            "{host} port={} key={}\n",
            remembered.port.map(|port| port.to_string()).unwrap_or_default(),
            remembered.key.as_deref().unwrap_or_default()
        ));
        self.write_private(&self.remembered_path(), out.as_bytes())
    }

    /// Writes `path` in the config directory through a temporary file, the
    /// directory made private (mode 0700 on Unix) if it is new.
    pub fn write_private(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        create_private_dir(&self.config)?;
        let temporary = path.with_extension("tmp");
        let mut file = private_file(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    }

    /// Writes `path` whole if nothing is there yet: false when something
    /// was (another process wrote it first; its file stays). The file
    /// appears complete or not at all (a hard link from a temporary file).
    pub fn create_private(&self, path: &Path, bytes: &[u8]) -> io::Result<bool> {
        create_private_dir(&self.config)?;
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_nanos());
        let temporary = path.with_extension(format!("{}-{unique}.new", std::process::id()));
        let written = private_file(&temporary).and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        });
        let linked = written.and_then(|()| match fs::hard_link(&temporary, path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
            // A file system without hard links: a rename, unless the file
            // appeared meanwhile.
            Err(_) if path.exists() => Ok(false),
            Err(_) => fs::rename(&temporary, path).map(|()| true),
        });
        let _ = fs::remove_file(&temporary);
        linked
    }
}

/// `host port=P key=F`; a host name holds no space.
fn parse_remembered(line: &str) -> Option<(String, Remembered)> {
    let mut words = line.split_whitespace();
    let host = words.next()?.to_owned();
    let mut remembered = Remembered::default();
    for word in words {
        if let Some(port) = word.strip_prefix("port=") {
            remembered.port = port.parse().ok();
        } else if let Some(key) = word.strip_prefix("key=") {
            remembered.key = Some(key.to_owned()).filter(|key| !key.is_empty());
        }
    }
    Some((host, remembered))
}

pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

pub(crate) fn private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &Path) -> Environment {
        Environment { home: home.to_path_buf(), local_user: "local".into() }
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zydra-config-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".ssh")).unwrap();
        dir
    }

    #[test]
    fn first_value_wins_across_matching_blocks_and_identity_files_add_up() {
        let home = PathBuf::from("/home/u");
        let text = "\
# global lines apply to every host
IdentityFile ~/.ssh/global_key
Host other.example
  Port 2222
  User nobody
Host zydra.sh z
  HostName front.example
  Port=443
  IdentityFile \"~/.ssh/with space\"
  IdentitiesOnly yes
Host *
  Port 22
  User fallback
  HostName never.example
  IdentityFile %d/.ssh/id_%r_%h
  IdentitiesOnly no
";
        let (config, log) = HostConfig::parse(text, "zydra.sh", &env(&home));
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(config.host_name.as_deref(), Some("front.example"));
        assert_eq!(config.port, Some(443));
        assert_eq!(config.user.as_deref(), Some("fallback"));
        assert_eq!(config.identities_only, Some(true));
        assert_eq!(
            config.identity_files,
            [
                PathBuf::from("/home/u/.ssh/global_key"),
                PathBuf::from("/home/u/.ssh/with space"),
                PathBuf::from("/home/u/.ssh/id_fallback_front.example"),
            ]
        );
    }

    #[test]
    fn patterns_match_with_wildcards_and_negation() {
        let home = PathBuf::from("/h");
        let text = "Host *.sh !bad.sh\n Port 1\nHost z?dra.*\n Port 2\nHost *\n Port 3\n";
        assert_eq!(HostConfig::parse(text, "zydra.sh", &env(&home)).0.port, Some(1));
        assert_eq!(HostConfig::parse(text, "ZYDRA.SH", &env(&home)).0.port, Some(1));
        assert_eq!(HostConfig::parse(text, "bad.sh", &env(&home)).0.port, Some(3));
        assert_eq!(HostConfig::parse(text, "zydra.page", &env(&home)).0.port, Some(2));
        assert_eq!(HostConfig::parse(text, "example.org", &env(&home)).0.port, Some(3));
    }

    #[test]
    fn match_blocks_are_skipped_with_a_log_line() {
        let home = PathBuf::from("/h");
        let text = "Match host zydra.sh\n Port 9\nHost zydra.sh\n Port 10\n";
        let (config, log) = HostConfig::parse(text, "zydra.sh", &env(&home));
        assert_eq!(config.port, Some(10));
        assert_eq!(log.len(), 1);
        assert!(log[0].contains("Match"), "{log:?}");
    }

    #[test]
    fn identity_agent_none_environment_and_path() {
        let home = PathBuf::from("/h");
        let agent = |text: &str| HostConfig::parse(text, "zydra.sh", &env(&home)).0.identity_agent;
        assert_eq!(agent("IdentityAgent none\n"), Some(AgentSetting::None));
        assert_eq!(agent("IdentityAgent SSH_AUTH_SOCK\n"), Some(AgentSetting::Environment));
        assert_eq!(agent("IdentityAgent $SSH_AUTH_SOCK\n"), Some(AgentSetting::Environment));
        assert_eq!(
            agent("Host *\n IdentityAgent \"~/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock\"\n"),
            Some(AgentSetting::Path(PathBuf::from("/h/Library/Group Containers/2BUA8C4S2C.com.1password/t/agent.sock")))
        );
        // First value wins: a host block before `Host *` turns the agent off.
        assert_eq!(agent("Host zydra.sh\n IdentityAgent none\nHost *\n IdentityAgent ~/a.sock\n"), Some(AgentSetting::None));
        assert_eq!(agent("Port 22\n"), None);
    }

    #[test]
    fn include_follows_files_relative_to_ssh_dir_with_globs_in_their_block() {
        let home = temp("include");
        let ssh = home.join(".ssh");
        fs::create_dir_all(ssh.join("conf.d")).unwrap();
        fs::write(ssh.join("conf.d/10-zydra"), "Host zydra.sh\n User included\n Include ~/.ssh/deeper\n").unwrap();
        fs::write(ssh.join("conf.d/20-other"), "Port 2022\n").unwrap();
        fs::write(ssh.join("deeper"), "IdentityAgent none\n").unwrap();
        fs::write(ssh.join("not-included"), "User wrong\n").unwrap();
        fs::write(
            ssh.join("config"),
            "Host elsewhere\n Include not-included\nHost *\n Include conf.d/*\n User later\n",
        )
        .unwrap();
        let (config, log) = HostConfig::load("zydra.sh", &env(&home));
        assert!(log.is_empty(), "{log:?}");
        assert_eq!(config.user.as_deref(), Some("included"));
        // 20-other's lines come before any Host line in that file, so the
        // including block (Host *) applies them; 10-zydra's Host line does
        // not end it for 20-other.
        assert_eq!(config.port, Some(2022));
        assert_eq!(config.identity_agent, Some(AgentSetting::None));
        let (other, _) = HostConfig::load("example.org", &env(&home));
        assert_eq!(other.user.as_deref(), Some("later"));
        assert_eq!(other.identity_agent, None);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn an_include_loop_stops_at_the_depth_limit() {
        let home = temp("loop");
        fs::write(home.join(".ssh/config"), "Include config\nPort 7\n").unwrap();
        let (config, log) = HostConfig::load("zydra.sh", &env(&home));
        assert_eq!(config.port, Some(7));
        assert!(log.iter().any(|line| line.contains("too deep")), "{log:?}");
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn remembered_values_are_per_host_and_replace_older_ones() {
        let home = temp("remember");
        let dirs = Dirs { config: home.join("zydra") };
        assert_eq!(dirs.remembered("zydra.sh"), Remembered::default());
        dirs.remember("zydra.sh", &Remembered { port: Some(443), key: Some("SHA256:abc".into()) }).unwrap();
        dirs.remember("127.0.0.1", &Remembered { port: Some(2222), key: None }).unwrap();
        dirs.remember("zydra.sh", &Remembered { port: Some(22), key: Some("SHA256:def".into()) }).unwrap();
        assert_eq!(dirs.remembered("zydra.sh"), Remembered { port: Some(22), key: Some("SHA256:def".into()) });
        assert_eq!(dirs.remembered("127.0.0.1"), Remembered { port: Some(2222), key: None });
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&dirs.config).unwrap().permissions().mode() & 0o777, 0o700);
            assert_eq!(fs::metadata(dirs.config.join("remembered")).unwrap().permissions().mode() & 0o777, 0o600);
        }
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn the_winning_port_is_remembered_even_for_a_key_without_a_fingerprint() {
        let before = Remembered { port: Some(22), key: Some("SHA256:old".into()) };
        assert_eq!(before.opened(Some("SHA256:new".into()), Some(443)), Remembered { port: Some(443), key: Some("SHA256:new".into()) });
        // An encrypted key without its .pub file has no fingerprint: the
        // port is kept anyway, and so is the key remembered before.
        assert_eq!(before.opened(None, Some(443)), Remembered { port: Some(443), key: Some("SHA256:old".into()) });
        assert_eq!(Remembered::default().opened(None, Some(443)), Remembered { port: Some(443), key: None });
        // `--ssh-program` reports neither: nothing changes.
        assert_eq!(before.opened(None, None), before);
    }
}
