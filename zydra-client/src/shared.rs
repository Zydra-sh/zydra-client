// SPDX-License-Identifier: AGPL-3.0-only
//! Pixel windows' pictures in shared memory between the local desktop and
//! its client (`Capability::TILE_SHM`, Linux only), so a full-window
//! picture (about 7 MB) no longer goes through postcard, the socket and the
//! decoder: through the socket go a few hundred bytes of rects naming the
//! picture (`TileFormat::Shared`, `SharedRef`).
//!
//! The desktop keeps a [`Ring`] per pixel window: a memfd of [`SLOTS`]
//! whole pictures after a header page, sealed against shrinking (a mapping
//! never meets a truncated file) and passed to the client once, with
//! `SCM_RIGHTS`, on the write that carries the first commit naming it. A
//! memfd has no name: nothing is left in `/dev/shm` when either side dies,
//! and only processes given the descriptor (the same user's client, which
//! the socket admitted) can map it.
//!
//! The producer (the grab thread or the embed worker) writes each picture
//! into a free , ahead of the client's `TileShown` for the last one;
//! only the rects that changed since the 's own picture are copied
//! ([`Stale`]). A slot is busy from that write until the client said it
//! showed that commit or a later one: the client copies a commit's rects
//! out of the slot when the commit arrives, before it shows it. With no
//! free slot a picture goes through the socket as before.
//!
//! The client side: descriptors come in with the bytes they were sent with
//! ([`recv`], into [`receive`]); [`Area::claim`] maps the one whose header
//! names the area a commit refers to.

use zydra_proto::common::PixelRect;

/// Whole pictures per ring: the one the client is copying or showing, the
/// one written ahead, and one to spare when a `TileShown` is late.
pub const SLOTS: u32 = 3;

/// Rects at most kept in a [`Stale`] list; past it the whole picture.
const MAX_STALE: usize = 2048;

/// What a picture lags behind a newer one: rects, or all of it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Stale {
    whole: bool,
    rects: Vec<PixelRect>,
}

impl Stale {
    pub fn whole() -> Self {
        Self { whole: true, rects: Vec::new() }
    }

    pub fn is_whole(&self) -> bool {
        self.whole
    }

    pub fn rects(&self) -> &[PixelRect] {
        &self.rects
    }

    /// The picture also lags in `rects`.
    pub fn add(&mut self, rects: &[PixelRect]) {
        if self.whole {
            return;
        }
        // A rect already inside one held adds nothing (an animation's
        // squares are the same every picture).
        for rect in rects {
            if !self.rects.iter().any(|held| inside(*rect, *held)) {
                self.rects.push(*rect);
            }
        }
        if self.rects.len() > MAX_STALE {
            *self = Self::whole();
        }
    }

    pub fn set_whole(&mut self) {
        *self = Self::whole();
    }

    /// The rects to copy, besides `also`, to bring the picture up to date:
    /// those not inside one of `also`'s.
    pub fn beyond<'a>(&'a self, also: &'a [PixelRect]) -> impl Iterator<Item = PixelRect> + 'a {
        self.rects.iter().copied().filter(move |rect| !also.iter().any(|other| inside(*rect, *other)))
    }
}

/// Whether `rect` lies inside `outer`.
pub fn inside(rect: PixelRect, outer: PixelRect) -> bool {
    rect.x >= outer.x
        && rect.y >= outer.y
        && u64::from(rect.x) + u64::from(rect.width) <= u64::from(outer.x) + u64::from(outer.width)
        && u64::from(rect.y) + u64::from(rect.height) <= u64::from(outer.y) + u64::from(outer.height)
}

/// Whether `rect` lies inside a `width` x `height` picture.
pub fn fits(rect: PixelRect, width: u32, height: u32) -> bool {
    inside(rect, PixelRect { x: 0, y: 0, width, height })
}

/// Copies `rect`'s rows from one RGBA picture to another of the same
/// size (`width` pixels wide); the rect lies inside both.
pub fn copy_rect(from: &[u8], to: &mut [u8], width: u32, rect: PixelRect) {
    let stride = width as usize * 4;
    let span = rect.width as usize * 4;
    for row in rect.y..rect.y + rect.height {
        let start = row as usize * stride + rect.x as usize * 4;
        to[start..start + span].copy_from_slice(&from[start..start + span]);
    }
}

/// The client offers `TILE_SHM`: Linux, unless `ZYDRA_LOCAL_SHM=0` (the
/// socket path, for comparisons).
pub fn supported() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("ZYDRA_LOCAL_SHM").is_none_or(|value| value != "0")
}

/// No shared pictures on other Unixes: producers (the local desktop,
/// Unix only) keep no ring.
#[cfg(all(unix, not(target_os = "linux")))]
#[derive(Debug)]
pub struct Ring;

#[cfg(all(unix, not(target_os = "linux")))]
impl Ring {
    pub fn id(&self) -> u32 {
        0
    }

    pub fn fd(&self) -> std::io::Result<std::os::fd::OwnedFd> {
        Err(std::io::Error::other("no shared pictures here"))
    }

    pub fn shown(&self, _commit: u64) {}

    pub fn forget_sent(&self) {}
}

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(target_os = "linux")]
mod linux {
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};

    use super::*;

    /// The header page's first bytes: magic, then area, width, height and
    /// slots as little-endian u32s.
    const MAGIC: [u8; 8] = *b"ZYDRASH1";
    /// Slot 0 starts one page in.
    const HEADER: usize = 4096;

    fn slot_len(width: u32, height: u32) -> usize {
        width as usize * height as usize * 4
    }

    fn file_len(width: u32, height: u32, slots: u32) -> usize {
        HEADER + slot_len(width, height) * slots as usize
    }

    /// A mapping, unmapped when it goes.
    pub(super) struct Mapping {
        pub(super) address: *mut u8,
        length: usize,
    }

    // SAFETY: the mapping is a plain range of memory, unmapped once by
    // its drop; who writes where is the ring's business.
    unsafe impl Send for Mapping {}
    unsafe impl Sync for Mapping {}

    impl Mapping {
        fn new(fd: RawFd, length: usize, writable: bool) -> io::Result<Self> {
            let protection = if writable { libc::PROT_READ | libc::PROT_WRITE } else { libc::PROT_READ };
            // SAFETY: maps `length` bytes of an open descriptor; checked for
            // failure.
            let address = unsafe { libc::mmap(std::ptr::null_mut(), length, protection, libc::MAP_SHARED, fd, 0) };
            if address == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { address: address.cast(), length })
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: mapped by `new`, unmapped only here.
            unsafe {
                libc::munmap(self.address.cast(), self.length);
            }
        }
    }

    /// Who may write a slot.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Busy {
        Free,
        /// Written; its picture waits to go (a [`Lease`]).
        Leased,
        /// Sent as this commit: the client may read it until it showed it
        /// or a later one.
        Sent(u64),
    }

    struct Slot {
        busy: Busy,
        /// Where the slot's picture differs from the newest written.
        stale: Stale,
    }

    /// One pixel window's pictures in shared memory, on the desktop's side.
    pub struct Ring {
        id: u32,
        width: u32,
        height: u32,
        pub(super) fd: OwnedFd,
        pub(super) map: Mapping,
        slots: Mutex<Vec<Slot>>,
    }

    impl std::fmt::Debug for Ring {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "Ring({} {}x{})", self.id, self.width, self.height)
        }
    }

    /// Area ids rise for the server's life: a client tells a new area from
    /// the one it holds by its id.
    static NEXT_AREA: AtomicU32 = AtomicU32::new(1);

    impl Ring {
        /// A new ring for `width` x `height` pictures: a sealed memfd, its
        /// header written, every slot stale.
        pub fn new(width: u32, height: u32) -> io::Result<Arc<Self>> {
            if width == 0 || height == 0 || u64::from(width) * u64::from(height) > crate::frame::MAX_IMAGE_PIXELS {
                return Err(io::Error::other("no ring for that size"));
            }
            let id = NEXT_AREA.fetch_add(1, Ordering::Relaxed);
            let length = file_len(width, height, SLOTS);
            // SAFETY: a fresh memfd, owned at once; sized and sealed below.
            let fd = unsafe {
                let raw = libc::memfd_create(c"zydra-pictures".as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING);
                if raw < 0 {
                    return Err(io::Error::last_os_error());
                }
                OwnedFd::from_raw_fd(raw)
            };
            // SAFETY: plain calls on the descriptor owned above.
            unsafe {
                if libc::ftruncate(fd.as_raw_fd(), length as libc::off_t) != 0 {
                    return Err(io::Error::last_os_error());
                }
                if libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            let map = Mapping::new(fd.as_raw_fd(), length, true)?;
            let mut header = Vec::with_capacity(24);
            header.extend_from_slice(&MAGIC);
            for word in [id, width, height, SLOTS] {
                header.extend_from_slice(&word.to_le_bytes());
            }
            // SAFETY: the header fits the first page of the mapping.
            unsafe { std::ptr::copy_nonoverlapping(header.as_ptr(), map.address, header.len()) };
            let slots = (0..SLOTS).map(|_| Slot { busy: Busy::Free, stale: Stale::whole() }).collect();
            Ok(Arc::new(Self { id, width, height, fd, map, slots: Mutex::new(slots) }))
        }

        pub fn id(&self) -> u32 {
            self.id
        }

        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// A descriptor of the memfd for the client.
        pub fn fd(&self) -> io::Result<OwnedFd> {
            self.fd.try_clone()
        }

        fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Slot>> {
            self.slots.lock().unwrap_or_else(PoisonError::into_inner)
        }

        /// Writes `picture` (RGBA rows of the ring's size) into a free
        /// slot: `changed` is where it differs from the picture written
        /// before, or the producer does not know (`whole`). None when every
        /// slot is busy; the picture then goes another way, and the slots
        /// note what changed.
        pub fn write(self: &Arc<Self>, picture: &[u8], changed: &[PixelRect], whole: bool) -> Option<Lease> {
            let length = slot_len(self.width, self.height);
            if picture.len() != length {
                return None;
            }
            let (slot, copy) = {
                let mut slots = self.lock();
                let free = slots.iter().position(|slot| slot.busy == Busy::Free);
                for (index, slot) in slots.iter_mut().enumerate() {
                    if Some(index) != free {
                        if whole {
                            slot.stale.set_whole();
                        } else {
                            slot.stale.add(changed);
                        }
                    }
                }
                let index = free?;
                let slot = &mut slots[index];
                slot.busy = Busy::Leased;
                let copy = std::mem::take(&mut slot.stale);
                (index, copy)
            };
            // SAFETY: the slot is leased to this call alone (no other
            // writer, and the client reads only sent slots); its bytes lie
            // inside the mapping.
            let target = unsafe { std::slice::from_raw_parts_mut(self.map.address.add(HEADER + slot * length), length) };
            if whole || copy.is_whole() {
                target.copy_from_slice(picture);
            } else {
                for rect in changed.iter().copied().chain(copy.beyond(changed)) {
                    if fits(rect, self.width, self.height) {
                        copy_rect(picture, target, self.width, rect);
                    }
                }
            }
            let changed = if whole { None } else { Some(changed.to_vec()) };
            Some(Lease { ring: self.clone(), slot: slot as u32, changed, sent: false })
        }

        /// The client showed `commit`: the slots of it and older commits
        /// are free.
        pub fn shown(&self, commit: u64) {
            for slot in self.lock().iter_mut() {
                if let Busy::Sent(sent) = slot.busy
                    && sent <= commit
                {
                    slot.busy = Busy::Free;
                }
            }
        }

        /// A new client: nothing sent is read any more.
        pub fn forget_sent(&self) {
            for slot in self.lock().iter_mut() {
                if matches!(slot.busy, Busy::Sent(_)) {
                    slot.busy = Busy::Free;
                }
            }
        }
    }

    /// A slot written and not sent yet: dropped unsent, the slot is free
    /// again (its picture lags where it changed, or wholly).
    #[derive(Debug)]
    pub struct Lease {
        ring: Arc<Ring>,
        slot: u32,
        /// What the picture changed from the one written before; None for
        /// all of it.
        changed: Option<Vec<PixelRect>>,
        sent: bool,
    }

    impl Lease {
        pub fn ring(&self) -> &Arc<Ring> {
            &self.ring
        }

        pub fn slot(&self) -> u32 {
            self.slot
        }

        /// The picture went as `commit`.
        pub fn sent(mut self, commit: u64) {
            self.ring.lock()[self.slot as usize].busy = Busy::Sent(commit);
            self.sent = true;
        }
    }

    impl Drop for Lease {
        fn drop(&mut self) {
            if self.sent {
                return;
            }
            let mut slots = self.ring.lock();
            let slot = &mut slots[self.slot as usize];
            slot.busy = Busy::Free;
            // The next picture's rects are counted from the one before this
            // (it did not go), so this picture's own changes count too.
            match &self.changed {
                Some(changed) => slot.stale.add(changed),
                None => slot.stale.set_whole(),
            }
        }
    }

    /// One area mapped on the client's side, read-only.
    pub struct Area {
        id: u32,
        width: u32,
        height: u32,
        slots: u32,
        map: Mapping,
    }

    impl std::fmt::Debug for Area {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "Area({} {}x{})", self.id, self.width, self.height)
        }
    }

    /// Descriptors that came with the stream, oldest first, not claimed yet.
    static INBOX: Mutex<Vec<OwnedFd>> = Mutex::new(Vec::new());
    /// At most this many wait unclaimed; older ones close.
    const MAX_INBOX: usize = 16;

    /// A descriptor that came with the stream ([`recv`]).
    pub fn receive(fd: OwnedFd) {
        let mut inbox = INBOX.lock().unwrap_or_else(PoisonError::into_inner);
        inbox.push(fd);
        let excess = inbox.len().saturating_sub(MAX_INBOX);
        inbox.drain(..excess);
    }

    /// A new connection: what the last one sent goes.
    pub fn clear_inbox() {
        INBOX.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// What a descriptor's header says: area, width, height, slots; None
    /// for anything else, or a file that is not sealed against shrinking
    /// or is shorter than the header says.
    fn header(fd: RawFd) -> Option<(u32, u32, u32, u32)> {
        let mut bytes = [0u8; 24];
        // SAFETY: reads into a local buffer; fstat and fcntl on an open
        // descriptor.
        let (read, stat, seals) = unsafe {
            let read = libc::pread(fd, bytes.as_mut_ptr().cast(), bytes.len(), 0);
            let mut stat: libc::stat = std::mem::zeroed();
            let stat = (libc::fstat(fd, &mut stat) == 0).then_some(stat);
            (read, stat, libc::fcntl(fd, libc::F_GET_SEALS))
        };
        if read != bytes.len() as isize || bytes[..8] != MAGIC || seals < 0 || seals & libc::F_SEAL_SHRINK == 0 {
            return None;
        }
        let word = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        let (area, width, height, slots) = (word(8), word(12), word(16), word(20));
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > crate::frame::MAX_IMAGE_PIXELS || slots == 0 || slots > 8 {
            return None;
        }
        (stat?.st_size as u64 >= file_len(width, height, slots) as u64).then_some((area, width, height, slots))
    }

    impl Area {
        /// Maps the descriptor whose header names `area` for `width` x
        /// `height` pictures, from those that came with the stream; older
        /// areas' descriptors close on the way, newer ones wait.
        pub fn claim(area: u32, width: u32, height: u32) -> Option<Self> {
            let mut inbox = INBOX.lock().unwrap_or_else(PoisonError::into_inner);
            let mut found = None;
            inbox.retain(|fd| {
                if found.is_some() {
                    return true;
                }
                match header(fd.as_raw_fd()) {
                    Some((id, ..)) if id > area => true,
                    Some((id, w, h, slots)) if id == area && (w, h) == (width, height) => {
                        found = Mapping::new(fd.as_raw_fd(), file_len(w, h, slots), false).ok().map(|map| Self { id, width: w, height: h, slots, map });
                        false
                    }
                    _ => false,
                }
            });
            found
        }

        pub fn id(&self) -> u32 {
            self.id
        }

        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// Slot `slot`'s picture, RGBA rows. The desktop writes a slot only
        /// once the client showed a later commit than the one it holds, so
        /// it holds still while the commit's rects are copied out.
        pub fn slot(&self, slot: u32) -> Option<&[u8]> {
            if slot >= self.slots {
                return None;
            }
            let length = slot_len(self.width, self.height);
            // SAFETY: the slot lies inside the mapping (checked against the
            // file's size when it was claimed), mapped while self lives.
            Some(unsafe { std::slice::from_raw_parts(self.map.address.add(HEADER + slot as usize * length), length) })
        }
    }

    /// `bytes` into `socket`, `fds` with its first byte (`SCM_RIGHTS`), then
    /// the rest as plain writes.
    pub fn send(socket: &std::os::unix::net::UnixStream, bytes: &[u8], fds: &[OwnedFd]) -> io::Result<()> {
        use std::io::Write;
        if fds.is_empty() || bytes.is_empty() {
            return (&*socket).write_all(bytes);
        }
        let raw: Vec<RawFd> = fds.iter().map(AsRawFd::as_raw_fd).collect();
        let payload = std::mem::size_of_val(raw.as_slice());
        // SAFETY: CMSG_SPACE only computes a size.
        let space = unsafe { libc::CMSG_SPACE(payload as u32) } as usize;
        let mut control = vec![0u64; space.div_ceil(8)];
        let mut iov = libc::iovec { iov_base: bytes.as_ptr().cast_mut().cast(), iov_len: bytes.len() };
        // SAFETY: a msghdr over the local iovec and control buffer, the
        // one control message filled inside the buffer's `space` bytes.
        let sent = unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = space as _;
            let header = libc::CMSG_FIRSTHDR(&message);
            (*header).cmsg_level = libc::SOL_SOCKET;
            (*header).cmsg_type = libc::SCM_RIGHTS;
            (*header).cmsg_len = libc::CMSG_LEN(payload as u32) as _;
            std::ptr::copy_nonoverlapping(raw.as_ptr().cast::<u8>(), libc::CMSG_DATA(header), payload);
            loop {
                let sent = libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL);
                if sent >= 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break sent;
                }
            }
        };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        (&*socket).write_all(&bytes[sent as usize..])
    }

    /// One read from `fd` into `buffer` with the descriptors that came with
    /// it (`SCM_RIGHTS`, close-on-exec): the bytes read (0 at the end).
    pub fn recv(fd: RawFd, buffer: &mut [u8], fds: &mut Vec<OwnedFd>) -> io::Result<usize> {
        let mut control = [0u64; 64];
        let mut iov = libc::iovec { iov_base: buffer.as_mut_ptr().cast(), iov_len: buffer.len() };
        // SAFETY: a msghdr over the local buffers; the control messages the
        // kernel filled are walked inside `msg_controllen`, and each
        // descriptor in them is owned from here on.
        unsafe {
            let mut message: libc::msghdr = std::mem::zeroed();
            message.msg_iov = &mut iov;
            message.msg_iovlen = 1;
            message.msg_control = control.as_mut_ptr().cast();
            message.msg_controllen = std::mem::size_of_val(&control) as _;
            let read = libc::recvmsg(fd, &mut message, libc::MSG_CMSG_CLOEXEC | libc::MSG_DONTWAIT);
            if read < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut header = libc::CMSG_FIRSTHDR(&message);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                    let data = libc::CMSG_DATA(header);
                    let count = ((*header).cmsg_len as usize - (data as usize - header as usize)) / std::mem::size_of::<RawFd>();
                    for index in 0..count {
                        let raw = std::ptr::read_unaligned(data.cast::<RawFd>().add(index));
                        fds.push(OwnedFd::from_raw_fd(raw));
                    }
                }
                header = libc::CMSG_NXTHDR(&message, header);
            }
            Ok(read as usize)
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
pub(crate) mod tests {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::{Mutex, PoisonError};

    use super::*;

    /// Tests that pass descriptors through the one inbox run one at a time.
    pub(crate) static INBOX_TESTS: Mutex<()> = Mutex::new(());

    /// A picture of `width` x `height` whose every byte depends on `seed`.
    pub(crate) fn picture(width: u32, height: u32, seed: u8) -> Vec<u8> {
        (0..width * height * 4).map(|byte| (byte as u8).wrapping_mul(31).wrapping_add(seed)).collect()
    }

    /// The 8x8 blocks where two pictures `width` wide differ.
    fn differing(before: &[u8], now: &[u8], width: u32) -> Vec<PixelRect> {
        let height = (now.len() / 4) as u32 / width;
        let mut rects = Vec::new();
        for y in (0..height).step_by(8) {
            for x in (0..width).step_by(8) {
                let rect = PixelRect { x, y, width: 8.min(width - x), height: 8.min(height - y) };
                let differs = (rect.y..rect.y + rect.height).any(|row| {
                    let start = (row * width + rect.x) as usize * 4;
                    before[start..start + rect.width as usize * 4] != now[start..start + rect.width as usize * 4]
                });
                if differs {
                    rects.push(rect);
                }
            }
        }
        rects
    }

    /// `picture` with `rect` filled with `value`.
    fn paint(picture: &mut [u8], width: u32, rect: PixelRect, value: u8) {
        for row in rect.y..rect.y + rect.height {
            let start = (row * width + rect.x) as usize * 4;
            picture[start..start + rect.width as usize * 4].fill(value);
        }
    }

    /// The memfd goes over a Unix socket with the bytes it was sent with,
    /// the client maps it by the area the commit names, and a slot holds
    /// the picture written into it.
    #[test]
    fn a_picture_goes_through_the_socket_as_a_descriptor() {
        let _serial = INBOX_TESTS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_inbox();
        let (width, height) = (70, 40);
        let ring = Ring::new(width, height).unwrap();
        let first = picture(width, height, 3);
        let lease = ring.write(&first, &[], true).expect("a free slot");
        let slot = lease.slot();
        lease.sent(1);
        let (server, client) = std::os::unix::net::UnixStream::pair().unwrap();
        send(&server, b"commit naming the area", &[ring.fd().unwrap()]).unwrap();
        let mut buffer = [0u8; 64];
        let mut fds = Vec::new();
        let read = recv(client.as_raw_fd(), &mut buffer, &mut fds).unwrap();
        assert_eq!(&buffer[..read], b"commit naming the area");
        assert_eq!(fds.len(), 1, "the descriptor came with the bytes");
        fds.into_iter().for_each(receive);
        assert!(Area::claim(ring.id(), width + 1, height).is_none(), "another size is not this area");
        assert!(Area::claim(ring.id(), width, height).is_none(), "a size mismatch closed it");
        receive(ring.fd().unwrap());
        let area = Area::claim(ring.id(), width, height).expect("mapped");
        assert_eq!(area.slot(slot).unwrap(), first);
        assert!(area.slot(SLOTS).is_none());
        // The desktop writes the next picture into another slot; the one
        // the client reads holds still.
        let mut second = first.clone();
        let rect = PixelRect { x: 10, y: 5, width: 20, height: 9 };
        paint(&mut second, width, rect, 7);
        let lease = ring.write(&second, &[rect], false).unwrap();
        assert_ne!(lease.slot(), slot);
        assert_eq!(area.slot(lease.slot()).unwrap(), second);
        assert_eq!(area.slot(slot).unwrap(), first);
    }

    /// A descriptor whose file is not sealed against shrinking, or not one
    /// of ours, is never mapped.
    #[test]
    fn only_sealed_areas_are_mapped() {
        let _serial = INBOX_TESTS.lock().unwrap_or_else(PoisonError::into_inner);
        clear_inbox();
        let ring = Ring::new(8, 8).unwrap();
        // The same header in a memfd without seals.
        // SAFETY: a fresh memfd, owned at once, sized and filled.
        let copy = unsafe {
            let raw = libc::memfd_create(c"zydra-test".as_ptr(), libc::MFD_CLOEXEC);
            assert!(raw >= 0);
            let fd = OwnedFd::from_raw_fd(raw);
            let mut header = vec![0u8; 4096];
            assert_eq!(libc::pread(ring.fd.as_raw_fd(), header.as_mut_ptr().cast(), header.len(), 0), 4096);
            assert_eq!(libc::ftruncate(fd.as_raw_fd(), (4096 + 8 * 8 * 4 * SLOTS as usize) as libc::off_t), 0);
            assert_eq!(libc::pwrite(fd.as_raw_fd(), header.as_ptr().cast(), header.len(), 0), 4096);
            fd
        };
        receive(copy);
        assert!(Area::claim(ring.id(), 8, 8).is_none(), "unsealed");
        let file = std::fs::File::open("/proc/self/exe").unwrap();
        receive(OwnedFd::from(file));
        assert!(Area::claim(ring.id(), 8, 8).is_none(), "not an area");
    }

    /// Whatever the order of writes, sends, shows and dropped pictures,
    /// each slot written holds exactly its picture, and slots sent wait
    /// for the client's `TileShown`.
    #[test]
    fn every_slot_written_holds_its_picture() {
        let (width, height) = (96, 70);
        let ring = Ring::new(width, height).unwrap();
        let mut now = picture(width, height, 1);
        // The last picture sent, which the producer's rects count from.
        let mut sent_picture: Option<Vec<u8>> = None;
        let mut commit = 0u64;
        let mut in_flight: Vec<(u64, u32, Vec<u8>)> = Vec::new();
        let mut seed = 12345u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
            seed >> 8
        };
        for _ in 0..300 {
            let rect = PixelRect { x: next() % 80, y: next() % 60, width: 1 + next() % 16, height: 1 + next() % 10 };
            paint(&mut now, width, rect, next() as u8);
            let keyframe = sent_picture.is_none() || next() % 23 == 0;
            // The rects from the last picture sent, as embed's compare
            // gives them: every square that differs.
            let changed = match &sent_picture {
                Some(before) if !keyframe => differing(before, &now, width),
                _ => Vec::new(),
            };
            let Some(lease) = ring.write(&now, &changed, keyframe) else {
                // Every slot busy: the client shows the newest, freeing them.
                let (newest, _, _) = in_flight.last().cloned().expect("busy slots were sent");
                ring.shown(newest);
                in_flight.clear();
                continue;
            };
            let slot = lease.slot();
            // SAFETY: test reads of the ring's own mapping.
            let held = unsafe { std::slice::from_raw_parts(ring.map.address.add(4096 + slot as usize * (width * height * 4) as usize), (width * height * 4) as usize) };
            assert_eq!(held, now.as_slice(), "slot {slot} holds the picture written");
            for (_, slot, picture) in &in_flight {
                // SAFETY: as above.
                let held = unsafe { std::slice::from_raw_parts(ring.map.address.add(4096 + *slot as usize * (width * height * 4) as usize), (width * height * 4) as usize) };
                assert_eq!(held, picture.as_slice(), "a sent slot holds still");
            }
            match next() % 3 {
                // Replaced before it went: the slot is free again.
                0 => drop(lease),
                _ => {
                    commit += 1;
                    lease.sent(commit);
                    in_flight.push((commit, slot, now.clone()));
                    sent_picture = Some(now.clone());
                    if next() % 2 == 0 {
                        ring.shown(commit - 1);
                        in_flight.retain(|(sent, _, _)| *sent > commit - 1);
                    }
                }
            }
        }
        assert!(commit > 100);
    }

    #[test]
    fn stale_rects_inside_others_add_nothing() {
        let mut stale = Stale::default();
        stale.add(&[PixelRect { x: 0, y: 0, width: 64, height: 64 }, PixelRect { x: 64, y: 0, width: 64, height: 64 }]);
        stale.add(&[PixelRect { x: 10, y: 10, width: 4, height: 4 }]);
        assert_eq!(stale.rects().len(), 2);
        let also = [PixelRect { x: 0, y: 0, width: 64, height: 64 }];
        assert_eq!(stale.beyond(&also).collect::<Vec<_>>(), vec![PixelRect { x: 64, y: 0, width: 64, height: 64 }]);
        stale.add(&(0..MAX_STALE as u32 + 1).map(|x| PixelRect { x, y: 100, width: 1, height: 1 }).collect::<Vec<_>>());
        assert!(stale.is_whole());
    }
}
