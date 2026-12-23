// SPDX-License-Identifier: AGPL-3.0-only
//! The socket's path, directory and mode checks, the peer's uid, `NAME.info`
//! and the listener.
//!
//! - The socket is `$XDG_RUNTIME_DIR/zydra/NAME.sock`, else
//!   `$TMPDIR/zydra-$UID/NAME.sock`.
//! - Its directory is made 0700. One that exists must be a real directory
//!   (not a symlink) owned by this user with no group or other bits, else
//!   the server refuses with a message naming the path.
//! - The socket is 0600, and every connection's peer uid must be this
//!   user's, else it is closed before a byte is read.
//! - `NAME.lock` beside it is locked while a server runs (`bind`).
//! - `NAME.info` beside the socket holds one line, the server's pid, its
//!   build's version and its window count (`12345 0.4.0 3`), mode 0600. The
//!   server rewrites it whenever the count changes, so `zydra ls` never
//!   connects (a connection would take the desktop over), and removes both
//!   on exit. The wire format is not touched: a field in `Welcome` would
//!   break the guest's postcard framing.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

/// The version `NAME.info` names: a client of another version offers to
/// attach anyway or restart the server.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// This process's effective uid.
pub fn own_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// The directory every local desktop's socket lives in.
pub fn dir() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
        Some(runtime) => PathBuf::from(runtime).join("zydra"),
        None => std::env::temp_dir().join(format!("zydra-{}", own_uid())),
    }
}

/// The socket of the local desktop called `name` (`zydra -s NAME`).
pub fn path(name: &str) -> PathBuf {
    dir().join(format!("{name}.sock"))
}

/// `NAME.info` beside `NAME.sock`.
pub fn info_path(socket: &Path) -> PathBuf {
    socket.with_extension("info")
}

/// What `NAME.info` says about the server listening on a socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub pid: u32,
    pub version: String,
    pub windows: usize,
}

impl Info {
    /// This server's line with `windows` open.
    pub fn line(windows: usize) -> String {
        format!("{} {VERSION} {windows}\n", std::process::id())
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut words = text.split_whitespace();
        let pid = words.next()?.parse().ok()?;
        let version = words.next()?.to_owned();
        let windows = words.next()?.parse().ok()?;
        Some(Self { pid, version, windows })
    }
}

/// The running server's pid, version and window count, if its `NAME.info`
/// is there.
pub fn read_info(socket: &Path) -> Option<Info> {
    Info::parse(&fs::read_to_string(info_path(socket)).ok()?)
}

/// Writes `NAME.info` whole: a reader sees the old line or the new one.
fn write_info(info: &Path, windows: usize) -> io::Result<()> {
    let staged = info.with_extension("info.new");
    let _ = fs::remove_file(&staged);
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&staged)?;
    file.write_all(Info::line(windows).as_bytes())?;
    drop(file);
    fs::rename(&staged, info)
}

/// Why a socket directory is refused, as the person reads it.
pub fn check_dir(dir: &Path, uid: u32) -> Result<(), String> {
    let shown = dir.display();
    let metadata = fs::symlink_metadata(dir).map_err(|error| format!("cannot read the socket directory {shown}: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err(format!("the socket directory {shown} is a symlink; remove it and start again"));
    }
    if !metadata.is_dir() {
        return Err(format!("the socket directory {shown} is not a directory"));
    }
    if metadata.uid() != uid {
        return Err(format!("the socket directory {shown} belongs to uid {}, not to you (uid {uid})", metadata.uid()));
    }
    let mode = metadata.mode() & 0o777;
    if mode & 0o077 != 0 {
        return Err(format!("the socket directory {shown} has mode {mode:o}; it must be 700 (chmod 700 {shown})"));
    }
    Ok(())
}

/// Makes the socket's directory 0700 if it is missing, then checks it.
fn prepare_dir(dir: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {
            // The umask may have taken bits off, never added them; the
            // check below says if anything else is wrong.
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::DirBuilder::new().mode(0o700).create(dir)?;
        }
        Err(error) => return Err(error),
    }
    check_dir(dir, own_uid()).map_err(|message| io::Error::new(io::ErrorKind::PermissionDenied, message))
}

/// Whether a connection from `peer` may talk to this server: only this
/// user's own processes.
pub fn admit(peer: io::Result<u32>, own: u32) -> bool {
    matches!(peer, Ok(uid) if uid == own)
}

/// The uid of the process at the other end of `stream`.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let mut credentials = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the buffer and its length describe a valid ucred.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(credentials.uid)
}

/// The uid of the process at the other end of `stream`.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    use std::os::fd::AsRawFd;
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: both out pointers are valid.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(uid)
}

/// The bound socket and its `NAME.info`; dropping it removes both.
pub struct Bound {
    pub listener: UnixListener,
    /// `NAME.lock`, held while the server runs; None where files cannot be
    /// locked. The file stays.
    _lock: Option<fs::File>,
    socket: PathBuf,
    info: PathBuf,
}

impl Bound {
    /// Rewrites `NAME.info` with the new window count.
    pub fn set_windows(&self, windows: usize) {
        if let Err(error) = write_info(&self.info, windows) {
            eprintln!("zydra --local-server: cannot write {}: {error}", self.info.display());
        }
    }
}

impl Drop for Bound {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.socket);
        let _ = fs::remove_file(&self.info);
    }
}

/// Locks `file` for this process, or fails at once.
fn flock(file: &fs::File) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: a plain flock on an open file.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Checks the directory, binds the socket 0600 and writes `NAME.info` with
/// no windows yet. A socket nobody answers on is a leftover and is
/// replaced; one of a running server is refused. A server counts as running
/// by its lock, or by `NAME.info` for one from before the lock (0.2);
/// connecting comes last, since a server takes that for a client and lets
/// the attached one go.
pub fn bind(socket: &Path) -> io::Result<Bound> {
    bind_with(socket, flock)
}

fn bind_with(socket: &Path, flock: impl FnOnce(&fs::File) -> io::Result<()>) -> io::Result<Bound> {
    let dir = socket.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    prepare_dir(dir)?;
    let taken = || io::Error::new(io::ErrorKind::AddrInUse, format!("a local desktop already runs on {}", socket.display()));
    let file = OpenOptions::new().write(true).create(true).truncate(false).mode(0o600).open(socket.with_extension("lock"))?;
    let lock = match flock(&file) {
        Ok(()) => Some(file),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(taken()),
        // This file system has no locks: the checks below still follow.
        Err(error) if [libc::ENOLCK, libc::ENOSYS, libc::EOPNOTSUPP, libc::ENOTSUP].iter().any(|code| error.raw_os_error() == Some(*code)) => {
            eprintln!("zydra --local-server: no lock beside {}: {error}", socket.display());
            None
        }
        Err(error) => return Err(error),
    };
    if fs::symlink_metadata(socket).is_ok() {
        // A leftover may name this very pid (a restarted container).
        if read_info(socket).is_some_and(|info| info.pid != std::process::id() && super::transport::serves(info.pid, socket)) || UnixStream::connect(socket).is_ok() {
            return Err(taken());
        }
        fs::remove_file(socket)?;
    }
    let listener = UnixListener::bind(socket)?;
    let info = info_path(socket);
    let bound = Bound { listener, _lock: lock, socket: socket.to_owned(), info: info.clone() };
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
    write_info(&info, 0)?;
    Ok(bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        // `/tmp`: a nested nix-shell's `$TMPDIR` left no room for a socket
        // path within `SUN_LEN`.
        let dir = Path::new("/tmp").join(format!("zydra-socket-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_private_directory_passes_and_open_or_foreign_ones_are_refused() {
        let root = scratch("modes");
        let private = root.join("private");
        fs::DirBuilder::new().mode(0o700).create(&private).unwrap();
        fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(check_dir(&private, own_uid()), Ok(()));

        let open = root.join("open");
        fs::create_dir(&open).unwrap();
        fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
        let refused = check_dir(&open, own_uid()).unwrap_err();
        assert!(refused.contains(&open.display().to_string()) && refused.contains("755"), "{refused}");

        // Another user's directory: the same check with a faked uid.
        let foreign = check_dir(&private, own_uid().wrapping_add(1)).unwrap_err();
        assert!(foreign.contains("not to you"), "{foreign}");

        let link = root.join("link");
        std::os::unix::fs::symlink(&private, &link).unwrap();
        assert!(check_dir(&link, own_uid()).unwrap_err().contains("symlink"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_this_users_peers_are_admitted() {
        let own = own_uid();
        assert!(admit(Ok(own), own));
        assert!(!admit(Ok(own.wrapping_add(1)), own));
        assert!(!admit(Err(io::Error::other("no credentials")), own));
        let (left, _right) = UnixStream::pair().unwrap();
        assert!(admit(peer_uid(&left), own));
    }

    #[test]
    fn bind_makes_the_directory_private_writes_info_and_cleans_up() {
        let root = scratch("bind");
        let socket = root.join("zydra").join("work.sock");
        let bound = bind(&socket).unwrap();
        let dir_mode = fs::metadata(socket.parent().unwrap()).unwrap().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(fs::metadata(&socket).unwrap().mode() & 0o777, 0o600);
        let info_mode = fs::metadata(info_path(&socket)).unwrap().mode() & 0o777;
        assert_eq!(info_mode, 0o600);
        assert_eq!(read_info(&socket), Some(Info { pid: std::process::id(), version: VERSION.into(), windows: 0 }));
        bound.set_windows(3);
        assert_eq!(read_info(&socket).map(|info| info.windows), Some(3));
        assert_eq!(fs::metadata(info_path(&socket)).unwrap().mode() & 0o777, 0o600);
        assert_eq!(Info::parse("7 0.1.0 2 extra\n"), Some(Info { pid: 7, version: "0.1.0".into(), windows: 2 }));
        assert_eq!(Info::parse("7 0.1.0\n"), None);
        assert_eq!(bind(&socket).err().map(|error| error.kind()), Some(io::ErrorKind::AddrInUse));
        // The refused one did not connect: that would be a client.
        bound.listener.set_nonblocking(true).unwrap();
        assert_eq!(bound.listener.accept().err().map(|error| error.kind()), Some(io::ErrorKind::WouldBlock));
        drop(bound);
        assert!(!socket.exists() && !info_path(&socket).exists());
        // Without locks on the file system it binds all the same; any other
        // error is one.
        let failing = |code: i32| move |_: &fs::File| Err(io::Error::from_raw_os_error(code));
        for code in [libc::ENOLCK, libc::ENOSYS, libc::EOPNOTSUPP, libc::ENOTSUP] {
            assert!(bind_with(&socket, failing(code)).unwrap()._lock.is_none(), "{code}");
        }
        assert_eq!(bind_with(&socket, failing(libc::EWOULDBLOCK)).err().map(|error| error.kind()), Some(io::ErrorKind::AddrInUse));
        assert_eq!(bind_with(&socket, failing(libc::EIO)).err().and_then(|error| error.raw_os_error()), Some(libc::EIO));
        fs::remove_dir_all(&root).unwrap();
    }
}
