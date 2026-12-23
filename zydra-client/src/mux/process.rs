// SPDX-License-Identifier: AGPL-3.0-only
//! What the local server reads about another process of the user's: its
//! folder, name, arguments, parent, children and stdin. Linux reads
//! `/proc`, macOS `libproc` and `KERN_PROCARGS2`, FreeBSD the `kern.proc`
//! sysctls; elsewhere each answer is None or empty.
//!
//! Resurrect saves a terminal's folder (a shell without OSC 7) and the
//! agent or terminal-browser in its foreground from these; the terminal
//! API finds the pane a caller runs in by its ancestors' stdin.

use std::path::PathBuf;

/// The folder process `pid` is in.
pub fn cwd(pid: u32) -> Option<PathBuf> {
    imp::cwd(pid)
}

/// The kernel's name for process `pid` (Linux `comm`).
pub fn name(pid: u32) -> Option<String> {
    imp::name(pid).map(|name| name.trim().to_owned()).filter(|name| !name.is_empty())
}

/// Whether this system's other processes can be read at all.
pub const KNOWN: bool = cfg!(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd"));

/// Process `pid`'s arguments, the program first; empty ones left out. None
/// or nothing for one that ended and waits to be reaped.
pub fn argv(pid: u32) -> Option<Vec<String>> {
    let raw = imp::argv(pid)?;
    Some(raw.split(|byte| *byte == 0).filter(|arg| !arg.is_empty()).map(|arg| String::from_utf8_lossy(arg).into_owned()).collect())
}

/// The parent of process `pid`.
pub fn parent(pid: u32) -> Option<u32> {
    imp::parent(pid)
}

/// The children of process `pid`.
pub fn children(pid: u32) -> Vec<u32> {
    imp::children(pid).unwrap_or_default()
}

/// The children of process `pid`; None when the system does not say, which
/// is not the same as none.
pub fn children_if_known(pid: u32) -> Option<Vec<u32>> {
    // FreeBSD can hide other users' processes: a `sudo` under a shell.
    #[cfg(target_os = "freebsd")]
    if imp::others_hidden() {
        return None;
    }
    imp::children(pid)
}

/// What process `pid`'s stdin is: a terminal's device, a file.
pub fn stdin(pid: u32) -> Option<PathBuf> {
    imp::stdin(pid)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod imp {
    use std::fs;
    use std::path::PathBuf;

    pub fn cwd(pid: u32) -> Option<PathBuf> {
        fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    pub fn name(pid: u32) -> Option<String> {
        fs::read_to_string(format!("/proc/{pid}/comm")).ok()
    }

    pub fn argv(pid: u32) -> Option<Vec<u8>> {
        fs::read(format!("/proc/{pid}/cmdline")).ok()
    }

    /// The field after the parenthesised name in `stat`.
    pub fn parent(pid: u32) -> Option<u32> {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, rest) = stat.rsplit_once(')')?;
        rest.split_whitespace().nth(1)?.parse().ok()
    }

    /// Every thread's children. A thread that ended meanwhile is passed
    /// over; its children are another thread's by then.
    pub fn children(pid: u32) -> Option<Vec<u32>> {
        let mut pids = Vec::new();
        let main = pid.to_string();
        for task in fs::read_dir(format!("/proc/{pid}/task")).ok()? {
            let task = task.ok()?;
            match fs::read_to_string(task.path().join("children")) {
                Ok(children) => pids.extend(children.split_whitespace().filter_map(|pid| pid.parse::<u32>().ok())),
                Err(_) if task.file_name() != *main => {}
                Err(_) => return None,
            }
        }
        Some(pids)
    }

    pub fn stdin(pid: u32) -> Option<PathBuf> {
        fs::read_link(format!("/proc/{pid}/fd/0")).ok()
    }
}

/// macOS: `libproc` and the `KERN_PROCARGS2` sysctl.
#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_int, c_void};
    use std::mem::{MaybeUninit, size_of};
    use std::path::PathBuf;

    use super::{c_path, sysctl};

    /// `<sys/proc_info.h>`: a descriptor's vnode and its path.
    const PROC_PIDFDVNODEPATHINFO: c_int = 2;
    /// `<sys/proc_info.h>`: the pids whose parent is the argument.
    const PROC_PPID_ONLY: u32 = 6;

    /// `struct vnode_fdinfowithpath`.
    #[repr(C)]
    struct VnodeFdInfoWithPath {
        /// `struct proc_fileinfo`: 24 bytes, 8-aligned.
        _pfi: [u64; 3],
        pvip: libc::vnode_info_path,
    }

    fn vnode_path(info: &libc::vnode_info_path) -> Option<PathBuf> {
        // SAFETY: vip_path is MAXPATHLEN plain bytes.
        c_path(unsafe { std::slice::from_raw_parts(info.vip_path.as_ptr().cast::<u8>(), size_of::<[[libc::c_char; 32]; 32]>()) })
    }

    /// `proc_pidinfo`'s `flavor` for `pid`, when it fills a whole `T`.
    fn pid_info<T>(pid: c_int, flavor: c_int) -> Option<T> {
        let mut info = MaybeUninit::<T>::zeroed();
        let size = c_int::try_from(size_of::<T>()).ok()?;
        // SAFETY: the buffer is `size` bytes.
        let filled = unsafe { libc::proc_pidinfo(pid, flavor, 0, info.as_mut_ptr().cast::<c_void>(), size) };
        // SAFETY: zeroed, then filled by the kernel; T is plain data.
        (filled == size).then(|| unsafe { info.assume_init() })
    }

    pub fn cwd(pid: u32) -> Option<PathBuf> {
        let info: libc::proc_vnodepathinfo = pid_info(c_int::try_from(pid).ok()?, libc::PROC_PIDVNODEPATHINFO)?;
        vnode_path(&info.pvi_cdir)
    }

    pub fn name(pid: u32) -> Option<String> {
        let mut buffer = [0u8; 256];
        // SAFETY: the buffer is that many bytes.
        let length = unsafe { libc::proc_name(c_int::try_from(pid).ok()?, buffer.as_mut_ptr().cast::<c_void>(), buffer.len() as u32) };
        let length = usize::try_from(length).ok().filter(|length| *length > 0)?.min(buffer.len());
        Some(String::from_utf8_lossy(&buffer[..length]).into_owned())
    }

    /// `KERN_PROCARGS2` is argc, the executable's path, NULs to an aligned
    /// end, then the arguments (and the environment after them).
    pub fn argv(pid: u32) -> Option<Vec<u8>> {
        let max = sysctl(&[libc::CTL_KERN, libc::KERN_ARGMAX], Some(size_of::<c_int>()))?;
        let max = usize::try_from(c_int::from_ne_bytes(max.get(..4)?.try_into().ok()?)).ok()?;
        let raw = sysctl(&[libc::CTL_KERN, libc::KERN_PROCARGS2, c_int::try_from(pid).ok()?], Some(max))?;
        let argc = usize::try_from(c_int::from_ne_bytes(raw.get(..4)?.try_into().ok()?)).ok()?;
        let rest = &raw[4..];
        let path_end = rest.iter().position(|byte| *byte == 0)?;
        let start = rest[path_end..].iter().position(|byte| *byte != 0).map_or(rest.len(), |skip| path_end + skip);
        let args = &rest[start..];
        let mut end = 0;
        for _ in 0..argc {
            match args[end..].iter().position(|byte| *byte == 0) {
                Some(length) => end += length + 1,
                None => end = args.len(),
            }
        }
        Some(args[..end].to_vec())
    }

    pub fn parent(pid: u32) -> Option<u32> {
        let info: libc::proc_bsdinfo = pid_info(c_int::try_from(pid).ok()?, libc::PROC_PIDTBSDINFO)?;
        Some(info.pbi_ppid)
    }

    pub fn children(pid: u32) -> Option<Vec<u32>> {
        let mut pids = [0 as libc::pid_t; 256];
        // It returns 0 both for no children and for an error, which only
        // errno tells.
        // SAFETY: errno's address is this thread's; the buffer is that many
        // bytes, and the call returns how many it filled.
        let filled = unsafe {
            *libc::__error() = 0;
            libc::proc_listpids(PROC_PPID_ONLY, pid, pids.as_mut_ptr().cast::<c_void>(), size_of::<[libc::pid_t; 256]>() as c_int)
        };
        if filled <= 0 && std::io::Error::last_os_error().raw_os_error() != Some(0) {
            return None;
        }
        let count = usize::try_from(filled).ok()? / size_of::<libc::pid_t>();
        Some(pids[..count.min(pids.len())].iter().filter_map(|pid| u32::try_from(*pid).ok()).filter(|pid| *pid > 0).collect())
    }

    pub fn stdin(pid: u32) -> Option<PathBuf> {
        let mut info = MaybeUninit::<VnodeFdInfoWithPath>::zeroed();
        let size = size_of::<VnodeFdInfoWithPath>() as c_int;
        // SAFETY: the buffer is `size` bytes.
        let filled = unsafe { libc::proc_pidfdinfo(c_int::try_from(pid).ok()?, 0, PROC_PIDFDVNODEPATHINFO, info.as_mut_ptr().cast::<c_void>(), size) };
        if filled != size {
            return None;
        }
        // SAFETY: zeroed, then filled by the kernel; plain data.
        vnode_path(&unsafe { info.assume_init() }.pvip)
    }
}

/// FreeBSD: the `kern.proc` sysctls.
#[cfg(target_os = "freebsd")]
mod imp {
    use std::ffi::c_int;
    use std::mem::{offset_of, size_of};
    use std::path::PathBuf;

    use super::{c_path, sysctl};

    fn mib(what: c_int, pid: u32) -> Option<[c_int; 4]> {
        Some([libc::CTL_KERN, libc::KERN_PROC, what, c_int::try_from(pid).ok()?])
    }

    /// A `kinfo_proc` from the start of `raw`.
    fn record(raw: &[u8]) -> Option<libc::kinfo_proc> {
        // SAFETY: at least one whole record; read unaligned from bytes.
        (raw.len() >= size_of::<libc::kinfo_proc>()).then(|| unsafe { std::ptr::read_unaligned(raw.as_ptr().cast::<libc::kinfo_proc>()) })
    }

    fn process(pid: u32) -> Option<libc::kinfo_proc> {
        record(&sysctl(&mib(libc::KERN_PROC_PID, pid)?, Some(size_of::<libc::kinfo_proc>()))?)
    }

    pub fn cwd(pid: u32) -> Option<PathBuf> {
        let raw = sysctl(&mib(libc::KERN_PROC_CWD, pid)?, None)?;
        c_path(raw.get(offset_of!(libc::kinfo_file, kf_path)..)?)
    }

    pub fn name(pid: u32) -> Option<String> {
        let comm: Vec<u8> = process(pid)?.ki_comm.iter().take_while(|char| **char != 0).map(|char| *char as u8).collect();
        Some(String::from_utf8_lossy(&comm).into_owned())
    }

    /// `KERN_PROC_ARGS`: the arguments, each ending in NUL. They stay
    /// readable of an ended process until it is reaped.
    pub fn argv(pid: u32) -> Option<Vec<u8>> {
        if process(pid)?.ki_stat == libc::SZOMB {
            return None;
        }
        sysctl(&mib(libc::KERN_PROC_ARGS, pid)?, None)
    }

    pub fn parent(pid: u32) -> Option<u32> {
        u32::try_from(process(pid)?.ki_ppid).ok()
    }

    /// `security.bsd.see_other_uids` or `see_other_gids` is 0, or did not
    /// read.
    pub fn others_hidden() -> bool {
        [c"security.bsd.see_other_uids", c"security.bsd.see_other_gids"].iter().any(|name| {
            let (mut seen, mut length): (c_int, usize) = (0, size_of::<c_int>());
            // SAFETY: the value is an int and the buffer is one; nothing is written.
            let read = unsafe { libc::sysctlbyname(name.as_ptr(), (&raw mut seen).cast(), &raw mut length, std::ptr::null(), 0) };
            read != 0 || seen == 0
        })
    }

    /// Every process's record, those whose parent is `pid`.
    pub fn children(pid: u32) -> Option<Vec<u32>> {
        let raw = sysctl(&[libc::CTL_KERN, libc::KERN_PROC, libc::KERN_PROC_PROC], None)?;
        let size = size_of::<libc::kinfo_proc>();
        if record(&raw).is_none_or(|first| usize::try_from(first.ki_structsize).ok() != Some(size)) {
            return None;
        }
        Some(raw.chunks_exact(size).filter_map(record).filter(|child| u32::try_from(child.ki_ppid).ok() == Some(pid)).filter_map(|child| u32::try_from(child.ki_pid).ok()).collect())
    }

    /// `KERN_PROC_FILEDESC`: packed `kinfo_file` records, each its own size.
    pub fn stdin(pid: u32) -> Option<PathBuf> {
        let raw = sysctl(&mib(libc::KERN_PROC_FILEDESC, pid)?, None)?;
        let (fd_at, path_at) = (offset_of!(libc::kinfo_file, kf_fd), offset_of!(libc::kinfo_file, kf_path));
        let mut rest = &raw[..];
        while rest.len() > path_at {
            let size = usize::try_from(c_int::from_ne_bytes(rest[..4].try_into().ok()?)).ok().filter(|size| *size > path_at)?;
            let file = rest.get(..size)?;
            if c_int::from_ne_bytes(file[fd_at..fd_at + 4].try_into().ok()?) == 0 {
                return c_path(&file[path_at..]);
            }
            rest = &rest[size..];
        }
        None
    }
}

/// A sysctl's value: `capacity` bytes at most, else as many as it says
/// it has now (and room to grow).
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
fn sysctl(mib: &[std::ffi::c_int], capacity: Option<usize>) -> Option<Vec<u8>> {
    let count = u32::try_from(mib.len()).ok()?;
    let capacity = match capacity {
        Some(capacity) => capacity,
        None => {
            let mut length = 0;
            // SAFETY: a size query: no buffer, nothing written.
            if unsafe { libc::sysctl(mib.as_ptr().cast_mut(), count, std::ptr::null_mut(), &mut length, std::ptr::null_mut(), 0) } != 0 {
                return None;
            }
            length + length / 4 + 4096
        }
    };
    let mut buffer = vec![0u8; capacity];
    let mut length = buffer.len();
    // SAFETY: the buffer is `length` bytes; nothing is written.
    if unsafe { libc::sysctl(mib.as_ptr().cast_mut(), count, buffer.as_mut_ptr().cast(), &mut length, std::ptr::null_mut(), 0) } != 0 {
        return None;
    }
    buffer.truncate(length);
    Some(buffer)
}

/// The NUL-terminated path at the start of `bytes`; None when empty.
#[cfg(any(target_os = "macos", target_os = "freebsd"))]
fn c_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let end = bytes.iter().position(|byte| *byte == 0).unwrap_or(bytes.len());
    (end > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..end])))
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "freebsd")))]
mod imp {
    use std::path::PathBuf;

    pub fn cwd(_pid: u32) -> Option<PathBuf> {
        None
    }

    pub fn name(_pid: u32) -> Option<String> {
        None
    }

    pub fn argv(_pid: u32) -> Option<Vec<u8>> {
        None
    }

    pub fn parent(_pid: u32) -> Option<u32> {
        None
    }

    pub fn children(_pid: u32) -> Option<Vec<u32>> {
        None
    }

    pub fn stdin(_pid: u32) -> Option<PathBuf> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    /// A shell in a folder of its own with a file for stdin, looping over
    /// `sleep`: everything the server reads about a terminal's program.
    #[test]
    fn a_shells_folder_name_arguments_family_and_stdin_are_read() {
        let dir = std::env::temp_dir().join(format!("zydra-process-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let input = dir.join("input");
        std::fs::write(&input, "").unwrap();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "while :; do sleep 1; done"])
            .current_dir(&dir)
            .stdin(std::fs::File::open(&input).unwrap())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        let deadline = Instant::now() + Duration::from_secs(10);
        let sleeping = loop {
            if let Some(sleep) = children(pid).into_iter().find(|child| name(*child).as_deref() == Some("sleep")) {
                break Some(sleep);
            }
            if Instant::now() > deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let read = (cwd(pid), argv(pid), parent(pid), stdin(pid), sleeping.and_then(parent));
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_dir_all(&dir);
        let (folder, argv, parent, stdin, sleeps_under) = read;
        assert_eq!(folder, Some(dir.clone()));
        // macOS's /bin/sh hands over to bash: the arguments stay, the name changes.
        assert_eq!(argv.as_ref().and_then(|argv| argv.get(1..)), Some(&["-c".to_owned(), "while :; do sleep 1; done".to_owned()][..]), "{argv:?}");
        assert_eq!(parent, Some(std::process::id()));
        assert_eq!(stdin, Some(input));
        assert_eq!(sleeps_under, Some(pid), "the shell's child sleep is found among its children");
    }
}
