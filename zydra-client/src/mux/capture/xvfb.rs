// SPDX-License-Identifier: AGPL-3.0-only
//! The private display's X server: Xvfb on a display number it picks
//! itself (`-displayfd`, so two desktops starting at once never race for one), with
//! a cookie of its own (`-auth`) and this user's processes let in by uid
//! (`x11::allow_user`): another account on the computer cannot watch the
//! apps' pictures or type into them.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use super::super::ended::{self, Status};

/// `Xauthority` family that matches any host (`FamilyWild`).
const FAMILY_WILD: u16 = 0xffff;
const COOKIE_NAME: &[u8] = b"MIT-MAGIC-COOKIE-1";
/// How long Xvfb has to say it is listening.
const START_TIMEOUT: Duration = Duration::from_secs(10);

/// A running Xvfb: `:N` and the cookie file its clients use.
pub struct Display {
    /// `:N`, for the app's `DISPLAY`.
    pub name: String,
    /// The cookie file, for the app's `XAUTHORITY`.
    pub authority: PathBuf,
    /// What this process connects with.
    pub address: Address,
    server: Child,
    /// Xvfb's own messages (a crash's last words), beside the cookie.
    log: PathBuf,
}

/// How to reach the display: its number and its cookie.
#[derive(Clone, Debug)]
pub struct Address {
    pub number: String,
    pub cookie: [u8; 16],
}

impl Address {
    pub const COOKIE_NAME: &'static [u8] = COOKIE_NAME;
}

/// One `Xauthority` entry: the cookie for display `number` (empty: any).
fn entry(number: &str, cookie: &[u8; 16]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&FAMILY_WILD.to_be_bytes());
    for field in [&b""[..], number.as_bytes(), COOKIE_NAME, &cookie[..]] {
        out.extend_from_slice(&(field.len() as u16).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    file.write_all(bytes)
}

impl Display {
    /// Starts `xvfb` with a `width` x `height` screen at `dpi`. Its cookie
    /// file goes in `dir` (the user's runtime directory).
    pub fn start(xvfb: &Path, dir: &Path, width: u32, height: u32, dpi: u32) -> io::Result<Self> {
        let mut cookie = [0u8; 16];
        File::open("/dev/urandom")?.read_exact(&mut cookie)?;
        fs::create_dir_all(dir)?;
        let authority = dir.join(format!("xauth-{}-{}", std::process::id(), u64::from_le_bytes(cookie[..8].try_into().unwrap_or_default()) & 0xffff_ffff));
        // Xvfb reads every cookie in the file whatever its display number;
        // Xlib clients want theirs under the number, written once it is known.
        write_private(&authority, &entry("", &cookie))?;
        // Both ends close on exec (std's pipe: pipe2 where the OS has it,
        // macOS has none).
        let (read, write) = io::pipe()?;
        let (read, write) = (OwnedFd::from(read), OwnedFd::from(write));
        let write_fd = write.as_raw_fd();
        let log = authority.with_extension("log");
        let mut command = Command::new(xvfb);
        command
            .args(["-displayfd", &write_fd.to_string(), "-auth"])
            .arg(&authority)
            .args(["-screen", "0", &format!("{width}x{height}x24"), "-dpi", &dpi.to_string(), "-nolisten", "tcp", "-noreset", "-nocursor"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&log).map_or_else(|_| Stdio::null(), Stdio::from));
        // SAFETY: only fcntl between fork and exec: the write end stays
        // open in Xvfb, which writes its display number there.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(write_fd, libc::F_SETFD, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut server = command.spawn()?;
        drop(write);
        let number = match read_number(read) {
            Ok(number) => number,
            Err(error) => {
                let _ = server.kill();
                let _ = server.wait();
                let _ = fs::remove_file(&authority);
                let _ = fs::remove_file(&log);
                return Err(error);
            }
        };
        write_private(&authority, &entry(&number, &cookie))?;
        Ok(Self { name: format!(":{number}"), authority, address: Address { number, cookie }, server, log })
    }

    /// How Xvfb ended and its last lines, once it has ended.
    pub fn ended(&mut self) -> Option<(Status, String)> {
        let status = Status::of_exit(self.server.try_wait().ok()??);
        let said = fs::read(&self.log).map(|bytes| last_words(&String::from_utf8_lossy(&bytes))).unwrap_or_default();
        Some((status, said))
    }
}

/// Xvfb's last three lines, without the keymap compiler's warnings it
/// prints at every start.
fn last_words(log: &str) -> String {
    let kept: String = log.lines().filter(|line| !line.starts_with('>') && !line.contains("xkbcomp")).map(|line| format!("{line}\n")).collect();
    ended::last_lines(&kept, 3).join(" | ")
}

/// The display number Xvfb writes once it listens, up to [`START_TIMEOUT`].
fn read_number(read: OwnedFd) -> io::Result<String> {
    let deadline = Instant::now() + START_TIMEOUT;
    let mut file = File::from(read);
    let mut text = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut poll = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd.
        let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis().min(i32::MAX as u128) as i32) };
        if ready <= 0 {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "Xvfb did not start"));
        }
        if file.read(&mut byte)? == 0 {
            return Err(io::Error::other("Xvfb ended before it listened"));
        }
        if byte[0] == b'\n' {
            break;
        }
        text.push(byte[0]);
    }
    let number = String::from_utf8_lossy(&text).trim().to_owned();
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(io::Error::other(format!("Xvfb said display {number:?}")));
    }
    Ok(number)
}

impl Drop for Display {
    /// SIGTERM first, so Xvfb removes its socket and lock file; SIGKILL
    /// after a second.
    fn drop(&mut self) {
        // SAFETY: a signal to the Xvfb this display started.
        unsafe {
            libc::kill(self.server.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(1);
        while matches!(self.server.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.server.kill();
        let _ = self.server.wait();
        let _ = fs::remove_file(&self.authority);
        let _ = fs::remove_file(&self.log);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_entry_is_family_address_number_name_and_data_each_with_its_length() {
        let cookie = [7u8; 16];
        let bytes = entry("93", &cookie);
        let mut expected = vec![0xff, 0xff, 0, 0, 0, 2, b'9', b'3', 0, 18];
        expected.extend_from_slice(COOKIE_NAME);
        expected.extend_from_slice(&[0, 16]);
        expected.extend_from_slice(&cookie);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn xvfbs_last_words_skip_the_keymap_warnings_of_every_start() {
        let log = "The XKEYBOARD keymap compiler (xkbcomp) reports:\n> Warning:          Symbol map for key <FK24> redefined\n>                   Using last definition for conflicting fields\nErrors from xkbcomp are not fatal to the X server\n(EE) \nFatal server error:\n(EE) Caught signal 11 (Segmentation fault). Server aborting\n";
        assert_eq!(last_words(log), "(EE) | Fatal server error: | (EE) Caught signal 11 (Segmentation fault). Server aborting");
        assert_eq!(last_words("> Warning: x\nErrors from xkbcomp are not fatal to the X server\n"), "");
    }
}
