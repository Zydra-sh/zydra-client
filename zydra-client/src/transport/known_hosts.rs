// SPDX-License-Identifier: AGPL-3.0-only
//! Which host keys the client trusts.
//!
//! - For `zydra.sh`, as the logical host or as the `HostName` it maps to,
//!   the keys compiled in below decide alone, on any port: a stale or
//!   planted `known_hosts` line must not beat the pin.
//! - For any other host a key listed in `--known-hosts FILE`, the user's
//!   `~/.ssh/known_hosts` or the client's own `known_hosts` is trusted
//!   (`host` on port 22, `[host]:port` otherwise, hashed entries included).
//!   A host none of them lists is unknown: the user may accept it by typing
//!   `yes`, never without a terminal. Any other key for a listed host is a
//!   mismatch and always refused. The client offers the listed key types
//!   first, as OpenSSH does, so a server that still has the listed key
//!   shows it.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use russh::keys::{Algorithm, HashAlg, PublicKey};

/// The logical host whose keys are compiled in.
pub const PINNED_HOST: &str = "zydra.sh";

/// The front door's host keys: the persistent Ed25519 key it serves today
/// (its `HOST_KEY_FILE`, SHA256:OTxkz8/I50+v2vtqmTRUj60tuWzLTC4aCyOUE82xOQg),
/// then the offline backup key once it exists.
pub const PINS: &[&str] = &["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFCoLYdOoPxFNodZ/YG3zQ2Ki6XfN074D7mOhNcKiiar"];

/// Where users get a client that pins a new key.
pub const DOWNLOAD_URL: &str = "https://zydra.sh/download";

/// What the client knows about a server's host key.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Verdict {
    Trusted,
    /// No file lists a key for the host.
    Unknown,
    /// The host has other keys, of this type or another: the fingerprints
    /// it should have shown.
    Mismatch { expected: Vec<String> },
    /// A `@revoked` line lists this key.
    Revoked,
}

/// The host as the client names it, and where it looks.
#[derive(Clone, Debug)]
pub struct HostKeys {
    /// The name given with `--host`, before any `HostName` mapping.
    pub logical: String,
    /// The name the client connected to (`HostName`, or `logical`).
    pub host_name: String,
    /// `--known-hosts FILE`, the user's `known_hosts`, the client's own, in
    /// that order.
    pub files: Vec<PathBuf>,
    /// Where an accepted key goes: the client's own `known_hosts`.
    pub learn_to: Option<PathBuf>,
}

/// What [`HostKeys::check`] decided after asking the user, if it did.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Decision {
    Accept,
    /// The user typed `yes` for an unknown host; the key was saved.
    Learned,
    Refuse(Refusal),
}

/// Why a host key was refused, as the message the user sees.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Refusal(pub String);

impl HostKeys {
    /// Whether this is the pinned host: `zydra.sh` as the logical name or
    /// as its `HostName`.
    pub fn pinned(&self) -> bool {
        is_pinned(&self.logical) || is_pinned(&self.host_name)
    }

    pub fn verdict(&self, port: u16, key: &PublicKey) -> Verdict {
        if self.pinned() {
            return pin_verdict(key);
        }
        let mut trusted = false;
        let mut expected = Vec::new();
        for entry in self.entries(port) {
            match entry.marker {
                Marker::Revoked if entry.key.key_data() == key.key_data() => return Verdict::Revoked,
                Marker::Revoked | Marker::CertAuthority => {}
                Marker::None if entry.key.key_data() == key.key_data() => trusted = true,
                Marker::None => expected.push(fingerprint(&entry.key)),
            }
        }
        if trusted {
            Verdict::Trusted
        } else if expected.is_empty() {
            Verdict::Unknown
        } else {
            Verdict::Mismatch { expected }
        }
    }

    /// The host key algorithms the client offers, in russh's order but the
    /// types this host's trusted keys have first.
    pub fn algorithms(&self, port: u16) -> Vec<Algorithm> {
        let listed: Vec<Algorithm> = if self.pinned() {
            pins().iter().map(PublicKey::algorithm).collect()
        } else {
            self.entries(port).into_iter().filter(|entry| entry.marker == Marker::None).map(|entry| entry.key.algorithm()).collect()
        };
        let is_listed = |algorithm: &Algorithm| listed.iter().any(|other| same_type(other, algorithm));
        let all = russh::Preferred::DEFAULT.key;
        all.iter().filter(|algorithm| is_listed(algorithm)).chain(all.iter().filter(|algorithm| !is_listed(algorithm))).cloned().collect()
    }

    /// The `known_hosts` lines for this host on `port`, under its logical
    /// name or its `HostName`.
    fn entries(&self, port: u16) -> Vec<Entry> {
        let mut names = vec![host_port(&self.logical, port)];
        if !self.host_name.eq_ignore_ascii_case(&self.logical) {
            names.push(host_port(&self.host_name, port));
        }
        let mut entries = Vec::new();
        for file in &self.files {
            let Ok(text) = fs::read_to_string(file) else { continue };
            entries.extend(text.lines().filter_map(Entry::parse).filter(|entry| names.iter().any(|name| entry.matches(name))));
        }
        entries
    }

    /// The verdict, and for an unknown host the user's answer: `confirm`
    /// shows the question and returns true only for a typed `yes`; `None`
    /// means there is no terminal to ask on.
    pub fn check(&self, port: u16, key: &PublicKey, confirm: Option<&mut dyn FnMut(&str) -> bool>) -> Decision {
        let shown = fingerprint(key);
        let place = if port == 22 { self.logical.clone() } else { format!("{}:{port}", self.logical) };
        match self.verdict(port, key) {
            Verdict::Trusted => Decision::Accept,
            Verdict::Revoked => Decision::Refuse(Refusal(format!("The host key of {place} ({shown}) is marked @revoked in known_hosts."))),
            Verdict::Mismatch { expected } if self.pinned() => Decision::Refuse(Refusal(format!(
                "The server at {place} sent host key {shown}, which is not Zydra's ({}). Someone may be intercepting the connection. \
                 If Zydra has changed its key, install the newest client from {DOWNLOAD_URL} (a package manager install updates with that package manager).",
                expected.join(" or ")
            ))),
            Verdict::Mismatch { expected } => Decision::Refuse(Refusal(format!(
                "The host key of {place} changed: it sent {shown}, known_hosts lists {}. Someone may be intercepting the connection. \
                 Remove the old line from known_hosts if the change is expected.",
                expected.join(" or ")
            ))),
            Verdict::Unknown => {
                let Some(confirm) = confirm else {
                    return Decision::Refuse(Refusal(format!(
                        "The host {place} is unknown (key {shown}) and there is no terminal to ask on. Add it with --known-hosts FILE."
                    )));
                };
                let question = format!(
                    "The host {place} is unknown. Its key is {shown} ({}).\nType yes to trust it and connect: ",
                    key.algorithm()
                );
                if !confirm(&question) {
                    return Decision::Refuse(Refusal(format!("The host {place} was not trusted.")));
                }
                if let Some(path) = &self.learn_to
                    && let Err(error) = learn(path, &self.logical, port, key)
                {
                    crate::session::log(format_args!("could not save the host key to {}: {error}", path.display()));
                }
                Decision::Learned
            }
        }
    }
}

pub fn is_pinned(name: &str) -> bool {
    name.trim_end_matches('.').eq_ignore_ascii_case(PINNED_HOST)
}

fn pins() -> Vec<PublicKey> {
    PINS.iter().map(|pin| PublicKey::from_openssh(pin).expect("compiled-in pin parses")).collect()
}

fn pin_verdict(key: &PublicKey) -> Verdict {
    let pins = pins();
    if pins.iter().any(|pin| pin.key_data() == key.key_data()) {
        Verdict::Trusted
    } else {
        Verdict::Mismatch { expected: pins.iter().map(fingerprint).collect() }
    }
}

/// Whether two algorithms are one key type: an RSA key signs with any of
/// the RSA hashes.
fn same_type(a: &Algorithm, b: &Algorithm) -> bool {
    matches!((a, b), (Algorithm::Rsa { .. }, Algorithm::Rsa { .. })) || a == b
}

pub fn fingerprint(key: &PublicKey) -> String {
    key.fingerprint(HashAlg::Sha256).to_string()
}

/// `host` on port 22, `[host]:port` otherwise, lowercased.
fn host_port(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 { host } else { format!("[{host}]:{port}") }
}

/// Appends `key` for `host` on `port` to `path`, making the directory.
pub fn learn(path: &Path, host: &str, port: u16, key: &PublicKey) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let openssh = key.to_openssh().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
    let mut file = fs::OpenOptions::new().create(true).append(true).open(path)?;
    let ends_in_newline = fs::read(path).map(|bytes| bytes.last().is_none_or(|last| *last == b'\n')).unwrap_or(true);
    let separator = if ends_in_newline { "" } else { "\n" };
    writeln!(file, "{separator}{} {openssh}", host_port(host, port))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Marker {
    None,
    Revoked,
    CertAuthority,
}

/// One `known_hosts` line. Lines that do not parse (other key types,
/// garbage) are skipped, so one bad line never hides the others.
struct Entry {
    marker: Marker,
    hosts: String,
    key: PublicKey,
}

impl Entry {
    fn parse(line: &str) -> Option<Self> {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut fields = line.split_whitespace();
        let mut first = fields.next()?;
        let marker = match first {
            "@revoked" => Marker::Revoked,
            "@cert-authority" => Marker::CertAuthority,
            marker if marker.starts_with('@') => return None,
            _ => Marker::None,
        };
        if marker != Marker::None {
            first = fields.next()?;
        }
        let algorithm = fields.next()?;
        let data = fields.next()?;
        let key = PublicKey::from_openssh(&format!("{algorithm} {data}")).ok()?;
        Some(Self { marker, hosts: first.to_owned(), key })
    }

    /// Whether `name` (`host` or `[host]:port`) matches the host field:
    /// comma-separated patterns with `*`, `?` and `!`, or one hashed name.
    fn matches(&self, name: &str) -> bool {
        let mut matched = false;
        for pattern in self.hosts.split(',') {
            if let Some(hashed) = pattern.strip_prefix("|1|") {
                matched |= hashed_matches(hashed, name);
                continue;
            }
            let pattern = pattern.to_ascii_lowercase();
            match pattern.strip_prefix('!') {
                Some(negated) if crate::config::wildcard(negated, name) => return false,
                Some(_) => {}
                None => matched |= crate::config::wildcard(&pattern, name),
            }
        }
        matched
    }
}

/// `|1|salt|hash`: base64 HMAC-SHA1 of the name keyed with the salt.
fn hashed_matches(hashed: &str, name: &str) -> bool {
    let Some((salt, hash)) = hashed.split_once('|') else { return false };
    let (Some(salt), Some(hash)) = (base64_decode(salt), base64_decode(hash)) else { return false };
    hash.len() == 20 && hmac_sha1(&salt, name.as_bytes()) == hash.as_slice()
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Some(out)
}

/// HMAC-SHA1 (RFC 2104), only for matching hashed `known_hosts` names,
/// which OpenSSH writes with it. The client's own trust decisions compare
/// whole public keys.
fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..20].copy_from_slice(&sha1(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend(block.iter().map(|byte| byte ^ 0x36));
    inner.extend_from_slice(message);
    let mut outer = Vec::with_capacity(84);
    outer.extend(block.iter().map(|byte| byte ^ 0x5c));
    outer.extend_from_slice(&sha1(&inner));
    sha1(&outer)
}

/// SHA-1 (FIPS 180-4).
fn sha1(message: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    let mut padded = message.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&((message.len() as u64) * 8).to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let temp = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 20];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two throwaway Ed25519 keys and an ECDSA key (`ssh-keygen`, unused
    /// anywhere else).
    const OTHER: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAINIMaYe6aIWrja0RFSZAVKHT30kP45gXBmFlwRVp9L0s";
    const SECOND: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJXuHr8oyXP/XdkrvIkCdL1f02ONe3vN5xtaJz09P3bh";
    const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBB0i3eOelq2X5H/xU/x+EkmD0ASexFCzPbu6rpobcy9nuh76aR1aFLmdUDfT98fIocgVgh9nI4uQ2eO3xkn2ljc=";

    fn key(text: &str) -> PublicKey {
        PublicKey::from_openssh(text).unwrap()
    }

    fn temp(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("zydra-known-hosts-{name}-{}", std::process::id()));
        fs::write(&path, contents).unwrap();
        path
    }

    fn hosts(logical: &str, host_name: &str, files: Vec<PathBuf>) -> HostKeys {
        HostKeys { logical: logical.into(), host_name: host_name.into(), files, learn_to: None }
    }

    #[test]
    fn sha1_and_hmac_match_the_published_vectors() {
        let hex = |bytes: &[u8]| bytes.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        assert_eq!(hex(&sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(&sha1(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        // RFC 2202 test cases 1, 2 and 6 (a key longer than a block).
        assert_eq!(hex(&hmac_sha1(&[0x0b; 20], b"Hi There")), "b617318655057264e28bc0b6fb378c8ef146be00");
        assert_eq!(hex(&hmac_sha1(b"Jefe", b"what do ya want for nothing?")), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
        assert_eq!(
            hex(&hmac_sha1(&[0xaa; 80], b"Test Using Larger Than Block-Size Key - Hash Key First")),
            "aa4ae5e15272d00e95705637ce8a3b55ed402112"
        );
    }

    #[test]
    fn the_pin_decides_zydra_sh_on_any_port_and_behind_a_host_name() {
        let pin = key(PINS[0]);
        // known_hosts lists a planted key for every name the client could
        // look up: it changes nothing.
        let planted = temp("planted", &format!("zydra.sh,[zydra.sh]:443,front.example {OTHER}\n"));
        for (logical, host_name) in [("zydra.sh", "zydra.sh"), ("ZYDRA.SH.", "zydra.sh"), ("zydra.sh", "front.example")] {
            let keys = hosts(logical, host_name, vec![planted.clone()]);
            for port in [22, 443, 2222] {
                assert_eq!(keys.verdict(port, &pin), Verdict::Trusted, "{logical} {host_name} {port}");
                let refused = keys.check(port, &key(OTHER), Some(&mut |_: &str| true));
                let Decision::Refuse(Refusal(message)) = refused else { panic!("{refused:?}") };
                assert!(message.contains(&fingerprint(&key(OTHER))), "{message}");
                assert!(message.contains("SHA256:OTxkz8/I50+v2vtqmTRUj60tuWzLTC4aCyOUE82xOQg"), "{message}");
                assert!(message.contains(DOWNLOAD_URL), "{message}");
            }
        }
        // Behind another logical name, a HostName of zydra.sh is the front
        // door too: the pin decides, and known_hosts never asks.
        let keys = hosts("alias", "zydra.sh.", vec![planted.clone()]);
        assert_eq!(keys.verdict(22, &pin), Verdict::Trusted);
        assert!(matches!(keys.check(443, &key(OTHER), Some(&mut |_: &str| true)), Decision::Refuse(_)));
        fs::remove_file(planted).unwrap();
    }

    #[test]
    fn another_host_is_trusted_through_known_hosts_files_with_port_forms() {
        let file = temp("ports", &format!("# comment\nnot a key line\n[fixture.test]:2222 {OTHER}\nplain.test {SECOND}\n"));
        let keys = hosts("fixture.test", "fixture.test", vec![file.clone()]);
        assert_eq!(keys.verdict(2222, &key(OTHER)), Verdict::Trusted);
        // On port 22 the lookup is the bare name, which the file lacks.
        assert_eq!(keys.verdict(22, &key(OTHER)), Verdict::Unknown);
        let plain = hosts("plain.test", "plain.test", vec![file.clone()]);
        assert_eq!(plain.verdict(22, &key(SECOND)), Verdict::Trusted);
        assert_eq!(plain.verdict(2200, &key(SECOND)), Verdict::Unknown);
        // A different Ed25519 key for a listed host is a mismatch, and so is
        // an ECDSA key: the client offers the listed key types first, so a
        // server that still has its Ed25519 key shows it.
        assert_eq!(plain.verdict(22, &key(OTHER)), Verdict::Mismatch { expected: vec![fingerprint(&key(SECOND))] });
        assert_eq!(plain.verdict(22, &key(ECDSA)), Verdict::Mismatch { expected: vec![fingerprint(&key(SECOND))] });
        // The HostName the client connected to also counts.
        let aliased = hosts("myalias", "plain.test", vec![file.clone()]);
        assert_eq!(aliased.verdict(22, &key(SECOND)), Verdict::Trusted);
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn the_listed_key_types_are_offered_first() {
        let ecdsa = Algorithm::Ecdsa { curve: russh::keys::EcdsaCurve::NistP256 };
        let file = temp("offered", &format!("ecdsa.test {ECDSA}\n@revoked ed.test {OTHER}\n"));
        let listed = hosts("ecdsa.test", "ecdsa.test", vec![file.clone()]).algorithms(22);
        assert_eq!(listed[0], ecdsa);
        assert_eq!(listed[1], Algorithm::Ed25519);
        // Everything else keeps russh's order, and each type comes once.
        let default = russh::Preferred::DEFAULT.key.to_vec();
        assert_eq!(listed.len(), default.len());
        assert_eq!(hosts("other.test", "other.test", vec![file.clone()]).algorithms(22), default);
        // A revoked line lists no type to prefer, and the pinned host
        // offers its pins' type first.
        assert_eq!(hosts("ed.test", "ed.test", vec![file.clone()]).algorithms(22), default);
        assert_eq!(hosts("zydra.sh", "zydra.sh", vec![]).algorithms(443)[0], Algorithm::Ed25519);
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_match_in_any_file_wins_over_a_stale_line_and_revoked_wins_over_all() {
        let stale = temp("stale", &format!("host.test {SECOND}\n"));
        let fresh = temp("fresh", &format!("host.test,other.test {OTHER}\n"));
        let keys = hosts("host.test", "host.test", vec![stale.clone(), fresh.clone()]);
        assert_eq!(keys.verdict(22, &key(OTHER)), Verdict::Trusted);
        let revoked = temp("revoked", &format!("@revoked * {OTHER}\n@cert-authority *.test {SECOND}\n"));
        let keys = hosts("host.test", "host.test", vec![fresh.clone(), revoked.clone()]);
        assert_eq!(keys.verdict(22, &key(OTHER)), Verdict::Revoked);
        for path in [stale, fresh, revoked] {
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn hashed_names_and_patterns_match() {
        // `ssh-keygen -H` output for "[127.0.0.1]:2222" (OpenSSH 10), and
        // `ssh-keygen -F '[127.0.0.1]:2222'` finds it.
        let line = format!(
            "|1|r8b2ZqFxpb0MP3NXzNr4Xv9SRJo=|oTBVhFMTaYO+2YqEhCnKOKtEPHw= {OTHER}\n*.wild.test,!no.wild.test {SECOND}\n"
        );
        let file = temp("hashed", &line);
        assert_eq!(hosts("127.0.0.1", "127.0.0.1", vec![file.clone()]).verdict(2222, &key(OTHER)), Verdict::Trusted);
        assert_eq!(hosts("127.0.0.1", "127.0.0.1", vec![file.clone()]).verdict(2223, &key(OTHER)), Verdict::Unknown);
        assert_eq!(hosts("a.wild.test", "a.wild.test", vec![file.clone()]).verdict(22, &key(SECOND)), Verdict::Trusted);
        assert_eq!(hosts("no.wild.test", "no.wild.test", vec![file.clone()]).verdict(22, &key(SECOND)), Verdict::Unknown);
        fs::remove_file(file).unwrap();
    }

    #[test]
    fn an_unknown_host_is_refused_without_a_terminal_and_learned_after_yes() {
        let own = std::env::temp_dir().join(format!("zydra-known-hosts-own-{}", std::process::id()));
        let _ = fs::remove_file(&own);
        let keys = HostKeys {
            logical: "127.0.0.1".into(),
            host_name: "127.0.0.1".into(),
            files: vec![own.clone()],
            learn_to: Some(own.clone()),
        };
        let Decision::Refuse(Refusal(message)) = keys.check(2222, &key(OTHER), None) else { panic!() };
        assert!(message.contains("no terminal"), "{message}");
        assert_eq!(keys.check(2222, &key(OTHER), Some(&mut |_: &str| false)), Decision::Refuse(Refusal("The host 127.0.0.1:2222 was not trusted.".into())));
        assert!(!own.exists());
        let mut asked = String::new();
        let decision = keys.check(2222, &key(OTHER), Some(&mut |question: &str| {
            asked = question.to_owned();
            true
        }));
        assert_eq!(decision, Decision::Learned);
        assert!(asked.contains(&fingerprint(&key(OTHER))), "{asked}");
        // The next connection finds it in the client's own file, with no
        // question.
        assert_eq!(keys.check(2222, &key(OTHER), None), Decision::Accept);
        assert_eq!(keys.check(22, &key(OTHER), None), Decision::Refuse(Refusal(format!(
            "The host 127.0.0.1 is unknown (key {}) and there is no terminal to ask on. Add it with --known-hosts FILE.",
            fingerprint(&key(OTHER))
        ))));
        fs::remove_file(own).unwrap();
    }
}
