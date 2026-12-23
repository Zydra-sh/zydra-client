// SPDX-License-Identifier: AGPL-3.0-only
//! Fetching a remote picture you clicked: from the host its button named,
//! never from this machine or its network.
//!
//! The URL is an agent's, and a redirect is anyone's. Each hop's address is
//! read strictly here, its name resolved once, every private address
//! refused, and curl is held to what was checked (`--resolve`), so a name
//! that answers differently the second time changes nothing. curl follows no
//! redirect itself.

use std::io::Read as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{MIB, ends_within};

/// Redirects followed, at most.
const REDIRECTS: usize = 3;
/// All of a fetch: names, connections, redirects and the download.
const LIMIT: Duration = Duration::from_secs(20);

const NOT_FETCHED: &str = "couldn't fetch it";
const PRIVATE: &str = "not fetched: this address is on this machine or a private network";

/// An `http` or `https` address, read strictly: what this module takes for
/// the host is what curl will.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address {
    https: bool,
    /// Lower case; an IPv6 address without its brackets.
    host: String,
    port: u16,
    /// The path and query.
    rest: String,
}

impl Address {
    /// `None` for anything but `http(s)://HOST[:PORT][/…]`: a name of ASCII
    /// letters, digits, dots and hyphens (inside a label only) or a plain IP
    /// address, no user name, no spaces or controls.
    pub fn parse(src: &str) -> Option<Self> {
        let (scheme, rest) = src.split_once("://")?;
        let https = match scheme.to_ascii_lowercase().as_str() {
            "https" => true,
            "http" => false,
            _ => return None,
        };
        if rest.chars().any(|char| char.is_control() || char.is_whitespace() || char == '\\') {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, rest) = rest.split_at(end);
        let (host, port) = match authority.strip_prefix('[') {
            Some(v6) => {
                let (host, port) = v6.split_once(']')?;
                host.parse::<Ipv6Addr>().ok()?;
                (host, port.strip_prefix(':').or(port.is_empty().then_some(""))?)
            }
            None => authority.split_once(':').unwrap_or((authority, "")),
        };
        let port = if port.is_empty() { if https { 443 } else { 80 } } else { port.bytes().all(|byte| byte.is_ascii_digit()).then(|| port.parse().ok())?? };
        let host = host.to_ascii_lowercase();
        if !authority.starts_with('[') {
            // No label starts or ends with a hyphen (RFC 1123), and curl
            // reads `--resolve -HOST:…` as "forget HOST": it would look the
            // name up again by itself, unchecked.
            let label = |label: &str| !label.is_empty() && !label.starts_with('-') && !label.ends_with('-') && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
            if host.len() > 253 || !host.split('.').all(label) {
                return None;
            }
            // `127.1`, `0x7f000001`, `010.0.0.1`: read one way here and
            // another there. Only the plain form of an address is one.
            let last = host.rsplit('.').next().unwrap_or("");
            if (last.bytes().all(|byte| byte.is_ascii_digit()) || last.starts_with("0x")) && host.parse::<Ipv4Addr>().is_err() {
                return None;
            }
        }
        Some(Self { https, host, port, rest: rest.to_owned() })
    }

    /// The host as a URL writes it, with a port that isn't the scheme's own:
    /// what the Load button names.
    pub fn shown(&self) -> String {
        let host = if self.host.contains(':') { format!("[{}]", self.host) } else { self.host.clone() };
        if self.port == if self.https { 443 } else { 80 } { host } else { format!("{host}:{}", self.port) }
    }

    fn url(&self) -> String {
        format!("{}://{}{}", if self.https { "https" } else { "http" }, self.shown(), self.rest)
    }
}

/// Whether `address` is on the internet: not this machine, its network, a
/// carrier's, or one kept for documents, tests, groups or later.
pub fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => {
            let [a, b, c, _] = v4.octets();
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_documentation()
                || a == 0
                || a >= 224
                || (a == 100 && (64..128).contains(&b))
                || (a == 192 && b == 0 && c == 0)
                || (a == 192 && b == 88 && c == 99)
                || (a == 198 && (18..20).contains(&b)))
        }
        IpAddr::V6(v6) => {
            let part = v6.segments();
            let inner = |high: u16, low: u16| public(IpAddr::V4(Ipv4Addr::from(u32::from(high) << 16 | u32::from(low))));
            match part {
                // An IPv4 address in IPv6 clothes is judged as itself.
                [0, 0, 0, 0, 0, 0xFFFF, high, low] | [0x64, 0xFF9B, 0, 0, 0, 0, high, low] | [0x2002, high, low, ..] => inner(high, low),
                // Global unicast, less Teredo and the other special blocks of
                // 2001::/23 and the documentation ones.
                [first, second, ..] => (0x2000..0x4000).contains(&first) && !(first == 0x2001 && (second < 0x200 || second == 0xDB8)) && first != 0x3FFF,
            }
        }
    }
}

/// How a fetch reaches the network; tests change it.
pub struct Net {
    pub curl: PathBuf,
    pub resolve: fn(&str, u16) -> std::io::Result<Vec<IpAddr>>,
    pub allowed: fn(IpAddr) -> bool,
    pub limit: Duration,
}

impl Default for Net {
    fn default() -> Self {
        Self { curl: "curl".into(), resolve: |host, port| Ok((host, port).to_socket_addrs()?.map(|address| address.ip()).collect()), allowed: public, limit: LIMIT }
    }
}

/// Fetches `src` into `into`: http or https, https alone for redirects, at
/// most `max` bytes.
pub fn fetch(src: &str, into: &Path, max: u64, net: &Net) -> Result<(), String> {
    let result = follow(src, into, max, net);
    if result.is_err() {
        let _ = std::fs::remove_file(into);
    }
    result
}

fn follow(src: &str, into: &Path, max: u64, net: &Net) -> Result<(), String> {
    let deadline = Instant::now() + net.limit;
    let mut address = Address::parse(src).ok_or("not a plain web address")?;
    for hop in 0..=REDIRECTS {
        let addresses = checked(&address, net, deadline)?;
        match get(&address, &addresses, into, max, net, deadline)? {
            None => {
                if std::fs::metadata(into).map_or(0, |meta| meta.len()) > max {
                    return Err(format!("larger than {} MiB", max / MIB));
                }
                return Ok(());
            }
            Some(next) if hop < REDIRECTS => address = Address::parse(&next).filter(|next| next.https).ok_or(NOT_FETCHED)?,
            Some(_) => {}
        }
    }
    Err(NOT_FETCHED.into())
}

/// The addresses of `address`'s host a request may go to.
fn checked(address: &Address, net: &Net, deadline: Instant) -> Result<Vec<IpAddr>, String> {
    let found = match address.host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => {
            // The system's resolver has no time limit: it is left behind.
            let (send, receive) = std::sync::mpsc::channel();
            let (resolve, host, port) = (net.resolve, address.host.clone(), address.port);
            std::thread::spawn(move || {
                let _ = send.send(resolve(&host, port));
            });
            receive.recv_timeout(deadline.saturating_duration_since(Instant::now())).ok().and_then(Result::ok).unwrap_or_default()
        }
    };
    if found.is_empty() {
        return Err(NOT_FETCHED.into());
    }
    let allowed: Vec<IpAddr> = found.into_iter().filter(|ip| (net.allowed)(*ip)).collect();
    if allowed.is_empty() { Err(PRIVATE.into()) } else { Ok(allowed) }
}

/// One request, to `addresses` alone: the redirect it answered with, if it
/// did.
fn get(address: &Address, addresses: &[IpAddr], into: &Path, max: u64, net: &Net, deadline: Instant) -> Result<Option<String>, String> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err(NOT_FETCHED.into());
    }
    let pinned = addresses.iter().map(|ip| if ip.is_ipv6() { format!("[{ip}]") } else { ip.to_string() }).collect::<Vec<_>>().join(",");
    let mut command = Command::new(&net.curl);
    // No config file, no globs (`[1-100000]` is one request), no proxy (it
    // would resolve the name itself).
    command
        .args(["-q", "--silent", "--fail", "--globoff", "--noproxy", "*", "--proto", if address.https { "=https" } else { "=http" }])
        .args(["--max-time", &format!("{:.1}", left.as_secs_f64()), "--max-filesize", &max.to_string()])
        .args(["--resolve", &format!("{}:{}:{pinned}", address.host, address.port), "--write-out", "%{http_code} %{redirect_url}", "--output"])
        .arg(into)
        .arg("--")
        .arg(address.url())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    // A body with no length given can't fill the disk either.
    // rlim_t is i64 on FreeBSD: held at its maximum, never wrapped.
    let most = libc::rlim_t::try_from(max).unwrap_or(libc::rlim_t::MAX).saturating_add(1);
    let most = libc::rlimit { rlim_cur: most, rlim_max: most };
    // SAFETY: setrlimit is async-signal-safe.
    unsafe {
        command.pre_exec(move || if libc::setrlimit(libc::RLIMIT_FSIZE, &most) == 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) });
    }
    let mut child = command.spawn().map_err(|_| "curl not found".to_owned())?;
    let mut said = child.stdout.take().expect("piped");
    // curl keeps its own time; this holds when it doesn't.
    if !ends_within(&mut child, left + Duration::from_secs(1))? || !child.wait().is_ok_and(|status| status.success()) {
        let full = std::fs::metadata(into).is_ok_and(|meta| meta.len() > max);
        return Err(if full { format!("larger than {} MiB", max / MIB) } else { NOT_FETCHED.into() });
    }
    let mut text = String::new();
    let _ = (&mut said).take(64 * 1024).read_to_string(&mut text);
    let (code, next) = text.split_once(' ').unwrap_or((&text, ""));
    match code.as_bytes().first() {
        Some(b'2') => Ok(None),
        Some(b'3') if !next.is_empty() => Ok(Some(next.to_owned())),
        _ => Err(NOT_FETCHED.into()),
    }
}

#[cfg(test)]
mod tests;
