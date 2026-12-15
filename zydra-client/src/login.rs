// SPDX-License-Identifier: AGPL-3.0-only
//! Sign-in and first run: who gets in.
//!
//! When no key opens a desktop (none to offer, or every one refused), the
//! app asks: start a demo, sign in with an account made on the web, or
//! quit. Both ways in sign with the client's own key alone, on a terminal
//! session the user asked for:
//! - The demo: the front door mints a demo only for a signed new key, so
//!   the client makes its own key first ([`own_key`]) and opens a terminal
//!   session with it, where the host starts the demo. The user's other keys
//!   stay unbound; the next launch reaches the demo through key order step
//!   3 (the own key).
//! - `zydra login` (also `l` at the prompt): the client makes its own key,
//!   opens the web app ([`sign_in_page`]) in the browser, where the user
//!   signs in, opens Account, picks "Add an SSH key" and pastes the
//!   `key-<code>` it shows into the client ([`key_code`]). The client then
//!   opens a terminal session as `key-<code>@host` with its own key alone;
//!   the host asks there whether to add the key, and the user presses `y`.
//!   The own key becomes the remembered key (key order step 2).
//!
//! The own key lives in the client's config directory (`Dirs::own_key`),
//! written owner-only: mode 0600 in a 0700 directory on Unix; on Windows
//! the directory is under the user's profile (`%APPDATA%`), whose ACL
//! admits the user alone.

use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use russh::keys::ssh_key::LineEnding;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::{HashAlg, PrivateKey};

use crate::config::Dirs;
use crate::transport::keys::KeyFile;

/// How long a demo lasts, as the prompt says it.
pub const DEMO_MINUTES: u32 = 15;

/// The client's own key, as [`own_key`] found or made it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OwnKey {
    pub path: PathBuf,
    /// `SHA256:...`, `None` when an existing file's public half cannot be
    /// read (a key the user replaced with an encrypted one).
    pub fingerprint: Option<String>,
    /// Made by this call.
    pub made: bool,
}

/// The client's own Ed25519 key in `dirs`, made when there is none: a seed
/// from the operating system, the private key in OpenSSH's format (mode
/// 0600) and its public half beside it as `id_ed25519.pub`.
pub fn own_key(dirs: &Dirs) -> io::Result<OwnKey> {
    let path = dirs.own_key();
    if let Some(existing) = KeyFile::read(&path) {
        let fingerprint = existing.public.map(|public| public.fingerprint(HashAlg::Sha256).to_string());
        return Ok(OwnKey { path, fingerprint, made: false });
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|error| io::Error::other(format!("no random seed from the system: {error}")))?;
    let mut key = PrivateKey::from(Ed25519Keypair::from_seed(&seed));
    seed = [0; 32];
    std::hint::black_box(&seed);
    key.set_comment("zydra");
    let private = key.to_openssh(LineEnding::LF).map_err(io::Error::other)?;
    let public = key.public_key().to_openssh().map_err(io::Error::other)?;
    let mut public_path = path.clone().into_os_string();
    public_path.push(".pub");
    // The public half first: a key file without it is still read (the
    // OpenSSH format keeps it outside the encryption), the reverse is not.
    dirs.write_private(&PathBuf::from(public_path), format!("{public}\n").as_bytes())?;
    dirs.write_private(&path, private.as_bytes())?;
    let fingerprint = Some(key.fingerprint(HashAlg::Sha256).to_string());
    crate::session::log(format_args!("made the client's own key {}", path.display()));
    Ok(OwnKey { path, fingerprint, made: true })
}

/// The web app, where an account made on the web signs in and makes a key
/// code (Account, "Add an SSH key").
pub fn sign_in_page(host: &str) -> String {
    format!("https://{host}/view")
}

/// The `key-<code>` user name in what the user pasted: the code alone,
/// `key-<code>`, or the whole command the page shows (`ssh
/// key-<code>@zydra.sh`). `None` when it holds no code: the code is
/// letters, digits, `_` and `-`, so nothing else can reach the user name.
pub fn key_code(pasted: &str) -> Option<String> {
    let words: Vec<&str> = pasted.split_whitespace().collect();
    let word = match words.iter().find(|word| word.starts_with("key-")) {
        Some(word) => *word,
        None if words.len() == 1 => words[0],
        None => return None,
    };
    let word = word.split('@').next().unwrap_or_default();
    let word = word.strip_prefix("key-").unwrap_or(word);
    let shaped = !word.is_empty() && word.len() <= 64 && word.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'));
    shaped.then(|| format!("key-{word}"))
}

/// Opens `url` in the user's browser: `$BROWSER` (its first entry) when
/// set, else the system's opener. Returns whether a program started; the
/// prompt shows the address either way (an SSH login has no browser).
pub fn open_browser(url: &str) -> bool {
    let mut command = match std::env::var("BROWSER").ok().and_then(|value| value.split(':').next().filter(|first| !first.is_empty()).map(str::to_owned)) {
        Some(browser) => Command::new(browser),
        None if cfg!(target_os = "macos") => Command::new("open"),
        None if cfg!(windows) => {
            let mut command = Command::new("rundll32");
            command.arg("url.dll,FileProtocolHandler");
            command
        }
        None => Command::new("xdg-open"),
    };
    command.arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match command.spawn() {
        Ok(mut child) => {
            // Reaped in the background; openers return at once.
            std::thread::spawn(move || child.wait());
            true
        }
        Err(error) => {
            crate::session::log(format_args!("no browser opened: {error}"));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_code_is_found_in_what_the_page_shows_and_nothing_else_passes() {
        let code = "AbCdEfGhIjKlMnOpQrSt_-";
        for pasted in [code.to_owned(), format!("key-{code}"), format!("ssh key-{code}@zydra.sh"), format!("  ssh -t key-{code}@zydra.sh\n")] {
            assert_eq!(key_code(&pasted), Some(format!("key-{code}")), "{pasted:?}");
        }
        for refused in ["", "   ", "key-", "two words", "key-a;rm", "key-\u{1b}[2J", "ssh zydra.sh", &"a".repeat(65)] {
            assert_eq!(key_code(refused), None, "{refused:?}");
        }
    }

    #[test]
    fn the_own_key_is_made_once_owner_only_and_kept() {
        let dir = std::env::temp_dir().join(format!("zydra-own-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dirs = Dirs { config: dir.join("zydra") };
        let made = own_key(&dirs).unwrap();
        assert!(made.made);
        assert_eq!(made.path, dirs.own_key());
        let fingerprint = made.fingerprint.clone().unwrap();
        assert!(fingerprint.starts_with("SHA256:"), "{fingerprint}");
        let key = PrivateKey::from_openssh(std::fs::read_to_string(&made.path).unwrap()).unwrap();
        assert_eq!(key.fingerprint(HashAlg::Sha256).to_string(), fingerprint);
        let public = std::fs::read_to_string(dir.join("zydra/id_ed25519.pub")).unwrap();
        assert!(public.starts_with("ssh-ed25519 ") && public.trim_end().ends_with(" zydra"), "{public}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&made.path), 0o600);
            assert_eq!(mode(&dirs.config), 0o700);
        }
        let again = own_key(&dirs).unwrap();
        assert_eq!(again, OwnKey { made: false, ..made });
        // Two keys made apart differ.
        let other = Dirs { config: dir.join("other") };
        assert_ne!(own_key(&other).unwrap().fingerprint, again.fingerprint);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
